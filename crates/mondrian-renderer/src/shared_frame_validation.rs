//! Normalize packed bottom-up GPU frames before graph publication.

use std::sync::{
    atomic::{AtomicU64, Ordering},
    mpsc, Arc,
};
use std::time::{Duration, Instant};

use mondrian_effects::EffectAlphaMaterializationAdmission;

use crate::color_frame::{
    ColorFrameAlpha, ColorFrameDomain, ColorFrameEncoding, ColorFrameSpace,
    GpuColorFrameAllocationPlan, GpuColorFrameHandle, GpuColorFrameResource,
    GpuColorFrameTextureFormat, GpuColorFrameUploader, GpuColorFrameWgpuResource,
};

pub(crate) const STATUS_BYTES: u64 = std::mem::size_of::<u32>() as u64;
const VALIDATION_EXECUTED: u32 = 1;
const VALIDATION_REJECTED: u32 = 2;

#[derive(Debug, thiserror::Error)]
pub enum SharedFrameError {
    #[error("shared frame requires the same live render device as its producer")]
    DeviceMismatch,
    #[error("shared frame does not match an admitted linear RGBA32Float color layout")]
    LayoutMismatch,
    #[error(
        "renderer needs {required_bytes} bytes for the shared frame and its validation status"
    )]
    GrantExceeded { required_bytes: u64 },
    #[error("could not import the shared frame")]
    ImportFailed,
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    #[error(transparent)]
    Vulkan(#[from] crate::context::VulkanOpaqueStorageError),
    #[cfg(target_os = "windows")]
    #[error("DX12 shared frame {operation} failed with HRESULT {hresult:#010x}")]
    Dx12Import {
        operation: &'static str,
        hresult: i32,
    },
    #[cfg(target_os = "windows")]
    #[error("DX12 shared frame fence did not return the single grant (value {completed})")]
    Dx12Unreturned { completed: u64 },
    #[cfg(target_os = "windows")]
    #[error("DX12 device was removed before shared frame return")]
    Dx12DeviceRemoved,
    #[error("shared frame contains invalid floating-point samples")]
    InvalidSamples,
    #[error("shared frame admission was canceled")]
    Canceled,
    #[error("shared frame admission exceeded its deadline")]
    DeadlineExceeded,
    #[error("submitted shared frame has no completion receipt: {reason}")]
    UnsettledSubmission {
        /// Exact submission referenced by the admission owner's outstanding charge.
        submission: wgpu::SubmissionIndex,
        #[source]
        reason: Box<SharedFrameError>,
    },
    #[error("the previous shared-frame validation still holds {retained_bytes} bytes")]
    RetirementPending { retained_bytes: u64 },
    #[error("shared frame validation did not complete: {0}")]
    ValidationFailed(String),
}

/// Validation runs once on the exact device consuming the imported source.
pub(super) struct SharedFrameValidator {
    pub(super) device: wgpu::Device,
    pub(super) queue: wgpu::Queue,
    bindings: wgpu::BindGroupLayout,
    pipelines: [wgpu::ComputePipeline; 4],
    pub(super) retiring_bytes: Arc<AtomicU64>,
}

/// Result of validation recorded in the same encoder as its consumer.
pub(crate) struct SharedFrameValidationStatus {
    readback: wgpu::Buffer,
    mapped: mpsc::Receiver<Result<(), wgpu::BufferAsyncError>>,
}

impl SharedFrameValidationStatus {
    fn poll_mapping(&self) -> Result<bool, SharedFrameError> {
        match self.mapped.try_recv() {
            Ok(mapped) => mapped
                .map(|()| true)
                .map_err(|error| SharedFrameError::ValidationFailed(error.to_string())),
            Err(mpsc::TryRecvError::Empty) => Ok(false),
            Err(error) => Err(SharedFrameError::ValidationFailed(error.to_string())),
        }
    }

    pub(crate) fn complete(self) -> Result<(), SharedFrameError> {
        if !self.poll_mapping()? {
            return Err(SharedFrameError::ValidationFailed(
                "validation readback did not complete with its submission".into(),
            ));
        }
        self.read_word()
    }

    fn read_word(&self) -> Result<(), SharedFrameError> {
        let mapped = self
            .readback
            .slice(..)
            .get_mapped_range()
            .map_err(|error| SharedFrameError::ValidationFailed(error.to_string()))?;
        match u32::from_le_bytes(mapped[..].try_into().expect("single validation status word")) {
            VALIDATION_EXECUTED => Ok(()),
            value if value == VALIDATION_EXECUTED | VALIDATION_REJECTED => {
                Err(SharedFrameError::InvalidSamples)
            }
            _ => Err(SharedFrameError::ValidationFailed(
                "missing GPU execution receipt".into(),
            )),
        }
    }
}

impl Drop for SharedFrameValidationStatus {
    fn drop(&mut self) {
        self.readback.unmap();
    }
}

