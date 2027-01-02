use super::*;

impl ExportGpuExecutionRuntime {
    pub(super) fn configure(&mut self, policy: service::ExportExecutionResourcePolicy) {
        let options = GpuColorFrameWgpuResourcePoolOptions {
            max_per_contract: policy.gpu_output_idle_per_contract,
            max_retained_bytes: policy.gpu_output_idle_bytes,
        };
        let visual_active_grant = policy.gpu_visual_active;
        self.active_output_grant = policy.gpu_output_active;
        if self.resource_pool_options == options && self.visual_active_grant == visual_active_grant
        {
            return;
        }
        self.resource_pool_options = options;
        self.visual_active_grant = visual_active_grant;
        self.state = ExportGpuExecutionRuntimeState::Cold;
    }

    pub(super) fn begin_attempt(&mut self, attempt_generation: u64) {
        if self.attempt_generation == attempt_generation {
            return;
        }
        self.attempt_generation = attempt_generation;
        self.state = ExportGpuExecutionRuntimeState::Cold;
    }

    pub(super) fn back_off_current_attempt(&mut self) {
        self.state =
            ExportGpuExecutionRuntimeState::Backoff { attempt_generation: self.attempt_generation };
    }

    pub(super) fn ensure_ready(&mut self) -> Result<(), ExportGpuOutputFallbackReason> {
        match self.state {
            ExportGpuExecutionRuntimeState::Ready { .. } => return Ok(()),
            ExportGpuExecutionRuntimeState::Backoff { attempt_generation }
                if attempt_generation == self.attempt_generation =>
            {
                return Err(ExportGpuOutputFallbackReason::ContextUnavailable);
            }
            ExportGpuExecutionRuntimeState::Cold
            | ExportGpuExecutionRuntimeState::Backoff { .. } => {}
        }

        let Some(next_device_generation) = self.next_device_generation.checked_add(1) else {
            self.back_off_current_attempt();
            return Err(ExportGpuOutputFallbackReason::ContextUnavailable);
        };
        let device_generation = self.next_device_generation;
        match build_export_gpu_output_runtime(self.resource_pool_options) {
            Ok(backend) => {
                self.adapter_evidence = ExportGpuAdapterEvidenceState::Ready(
                    crate::hardware_encoding::ActiveGraphicsAdapterIdentity::from(
                        &backend.context.adapter.get_info(),
                    ),
                );
                self.next_device_generation = next_device_generation;
                self.state = ExportGpuExecutionRuntimeState::Ready { device_generation, backend };
                Ok(())
            }
            Err(_) => {
                self.back_off_current_attempt();
                Err(ExportGpuOutputFallbackReason::ContextUnavailable)
            }
        }
    }

    pub(super) fn active_adapter_identity(
        &mut self,
        execution_context_allowed: bool,
    ) -> Option<crate::hardware_encoding::ActiveGraphicsAdapterIdentity> {
        if execution_context_allowed {
            self.ensure_ready().ok()?;
            return match &self.state {
                ExportGpuExecutionRuntimeState::Ready { backend, .. } => Some(
                    crate::hardware_encoding::ActiveGraphicsAdapterIdentity::from(
                        &backend.context.adapter.get_info(),
                    ),
                ),
                ExportGpuExecutionRuntimeState::Cold
                | ExportGpuExecutionRuntimeState::Backoff { .. } => None,
            };
        }
        match &self.adapter_evidence {
            ExportGpuAdapterEvidenceState::Ready(adapter) => return Some(adapter.clone()),
            ExportGpuAdapterEvidenceState::Unavailable => return None,
            ExportGpuAdapterEvidenceState::Cold => {}
        }
        match discover_export_gpu_adapter_identity() {
            Ok(adapter) => {
                self.adapter_evidence = ExportGpuAdapterEvidenceState::Ready(adapter.clone());
                Some(adapter)
            }
            Err(error) => {
                tracing::warn!(reason = %error, "Export hardware encoder adapter admission unavailable");
                self.adapter_evidence = ExportGpuAdapterEvidenceState::Unavailable;
                None
            }
        }
    }

    pub(super) fn begin_visual_frame(&mut self) -> Result<(), ExportGpuOutputFallbackReason> {
        #[cfg(test)]
        if !ENABLE_GPU_VISUAL_EXECUTION.with(|cell| cell.get()) {
            return Err(ExportGpuOutputFallbackReason::ContextUnavailable);
        }
        self.ensure_ready()?;
        if let ExportGpuExecutionRuntimeState::Ready { backend, .. } = &mut self.state {
            if backend.visual.is_none() {
                backend.visual = Some(
                    GpuVisualFrameExecutor::with_resource_grant(
                        &backend.context.device,
                        self.visual_active_grant,
                    )
                    .map_err(|_| ExportGpuOutputFallbackReason::ContextUnavailable)?,
                );
            }
            self.discard_visual_frame();
            return Ok(());
        }
        Err(ExportGpuOutputFallbackReason::ContextUnavailable)
    }