pub(super) struct SubmittedValidation {
    pub(super) submission: wgpu::SubmissionIndex,
    pub(super) output: GpuColorFrameResource<GpuColorFrameWgpuResource>,
    pub(super) status: SharedFrameValidationStatus,
    pub(super) retained_bytes: u64,
}

impl SharedFrameValidator {
    pub(super) fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        input_binding: wgpu::BindingType,
        source: &'static str,
    ) -> Self {
        let binding = |binding, ty| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty,
            count: None,
        };
        let bindings = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("shared Float32 frame admission"),
            entries: &[
                binding(0, input_binding),
                binding(
                    1,
                    wgpu::BindingType::StorageTexture {
                        access: wgpu::StorageTextureAccess::WriteOnly,
                        format: wgpu::TextureFormat::Rgba32Float,
                        view_dimension: wgpu::TextureViewDimension::D2,
                    },
                ),
                binding(
                    2,
                    wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(STATUS_BYTES),
                    },
                ),
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("shared Float32 frame admission"),
            bind_group_layouts: &[Some(&bindings)],
            immediate_size: 0,
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("shared Float32 frame admission"),
            source: wgpu::ShaderSource::Wgsl(source.into()),
        });
        let pipelines = std::array::from_fn(|mode| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("shared Float32 frame admission"),
                layout: Some(&layout),
                module: &shader,
                entry_point: Some("publish"),
                compilation_options: wgpu::PipelineCompilationOptions {
                    constants: &[("alpha_mode", mode as f64)],
                    ..Default::default()
                },
                cache: None,
            })
        });
        Self {
            device: device.clone(),
            queue: queue.clone(),
            bindings,
            pipelines,
            retiring_bytes: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Drive the existing device once if a canceled validation still owns
    /// resources. Later frame admission must preserve that charge.
    pub(super) fn poll_retirement(&self) -> Result<(), SharedFrameError> {
        if self.retiring_bytes.load(Ordering::Acquire) == 0 {
            return Ok(());
        }
        self.device
            .poll(wgpu::PollType::Poll)
            .map_err(|error| SharedFrameError::ValidationFailed(error.to_string()))?;
        let retained_bytes = self.retiring_bytes.load(Ordering::Acquire);
        if retained_bytes != 0 {
            return Err(SharedFrameError::RetirementPending { retained_bytes });
        }
        Ok(())
    }

    /// Logical graph texture bytes plus both validation buffers. The producer
    /// already charged the physical external allocation and keeps it separate.
    pub(super) fn required_bytes(handle: &GpuColorFrameHandle) -> Option<u64> {
        let descriptor = handle.descriptor();
        u64::from(descriptor.width)
            .checked_mul(u64::from(descriptor.height))?
            .checked_mul(u64::from(
                GpuColorFrameTextureFormat::Rgba32Float.bytes_per_pixel(),
            ))?
            .checked_add(2 * STATUS_BYTES)
    }

    pub(super) fn prepare(
        &self,
        handle: &GpuColorFrameHandle,
        alpha: (ColorFrameAlpha, EffectAlphaMaterializationAdmission),
        granted_bytes: u64,
        external_bytes: u64,
    ) -> Result<(usize, u64), SharedFrameError> {
        let descriptor = handle.descriptor();
        let limit = self.device.limits().max_texture_dimension_2d;
        if handle.texture_format() != GpuColorFrameTextureFormat::Rgba32Float
            || descriptor.width > limit
            || descriptor.height > limit
            || !matches!(descriptor.color_space, ColorFrameSpace::Working(_))
            || !matches!(
                descriptor.domain,
                ColorFrameDomain::Effect | ColorFrameDomain::Working
            )
            || descriptor.encoding != ColorFrameEncoding::LinearFloat
        {
            return Err(SharedFrameError::LayoutMismatch);
        }
        let mode = alpha_pipeline(alpha, descriptor.alpha)?;
        let required_bytes =
            Self::required_bytes(handle).ok_or(SharedFrameError::LayoutMismatch)?;
        if required_bytes > granted_bytes {
            return Err(SharedFrameError::GrantExceeded { required_bytes });
        }
        let retained_bytes = required_bytes
            .checked_add(external_bytes)
            .ok_or(SharedFrameError::LayoutMismatch)?;
        Ok((mode, retained_bytes))
    }

    pub(super) fn record(
        &self,
        source: wgpu::BindingResource<'_>,
        handle: GpuColorFrameHandle,
        mode: usize,
        encoder: &mut dyn crate::gpu_command::GpuCommandEncoder,
    ) -> (
        GpuColorFrameResource<GpuColorFrameWgpuResource>,
        SharedFrameValidationStatus,
    ) {
        let mut plan = GpuColorFrameAllocationPlan::for_handle(handle);
        plan.usage |= wgpu::TextureUsages::STORAGE_BINDING;
        let output = GpuColorFrameUploader::allocate(&self.device, &plan);
        let buffer = |label, usage| {
            self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: STATUS_BYTES,
                usage,
                mapped_at_creation: false,
            })
        };
        let status = buffer(
            "shared frame validation",
            wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
        );
        let readback = buffer(
            "shared frame validation readback",
            wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        );
        let bindings = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("shared Float32 frame admission"),
            layout: &self.bindings,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: source },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&output.resource().texture_view),
                },
                wgpu::BindGroupEntry { binding: 2, resource: status.as_entire_binding() },
            ],
        });
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.pipelines[mode]);
            pass.set_bind_group(0, &bindings, &[]);
            pass.dispatch_workgroups(
                plan.extent.width.div_ceil(8),
                plan.extent.height.div_ceil(8),
                1,
            );
        }
        encoder.copy_buffer_to_buffer(&status, 0, &readback, 0, Some(STATUS_BYTES));
        let (send, mapped) = mpsc::channel();
        encoder.map_buffer_on_submit(
            &readback,
            wgpu::MapMode::Read,
            Box::new(move |result| {
                let _ = send.send(result);
            }),
        );
        (output, SharedFrameValidationStatus { readback, mapped })
    }

    pub(super) fn finish(
        &self,
        submitted: SubmittedValidation,
        deadline: Instant,
        canceled: &mut impl FnMut() -> bool,
    ) -> Result<GpuColorFrameResource<GpuColorFrameWgpuResource>, SharedFrameError> {
        let SubmittedValidation { submission, output, status, retained_bytes } = submitted;
        let wait_for_status = (|| loop {
            let timeout = remaining(deadline, canceled)?.min(Duration::from_millis(4));
            if status.poll_mapping()? {
                return Ok(());
            }
            match self.device.poll(wgpu::PollType::Wait {
                submission_index: Some(submission.clone()),
                timeout: Some(timeout),
            }) {
                Ok(_) | Err(wgpu::PollError::Timeout) => {}
                Err(error) => return Err(SharedFrameError::ValidationFailed(error.to_string())),
            }
        })();
        if let Err(reason) = wait_for_status {
            // wgpu retains the imported source, destination and status
            // buffers in this submission's trackers.
            // Keep the physical charge until the queue has retired that work.
            self.retiring_bytes.store(retained_bytes, Ordering::Release);
            let retiring_bytes = Arc::clone(&self.retiring_bytes);
            self.queue
                .on_submitted_work_done(move || retiring_bytes.store(0, Ordering::Release));
            return Err(SharedFrameError::UnsettledSubmission {
                submission,
                reason: Box::new(reason),
            });
        }
        status.read_word()?;
        Ok(output)
    }
}