    /// Record one frozen temporal schedule on the shared Export device.
    ///
    /// The scalar executor stays the semantic reference: any refusal here is
    /// reported as a fallback reason and the caller keeps the CPU route for
    /// this batch instead of publishing a partially recorded frame.
    pub(super) fn execute_temporal_schedule(
        &mut self,
        schedule: &mondrian_effects::PreparedEffectTemporalGpuExecution,
        frames: &mut dyn mondrian_effects::EffectTemporalFrameProvider,
        auxiliary: &mut dyn mondrian_effects::EffectTemporalAuxiliaryProvider,
        working_color_space: mondrian_core::WorkingColorSpace,
        cancellation: &ExecutionCancellationToken,
    ) -> Result<mondrian_renderer::temporal_gpu::TemporalGpuExecution, ExportGpuOutputFallbackReason>
    {
        #[cfg(test)]
        if !ENABLE_GPU_VISUAL_EXECUTION.with(|cell| cell.get()) {
            return Err(ExportGpuOutputFallbackReason::ContextUnavailable);
        }
        self.ensure_ready()?;
        let ExportGpuExecutionRuntimeState::Ready { backend, .. } = &mut self.state else {
            return Err(ExportGpuOutputFallbackReason::ContextUnavailable);
        };
        backend
            .heterogeneous_runtime
            .execute_temporal_schedule(
                schedule,
                frames,
                auxiliary,
                working_color_space,
                Instant::now() + EXPORT_GPU_READBACK_TIMEOUT,
                cancellation,
            )
            .map_err(|_| ExportGpuOutputFallbackReason::ContextUnavailable)
    }

    pub(super) fn discard_visual_frame(&mut self) {
        if let ExportGpuExecutionRuntimeState::Ready { backend, .. } = &mut self.state {
            if let Some(visual) = backend.visual.as_ref() {
                visual.clear_frame_resources();
            }
            backend.runtime.clear_frame_resources();
        }
    }

    pub(super) fn native_import_support(
        &mut self,
        decode_context: &mut PreviewDecodeSessionContext,
        request: &ExportVideoLayerDecodeRequest<'_>,
    ) -> Result<Option<mondrian_renderer::GpuNativeDecodedFrameImportSupport>, String> {
        #[cfg(test)]
        if !ENABLE_GPU_VISUAL_EXECUTION.with(|cell| cell.get()) {
            return Ok(None);
        }
        if self.ensure_ready().is_err() {
            return Ok(None);
        }
        let ExportGpuExecutionRuntimeState::Ready { backend, .. } = &mut self.state else {
            return Ok(None);
        };
        if !export_native_decode_fits(
            backend.device_local_bytes,
            request.source_resolution,
            request.decode_resolution,
        ) && request.supports_compact_yuv()
        {
            return Ok(None);
        }
        let native = backend.native_import.get_or_insert_with(|| {
            mondrian_renderer::NativeVideoImportRuntime::new_with_resource_pool(
                &backend.context.adapter,
                &backend.context.device,
                &backend.context.queue,
                backend.runtime.resource_pool(),
            )
        });
        let support = native.support();
        if let Some(root) = native.decoder_device_root() {
            let selector = support.hardware_decode_device_selector.ok_or_else(|| {
                "native Export decoder root has no exact adapter selector".to_owned()
            })?;
            decode_context
                .worker_resources()
                .hardware_device_context_pool()
                .install_renderer_device_context(selector, root)
                .map_err(|error| {
                    format!("native Export decoder root installation failed: {error}")
                })?;
        }
        Ok(Some(support))
    }