/// Check the layout admitted by the same prepared dataflow consumed by the renderer.
pub(super) fn frontier_alpha(
    frame: &mondrian_effects::EffectGpuFrontierFrame,
    handle: &GpuColorFrameHandle,
) -> Result<(ColorFrameAlpha, EffectAlphaMaterializationAdmission), SharedFrameError> {
    let request = frame.request();
    let transfer = request.transfer();
    let layout = frame.layout();
    let descriptor = handle.descriptor();
    let extent = request.extent();
    if layout.raster() != Some((extent, [0, 0]))
        || descriptor.width != extent.width()
        || descriptor.height != extent.height()
        || descriptor.alpha != transfer.format().alpha()
        || transfer.format().domain() != mondrian_effects::EffectColorDomain::SceneLinearRgb
        || !transfer.source_format().admits(layout.format())
    {
        return Err(SharedFrameError::LayoutMismatch);
    }
    Ok((layout.format().alpha(), transfer.alpha_admission()))
}

// Match the association admission already selected by the Effects plan.
pub(super) fn alpha_pipeline(
    (source, admission): (ColorFrameAlpha, EffectAlphaMaterializationAdmission),
    destination: ColorFrameAlpha,
) -> Result<usize, SharedFrameError> {
    use ColorFrameAlpha::*;
    use EffectAlphaMaterializationAdmission::*;
    match admission {
        Preserve if source == destination => Ok(match source {
            StraightFloat | PremultipliedFloat => 0,
            StraightCoverage | PremultipliedCoverage => 1,
            Opaque => 2,
        }),
        FiniteStraightCoverage if destination == StraightCoverage => Ok(match source {
            StraightFloat | StraightCoverage => 1,
            Opaque => 2,
            PremultipliedFloat | PremultipliedCoverage => 3,
        }),
        _ => Err(SharedFrameError::LayoutMismatch),
    }
}

pub(super) fn remaining(
    deadline: Instant,
    canceled: &mut impl FnMut() -> bool,
) -> Result<Duration, SharedFrameError> {
    if canceled() {
        return Err(SharedFrameError::Canceled);
    }
    deadline
        .checked_duration_since(Instant::now())
        .filter(|time| !time.is_zero())
        .ok_or(SharedFrameError::DeadlineExceeded)
}