    /// Retire actual queued native sampling before codec/source ownership closes.
    pub(super) fn finish_native_sources_until(&mut self, deadline: Instant) -> Result<(), String> {
        let ExportGpuExecutionRuntimeState::Ready { backend, .. } = &mut self.state else {
            return Ok(());
        };
        let Some(native) = backend.native_import.as_mut() else {
            return Ok(());
        };
        backend
            .context
            .device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: Some(deadline.saturating_duration_since(Instant::now())),
            })
            .map_err(|error| format!("native Export GPU completion failed: {error}"))?;
        native
            .wait_for_released_source_residency_until(deadline)
            .map_err(|error| format!("native Export source release failed: {error}"))?;
        if native.retained_source_count() != 0 {
            return Err(format!(
                "native Export sources remain retained: {}",
                native.retained_source_count()
            ));
        }
        // Closing the platform release worker consumes admission. The visual
        // Session is terminal; a retry owns a new runtime and decode generation.
        loop {
            if native
                .poll_native_release_retirement()
                .map_err(|error| format!("native Export release worker shutdown failed: {error}"))?
            {
                break;
            }
            if Instant::now() >= deadline {
                return Err("native Export release worker shutdown timed out".to_owned());
            }
            std::thread::yield_now();
        }
        backend.runtime.clear_frame_resources();
        Ok(())
    }

    pub(super) fn record_visual_node(
        &mut self,
        request: GpuVisualFrameRequest<'_>,
        cancellation: &ExecutionCancellationToken,
    ) -> Result<GpuVisualFrameRecord, String> {
        self.record_prepared_gpu_node(request, cancellation, false)
    }

    pub(super) fn record_temporal_picture(
        &mut self,
        schedule: &mondrian_effects::PreparedEffectTemporalGpuExecution,
        frames: &mut PreparedTemporalFrameSet,
        auxiliary: &mut mondrian_effects::PreparedTemporalAuxiliarySet,
        working: WorkingColorSpace,
        cancellation: &ExecutionCancellationToken,
        resident_auxiliary: &[mondrian_renderer::temporal_gpu::TemporalGpuResidentAuxiliary],
    ) -> Result<(GpuColorFrameHandle, usize), String> {
        if cancellation.is_canceled() {
            return Err("export GPU temporal execution canceled".to_owned());
        }
        self.ensure_ready()
            .map_err(|reason| format!("export visual backend unavailable: {reason:?}"))?;
        let ExportGpuExecutionRuntimeState::Ready { backend, .. } = &mut self.state else {
            return Err("export visual backend is unavailable".to_owned());
        };
        let visual = backend
            .visual
            .as_ref()
            .ok_or_else(|| "export visual executor was not prepared".to_owned())?;
        let mut encoder =
            backend.context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("mondrian-export-gpu-temporal-picture"),
            });
        let recorded = visual
            .record_temporal_picture(
                &mut backend.runtime,
                &backend.context.device,
                &backend.context.queue,
                &mut encoder,
                schedule,
                frames,
                auxiliary,
                working,
                Instant::now() + EXPORT_GPU_READBACK_TIMEOUT,
                cancellation,
                resident_auxiliary,
            )
            .map_err(|error| error.to_string())?;
        if cancellation.is_canceled() {
            return Err("export GPU temporal execution canceled".to_owned());
        }
        backend.context.queue.submit(std::iter::once(encoder.finish()));
        Ok(recorded)
    }

    pub(super) fn record_prepared_gpu_node(
        &mut self,
        request: GpuVisualFrameRequest<'_>,
        cancellation: &ExecutionCancellationToken,
        effect_input: bool,
    ) -> Result<GpuVisualFrameRecord, String> {
        if cancellation.is_canceled() {
            return Err("export GPU visual execution canceled".to_owned());
        }
        self.ensure_ready()
            .map_err(|reason| format!("export GPU visual backend is unavailable: {reason:?}"))?;
        let backend = match &mut self.state {
            ExportGpuExecutionRuntimeState::Ready { backend, .. } => backend,
            ExportGpuExecutionRuntimeState::Cold
            | ExportGpuExecutionRuntimeState::Backoff { .. } => {
                return Err("export GPU visual backend is unavailable".to_owned());
            }
        };
        let mut encoder =
            backend.context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("mondrian-export-gpu-visual-node"),
            });
        let visual = backend.visual.as_ref().ok_or_else(|| {
            "export GPU visual executor was not prepared before recording".to_owned()
        })?;
        let record = if effect_input {
            visual.record_effect_input(
                &mut backend.runtime,
                &backend.context.device,
                &backend.context.queue,
                &mut encoder,
                backend.native_import.as_mut(),
                request,
            )
        } else {
            visual.record(
                &mut backend.runtime,
                &backend.context.device,
                &backend.context.queue,
                &mut encoder,
                backend.native_import.as_mut(),
                request,
            )
        }
        .map_err(|error| format!("export GPU visual node failed: {error}"))?;
        backend.context.queue.submit(std::iter::once(encoder.finish()));
        if cancellation.is_canceled() {
            return Err("export GPU visual execution canceled".to_owned());
        }
        Ok(record)
    }

    pub(super) fn convert_gpu_working_frame(
        &mut self,
        frame: &GpuColorFrameHandle,
        target: WorkingColorSpace,
        engine: ColorEngine,
        cancellation: &ExecutionCancellationToken,
    ) -> Result<(GpuColorFrameHandle, RenderColorStageDiagnostics), String> {
        if frame.descriptor().color_space.working() == Some(target) {
            return Ok((frame.clone(), RenderColorStageDiagnostics::default()));
        }
        if cancellation.is_canceled() {
            return Err("export nested GPU working transform canceled".to_owned());
        }
        self.ensure_ready().map_err(|reason| {
            format!("export nested GPU working transform backend unavailable: {reason:?}")
        })?;
        let backend = match &mut self.state {
            ExportGpuExecutionRuntimeState::Ready { backend, .. } => backend,
            ExportGpuExecutionRuntimeState::Cold
            | ExportGpuExecutionRuntimeState::Backoff { .. } => {
                return Err("export nested GPU working transform backend unavailable".to_owned());
            }
        };
        let mut encoder =
            backend.context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("mondrian-export-gpu-nested-working-transform"),
            });
        let record = WorkingColorModule::record_gpu(
            &mut backend.runtime,
            frame,
            target,
            engine,
            RenderColorTransformGpuOptions::default(),
            GpuColorBackendContext {
                device: &backend.context.device,
                queue: &backend.context.queue,
                encoder: &mut encoder,
                load_op: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
            },
        )
        .map_err(|error| format!("nested GPU working-space transform failed: {error:?}"))?;
        let output = record.output().clone();
        let diagnostics = record.stage_diagnostics();
        backend.context.queue.submit(std::iter::once(encoder.finish()));
        Ok((output, diagnostics))
    }

    pub(super) fn execute(
        &mut self,
        frame: &CpuColorFrame,
        boundary: &ProgramOutputBoundary,
        delivery_pixels: ExportDeliveryPixelContract,
        cancellation: &ExecutionCancellationToken,
        canvas: &mut Vec<u8>,
    ) -> Result<ExportGpuOutputAttemptOutcome, ExportGpuOutputExecutionError> {
        #[cfg(test)]
        if FORCE_GPU_BOUNDARY_FAILURE.with(|cell| cell.get()) {
            return Err(ExportGpuOutputFallbackReason::ContextUnavailable.into());
        }
        self.ensure_ready().map_err(ExportGpuOutputExecutionError::from)?;
        let result = match &mut self.state {
            ExportGpuExecutionRuntimeState::Ready { device_generation, backend } => {
                let _device_generation = *device_generation;
                let result = execute_export_gpu_output_boundary_with_backend(
                    backend,
                    ExportGpuBoundaryInput::Cpu(frame),
                    boundary,
                    delivery_pixels,
                    self.active_output_grant,
                    cancellation,
                    canvas,
                );
                if result.is_err() {
                    // Output-boundary recording owns a distinct frame table but
                    // shares the device texture pool with required
                    // heterogeneous execution. A route-local failure must not
                    // leave partially materialized output resources visible to
                    // the next required-GPU request.
                    backend.runtime.clear_frame_resources();
                }
                result
            }
            ExportGpuExecutionRuntimeState::Cold
            | ExportGpuExecutionRuntimeState::Backoff { .. } => {
                Err(ExportGpuOutputFallbackReason::ContextUnavailable.into())
            }
        };
        if result.as_ref().is_err_and(export_gpu_error_requires_backend_backoff) {
            self.back_off_current_attempt();
        }
        result
    }

    pub(super) fn execute_gpu_frame(
        &mut self,
        frame: &GpuColorFrameHandle,
        boundary: &ProgramOutputBoundary,
        delivery_pixels: ExportDeliveryPixelContract,
        cancellation: &ExecutionCancellationToken,
        canvas: &mut Vec<u8>,
    ) -> Result<ExportGpuOutputAttemptOutcome, ExportGpuOutputExecutionError> {
        self.ensure_ready().map_err(ExportGpuOutputExecutionError::from)?;
        let result = match &mut self.state {
            ExportGpuExecutionRuntimeState::Ready { backend, .. } => {
                execute_export_gpu_output_boundary_with_backend(
                    backend,
                    ExportGpuBoundaryInput::Gpu(frame),
                    boundary,
                    delivery_pixels,
                    self.active_output_grant,
                    cancellation,
                    canvas,
                )
            }
            ExportGpuExecutionRuntimeState::Cold
            | ExportGpuExecutionRuntimeState::Backoff { .. } => {
                Err(ExportGpuOutputFallbackReason::ContextUnavailable.into())
            }
        };
        if result.as_ref().is_err_and(export_gpu_error_requires_backend_backoff) {
            self.back_off_current_attempt();
        }
        result
    }

    pub(super) fn execute_resident(
        &mut self,
        frame: ExportGpuBoundaryInput<'_>,
        boundary: &ProgramOutputBoundary,
        boundary_texture_format: GpuColorFrameTextureFormat,
        cancellation: &ExecutionCancellationToken,
    ) -> Result<ExportGpuResidentOutputAttemptOutcome, ExportGpuOutputExecutionError> {
        #[cfg(test)]
        if FORCE_GPU_BOUNDARY_FAILURE.with(|cell| cell.get()) {
            return Err(ExportGpuOutputFallbackReason::ContextUnavailable.into());
        }
        self.ensure_ready().map_err(ExportGpuOutputExecutionError::from)?;
        match &mut self.state {
            ExportGpuExecutionRuntimeState::Ready { backend, .. } => {
                let result = execute_export_gpu_output_boundary_resident_with_backend(
                    backend,
                    frame,
                    boundary,
                    boundary_texture_format,
                    self.active_output_grant,
                    cancellation,
                );
                if result.is_err() {
                    if let Some(visual) = backend.visual.as_ref() {
                        visual.clear_frame_resources();
                    }
                    backend.runtime.clear_frame_resources();
                }
                result
            }
            ExportGpuExecutionRuntimeState::Cold
            | ExportGpuExecutionRuntimeState::Backoff { .. } => {
                Err(ExportGpuOutputFallbackReason::ContextUnavailable.into())
            }
        }
    }

    #[cfg(target_os = "windows")]
    pub(super) fn create_resident_encode_adapter(
        &mut self,
        contract: mondrian_renderer::ResidentEncodeAdapterContract,
    ) -> Result<mondrian_renderer::D3D12ResidentEncodeAdapter, String> {
        self.ensure_ready()
            .map_err(|reason| format!("export GPU runtime unavailable: {reason:?}"))?;
        let ExportGpuExecutionRuntimeState::Ready { backend, .. } = &self.state else {
            return Err("export GPU runtime unavailable".to_owned());
        };
        mondrian_renderer::D3D12ResidentEncodeAdapter::new(
            &backend.context.device,
            &backend.context.queue,
            contract,
        )
        .map_err(|error| error.to_string())
    }

    #[cfg(target_os = "linux")]
    pub(super) fn create_resident_encode_adapter(
        &mut self,
        contract: mondrian_renderer::ResidentEncodeAdapterContract,
    ) -> Result<mondrian_renderer::VulkanCudaResidentEncodeAdapter, String> {
        self.ensure_ready()
            .map_err(|reason| format!("export GPU runtime unavailable: {reason:?}"))?;
        let ExportGpuExecutionRuntimeState::Ready { backend, .. } = &self.state else {
            return Err("export GPU runtime unavailable".to_owned());
        };
        mondrian_renderer::VulkanCudaResidentEncodeAdapter::new(
            &backend.context.device,
            &backend.context.queue,
            contract,
        )
        .map_err(|error| error.to_string())
    }

    #[cfg(target_os = "macos")]
    pub(super) fn create_resident_encode_adapter(
        &mut self,
        contract: mondrian_renderer::ResidentEncodeAdapterContract,
    ) -> Result<mondrian_renderer::MetalResidentEncodeAdapter, String> {
        self.ensure_ready()
            .map_err(|reason| format!("export GPU runtime unavailable: {reason:?}"))?;
        let ExportGpuExecutionRuntimeState::Ready { backend, .. } = &self.state else {
            return Err("export GPU runtime unavailable".to_owned());
        };
        mondrian_renderer::MetalResidentEncodeAdapter::new(
            &backend.context.device,
            &backend.context.queue,
            contract,
        )
        .map_err(|error| error.to_string())
    }

    pub(super) fn device_frontier(
        &mut self,
    ) -> Option<(
        mondrian_effects::EffectGpuFrameDevice,
        std::sync::Arc<mondrian_renderer::GpuContext>,
    )> {
        self.ensure_ready().ok()?;
        let ExportGpuExecutionRuntimeState::Ready { backend, .. } = &self.state else {
            return None;
        };
        Some((
            backend.context.effect_frontier_device()?,
            std::sync::Arc::clone(&backend.context),
        ))
    }

    pub(super) fn execute_heterogeneous(
        &mut self,
        request: HeterogeneousGpuContinuationRequest,
        completion: mondrian_effects::PreparedHeterogeneousCpuCompletion,
        cancellation: &ExecutionCancellationToken,
    ) -> Result<HeterogeneousGpuCompletedFrame, ExportHeterogeneousGpuExecutionError> {
        #[cfg(test)]
        if FORCE_GPU_BOUNDARY_FAILURE.with(|cell| cell.get()) {
            return Err(ExportHeterogeneousGpuExecutionError::BackendUnavailable {
                reason: ExportGpuOutputFallbackReason::ContextUnavailable,
            });
        }
        self.ensure_ready().map_err(|reason| {
            ExportHeterogeneousGpuExecutionError::BackendUnavailable { reason }
        })?;
        let deadline = Instant::now().checked_add(EXPORT_GPU_READBACK_TIMEOUT).ok_or(
            ExportHeterogeneousGpuExecutionError::from(
                HeterogeneousGpuContinuationError::DeadlineExceeded,
            ),
        )?;
        let sampling = completion.evidence().sampling();
        match &mut self.state {
            ExportGpuExecutionRuntimeState::Ready { backend, .. } => backend
                .heterogeneous_runtime
                .execute_to_cpu(request, completion, cancellation, deadline, sampling)
                .map_err(Into::into),
            ExportGpuExecutionRuntimeState::Cold
            | ExportGpuExecutionRuntimeState::Backoff { .. } => {
                Err(ExportHeterogeneousGpuExecutionError::BackendUnavailable {
                    reason: ExportGpuOutputFallbackReason::ContextUnavailable,
                })
            }
        }
    }
}

pub(super) const fn export_gpu_error_requires_backend_backoff(
    error: &ExportGpuOutputExecutionError,
) -> bool {
    matches!(error, ExportGpuOutputExecutionError::DeviceTimedOut)
}

// Native decoders retain reference surfaces between cuts, outside the
// renderer's active texture grant. Reserve room for those pools and the
// output/readback boundary by limiting two source and two composite working
// textures to one eighth of local memory before requesting native import.
// This is a route preference, never a change to delivery precision or size.
pub(super) fn export_native_decode_fits(
    device_local_bytes: Option<u64>,
    source: Resolution,
    canvas: Resolution,
) -> bool {
    let Some(capacity) = device_local_bytes else {
        return true;
    };
    let pixels = |r: Resolution| u64::from(r.width) * u64::from(r.height);
    let pair_bytes = 2 * u64::from(mondrian_renderer::product_gpu_working_bytes_per_pixel());
    pixels(source).saturating_add(pixels(canvas)) <= capacity / 8 / pair_bytes
}

pub(super) fn build_export_gpu_output_runtime(
    resource_pool_options: GpuColorFrameWgpuResourcePoolOptions,
) -> Result<Box<ExportGpuOutputBackend>, String> {
    let runtime = TokioRuntimeBuilder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|err| format!("build gpu runtime failed: {err}"))?;
    let context = runtime
        .block_on(GpuContext::new())
        .map_err(|err| format!("create gpu context failed: {err}"))?;
    let resource_pool = Arc::new(GpuColorFrameWgpuResourcePool::new(resource_pool_options));
    let heterogeneous_runtime = HeterogeneousGpuContinuationRuntime::with_resource_pool(
        Arc::clone(&context),
        Arc::clone(&resource_pool),
    )
    .map_err(|err| format!("create heterogeneous GPU continuation runtime failed: {err}"))?;
    Ok(Box::new(ExportGpuOutputBackend {
        device_local_bytes: mondrian_renderer::query_gpu_device_memory_capacity(&context.device)
            .map(|capacity| capacity.device_local_bytes()),
        visual: None,
        native_import: None,
        clean_plate: None,
        displacement: None,
        context,
        runtime: GpuColorExecutionSession::with_resource_pool(resource_pool)
            .map_err(|err| format!("create GPU output runtime failed: {err}"))?,
        heterogeneous_runtime,
    }))
}

fn discover_export_gpu_adapter_identity(
) -> Result<crate::hardware_encoding::ActiveGraphicsAdapterIdentity, String> {
    let runtime = TokioRuntimeBuilder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("build adapter-admission runtime failed: {error}"))?;
    let instance =
        wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    let adapter = runtime
        .block_on(
            mondrian_renderer::request_adapter_with_native_video_preference(
                &instance,
                &wgpu::RequestAdapterOptions {
                    power_preference: wgpu::PowerPreference::HighPerformance,
                    compatible_surface: None,
                    force_fallback_adapter: false,
                    apply_limit_buckets: false,
                },
            ),
        )
        .map_err(|error| format!("request adapter evidence failed: {error}"))?;
    Ok(crate::hardware_encoding::ActiveGraphicsAdapterIdentity::from(&adapter.get_info()))
}

struct ExportGpuReadbackMapLease<'a> {
    buffer: &'a wgpu::Buffer,
}

impl<'a> ExportGpuReadbackMapLease<'a> {
    fn new(buffer: &'a wgpu::Buffer) -> Self {
        Self { buffer }
    }
}

impl Drop for ExportGpuReadbackMapLease<'_> {
    fn drop(&mut self) {
        self.buffer.unmap();
    }
}

/// Serialize while the completed GPU mapping is borrowed. The view drops
/// before the lease unmaps on success, rejection, cancellation or unwind.
pub(super) fn with_mapped_readback<T>(
    device: &wgpu::Device,
    readback: &wgpu::Buffer,
    submission_index: &wgpu::SubmissionIndex,
    cancellation: &ExecutionCancellationToken,
    deadline: Instant,
    serialize: impl FnOnce(&[u8]) -> Result<T, ExportGpuOutputExecutionError>,
) -> Result<T, ExportGpuOutputExecutionError> {
    let slice = readback.slice(..);
    let (tx, rx) = mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |result| {
        let _ = tx.send(result);
    });
    let _map_lease = ExportGpuReadbackMapLease::new(readback);

    loop {
        match rx.try_recv() {
            Ok(Ok(())) => break,
            Ok(Err(_)) | Err(mpsc::TryRecvError::Disconnected) => {
                return Err(ExportGpuOutputFallbackReason::ReadbackMapFailed.into());
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
        let poll_timeout =
            export_gpu_readback_poll_timeout(cancellation.is_canceled(), Instant::now(), deadline)?;
        accept_export_gpu_readback_poll(device.poll(wgpu::PollType::Wait {
            submission_index: Some(submission_index.clone()),
            timeout: Some(poll_timeout),
        }))?;
    }
    let mapped = slice
        .get_mapped_range()
        .map_err(|_| ExportGpuOutputFallbackReason::ReadbackMapFailed)?;
    if cancellation.is_canceled() {
        return Err(ExportGpuOutputExecutionError::Canceled);
    }
    let serialized = serialize(&mapped);
    drop(mapped);
    serialized
}

pub(super) fn accept_export_gpu_readback_poll(
    result: Result<wgpu::PollStatus, wgpu::PollError>,
) -> Result<(), ExportGpuOutputExecutionError> {
    match result {
        Ok(_) | Err(wgpu::PollError::Timeout) => Ok(()),
        Err(wgpu::PollError::WrongSubmissionIndex(_, _)) => {
            Err(ExportGpuOutputFallbackReason::ReadbackMapFailed.into())
        }
    }
}

pub(super) fn export_gpu_readback_poll_timeout(
    canceled: bool,
    now: Instant,
    deadline: Instant,
) -> Result<Duration, ExportGpuOutputExecutionError> {
    if canceled {
        return Err(ExportGpuOutputExecutionError::Canceled);
    }
    let remaining = deadline
        .checked_duration_since(now)
        .ok_or(ExportGpuOutputExecutionError::DeviceTimedOut)?;
    let poll_timeout = remaining.min(EXPORT_GPU_READBACK_POLL_SLICE);
    if poll_timeout.is_zero() {
        return Err(ExportGpuOutputExecutionError::DeviceTimedOut);
    }
    Ok(poll_timeout)
}

#[derive(Clone, Copy)]
pub(super) enum ExportGpuBoundaryInput<'a> {
    Cpu(&'a CpuColorFrame),
    Gpu(&'a GpuColorFrameHandle),
}

fn execute_export_gpu_output_boundary_with_backend(
    backend: &mut ExportGpuOutputBackend,
    frame: ExportGpuBoundaryInput<'_>,
    boundary: &ProgramOutputBoundary,
    delivery_pixels: ExportDeliveryPixelContract,
    active_grant: RenderGpuOutputExecutionResourceGrant,
    cancellation: &ExecutionCancellationToken,
    canvas: &mut Vec<u8>,
) -> Result<ExportGpuOutputAttemptOutcome, ExportGpuOutputExecutionError> {
    if cancellation.is_canceled() {
        return Err(ExportGpuOutputExecutionError::Canceled);
    }
    let mut encoder =
        backend.context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("mondrian-export-gpu-output-boundary"),
        });

    let ExportDeliveryPixelContract { frame: frame_contract, legalizer, .. } = delivery_pixels;
    let boundary_texture_format = if legalizer.is_active()
        && matches!(frame_contract, ExportFrameContract::EncodedRgba8Unorm)
    {
        GpuColorFrameTextureFormat::Rgba16Float
    } else {
        frame_contract.gpu_boundary_texture_format()
    };
    let gpu_options = RenderColorTransformGpuOptions {
        output_residency: ColorFrameResidency::Cpu,
        ..RenderColorTransformGpuOptions::default()
    };
    let input = match frame {
        ExportGpuBoundaryInput::Cpu(frame) => GpuProgramInput::Cpu(frame),
        ExportGpuBoundaryInput::Gpu(frame) => GpuProgramInput::Gpu(frame),
    };
    let mut record = backend
        .runtime
        .record_program_output(
            boundary,
            input,
            boundary_texture_format,
            gpu_options,
            active_grant,
            GpuColorBackendContext {
                device: &backend.context.device,
                queue: &backend.context.queue,
                encoder: &mut encoder,
                load_op: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
            },
        )
        .map_err(|error| match error {
            GpuProgramOutputError::ActiveWorkingSet => ExportGpuOutputExecutionError::Fallback(
                ExportGpuOutputFallbackReason::ActiveWorkingSetRejected,
            ),
            _ => ExportGpuOutputExecutionError::Fallback(
                ExportGpuOutputFallbackReason::RecordBoundaryFailed,
            ),
        })?;

    let submission_index = backend.context.queue.submit(std::iter::once(encoder.finish()));
    let readback_buffer =
        record.take_readback_buffer().ok_or(ExportGpuOutputExecutionError::Fallback(
            ExportGpuOutputFallbackReason::MissingReadbackBuffer,
        ))?;
    let readback_plan = match boundary_texture_format {
        GpuColorFrameTextureFormat::Rgba16Unorm => {
            return Err(ExportGpuOutputFallbackReason::ReadbackUnpackFailed.into());
        }
        GpuColorFrameTextureFormat::Rgba8Unorm => {
            GpuColorFrameReadbackPlan::encoded_rgba8(record.output().clone())
                .map_err(|_| ExportGpuOutputFallbackReason::ReadbackUnpackFailed)?
        }
        GpuColorFrameTextureFormat::Rgba16Float => {
            GpuColorFrameReadbackPlan::encoded_rgba16float(record.output().clone())
                .map_err(|_| ExportGpuOutputFallbackReason::ReadbackUnpackFailed)?
        }
        GpuColorFrameTextureFormat::Rgba32Float => {
            GpuColorFrameReadbackPlan::encoded_rgba32float(record.output().clone())
                .map_err(|_| ExportGpuOutputFallbackReason::ReadbackUnpackFailed)?
        }
    };
    let deadline = Instant::now()
        .checked_add(EXPORT_GPU_READBACK_TIMEOUT)
        .ok_or(ExportGpuOutputExecutionError::DeviceTimedOut)?;
    let pipe_bytes = with_mapped_readback(
        &backend.context.device,
        &readback_buffer,
        &submission_index,
        cancellation,
        deadline,
        |mapped| {
            Ok(match boundary_texture_format {
                GpuColorFrameTextureFormat::Rgba16Unorm => {
                    return Err(ExportGpuOutputFallbackReason::ReadbackUnpackFailed.into());
                }
                GpuColorFrameTextureFormat::Rgba8Unorm => {
                    let actual = readback_plan
                        .unpack_mapped_rgba8(mapped)
                        .map_err(|_| ExportGpuOutputFallbackReason::ReadbackUnpackFailed)?;
                    // The RGBA8 boundary and FFmpeg RGBA8 pipe have identical
                    // packed storage. The readback plan stripped row padding;
                    // move that allocation into the pipe rather than copying it.
                    debug_assert_eq!(frame_contract, ExportFrameContract::EncodedRgba8Unorm);
                    actual.into_rgba()
                }
                GpuColorFrameTextureFormat::Rgba32Float
                    if matches!(frame_contract, ExportFrameContract::EncodedRgba16Unorm)
                        && !legalizer.is_active() =>
                {
                    frame_contract.pack_rgba32float_readback_into(
                        mapped,
                        readback_plan.extent.width,
                        readback_plan.extent.height,
                        readback_plan.padded_bytes_per_row,
                        std::mem::take(canvas),
                    )?
                }
                GpuColorFrameTextureFormat::Rgba16Float
                | GpuColorFrameTextureFormat::Rgba32Float => {
                    let mut f32_data = match boundary_texture_format {
                        GpuColorFrameTextureFormat::Rgba16Float => {
                            readback_plan.unpack_mapped_rgba16float(mapped)
                        }
                        _ => readback_plan.unpack_mapped_rgba32float(mapped),
                    }
                    .map_err(|_| ExportGpuOutputFallbackReason::ReadbackUnpackFailed)?;
                    if legalizer.is_active() {
                        let compliance =
                            SignalComplianceContract::normalized_rgb(boundary.output_color_space())
                                .map_err(|_| ExportGpuOutputFallbackReason::RecordBoundaryFailed)?;
                        legalize_encoded_rgba_f32(
                            bytemuck::cast_slice_mut(&mut f32_data),
                            compliance,
                            legalizer,
                        )
                        .map_err(|_| ExportGpuOutputFallbackReason::ReadbackUnpackFailed)?;
                    }
                    delivery_pixels.pack_float(
                        &f32_data,
                        record.output().descriptor().alpha,
                        canvas,
                    )?
                }
            })
        },
    )?;
    if cancellation.is_canceled() {
        return Err(ExportGpuOutputExecutionError::Canceled);
    }
    if let Some(visual) = backend.visual.as_ref() {
        visual.clear_frame_resources();
    }
    backend.runtime.clear_frame_resources();

    Ok(ExportGpuOutputAttemptOutcome {
        pipe_bytes,
        stage_diagnostics: record.stage_diagnostics(),
    })
}

fn execute_export_gpu_output_boundary_resident_with_backend(
    backend: &mut ExportGpuOutputBackend,
    frame: ExportGpuBoundaryInput<'_>,
    boundary: &ProgramOutputBoundary,
    boundary_texture_format: GpuColorFrameTextureFormat,
    active_grant: RenderGpuOutputExecutionResourceGrant,
    cancellation: &ExecutionCancellationToken,
) -> Result<ExportGpuResidentOutputAttemptOutcome, ExportGpuOutputExecutionError> {
    if cancellation.is_canceled() {
        return Err(ExportGpuOutputExecutionError::Canceled);
    }
    let mut encoder =
        backend.context.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("mondrian-export-resident-output-boundary"),
        });
    let options = RenderColorTransformGpuOptions {
        output_residency: ColorFrameResidency::Gpu,
        ..RenderColorTransformGpuOptions::default()
    };
    let input = match frame {
        ExportGpuBoundaryInput::Cpu(frame) => GpuProgramInput::Cpu(frame),
        ExportGpuBoundaryInput::Gpu(frame) => GpuProgramInput::Gpu(frame),
    };
    let record = backend
        .runtime
        .record_program_output(
            boundary,
            input,
            boundary_texture_format,
            options,
            active_grant,
            GpuColorBackendContext {
                device: &backend.context.device,
                queue: &backend.context.queue,
                encoder: &mut encoder,
                load_op: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
            },
        )
        .map_err(|error| match error {
            GpuProgramOutputError::ActiveWorkingSet => ExportGpuOutputExecutionError::Fallback(
                ExportGpuOutputFallbackReason::ActiveWorkingSetRejected,
            ),
            _ => ExportGpuOutputExecutionError::Fallback(
                ExportGpuOutputFallbackReason::RecordBoundaryFailed,
            ),
        })?;
    backend.context.queue.submit(std::iter::once(encoder.finish()));
    let source = backend
        .runtime
        .take_resident_encoder_input(record.output())
        .map_err(|_| ExportGpuOutputFallbackReason::RecordBoundaryFailed)?;
    if let Some(visual) = backend.visual.as_ref() {
        visual.clear_frame_resources();
    }
    backend.runtime.clear_frame_resources();
    Ok(ExportGpuResidentOutputAttemptOutcome {
        source,
        stage_diagnostics: record.stage_diagnostics(),
    })
}
