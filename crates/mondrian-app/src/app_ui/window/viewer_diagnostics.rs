use super::*;

pub(super) fn trace_color_output_runtime(
    diagnostics: RenderGpuOutputBoundaryRuntimeDiagnostics,
    display_output_contract: &AppUiDisplayOutputContract,
) {
    let surface_color_contract = display_output_contract.surface_color;
    tracing::trace!(
        surface_format = ?surface_color_contract.format,
        surface_color_space = ?surface_color_contract.color_space,
        surface_encoding = ?surface_color_contract.encoding,
        surface_hdr_mode = ?surface_color_contract.hdr_mode,
        display_name = ?display_output_contract.display_target.name,
        display_position = ?display_output_contract.display_target.position,
        display_physical_size = ?display_output_contract.display_target.physical_size,
        display_scale_factor_ppm = display_output_contract.display_target.scale_factor_ppm,
        display_refresh_rate_millihertz =
            ?display_output_contract.display_target.refresh_rate_millihertz,
        display_hdr_info = ?display_output_contract.display_hdr_info,
        display_tone_map_headroom =
            ?display_output_contract.display_hdr_info.tone_map_headroom(),
        available_surface_format_count = display_output_contract.available_formats.len(),
        format_color_space_count = display_output_contract.format_color_spaces.len(),
        format_color_spaces = ?display_output_contract.format_color_spaces,
        present_modes = ?display_output_contract.present_modes,
        alpha_modes = ?display_output_contract.alpha_modes,
        shader_cache_entries = diagnostics.shader_cache.entries,
        shader_cache_hits = diagnostics.shader_cache.hits,
        shader_cache_misses = diagnostics.shader_cache.misses,
        shader_cache_extraction_failures = diagnostics.shader_cache.extraction_failures,
        backend_prep_resource_entries = diagnostics.backend_prep.resources.entries,
        backend_object_entries = diagnostics.backend_objects.entries,
        backend_object_hits = diagnostics.backend_objects.hits,
        backend_object_misses = diagnostics.backend_objects.misses,
        backend_object_failures = diagnostics.backend_objects.failures,
        frame_table_entries = diagnostics.frame_table_entries,
        next_frame_id = diagnostics.next_frame_id,
        "app UI GPU output color runtime diagnostics"
    );
}

pub(super) fn viewer_gpu_output_diagnostics(
    host: &AppUiHost,
    telemetry: &AppUiViewerGpuOutputTelemetry,
    display_target: &AppUiDisplayTarget,
    runtime_report: RenderGpuOutputRuntimeDiagnosticsReport,
    display_snapshot: Option<&mondrian_core::display_contract::DisplayOutputSnapshot>,
    display_calibration: Option<&mondrian_core::display_calibration::DisplayCalibrationLut3d>,
    display_calibration_rendering_intent: Option<mondrian_core::IccRenderingIntent>,
    renderer_adapter: Option<&AppUiRendererAdapterDiagnostics>,
    frame_metrics: AppUiFrameMetrics,
) -> AppUiViewerGpuOutputDiagnostics {
    let mut diagnostics = telemetry.diagnostics(runtime_report);
    if viewer_gpu_output_diagnostics_output_path().is_some() {
        diagnostics.qualification_run_id = viewer_qualification_run_id();
        diagnostics.process_instance_id = Some(viewer_process_instance_id().to_owned());
        diagnostics.process_id = Some(std::process::id());
        diagnostics.qualification_record_sequence = Some(next_viewer_qualification_record());
        diagnostics.runtime_image_sha256 = viewer_runtime_image_sha256();
    }
    diagnostics.last_color_rejection = host.current_viewer_color_rejection();
    if let Some(issue) = diagnostics.display_issue_summary.as_mut() {
        issue.display_target = Some(display_target.clone());
    }
    diagnostics.display_snapshot = display_snapshot.map(DisplaySnapshotDiagnostics::from_snapshot);
    diagnostics.display_output_contract = display_snapshot.cloned();
    diagnostics.display_calibration_identity_sha256 = display_calibration.map(|calibration| {
        calibration
            .identity()
            .as_bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<Vec<_>>()
            .join("")
    });
    diagnostics.display_calibration_rendering_intent =
        display_calibration.map(|_| display_calibration_rendering_intent.unwrap_or_default());
    diagnostics.renderer_adapter = renderer_adapter.cloned();
    diagnostics.display_target = Some(display_target.clone());
    diagnostics.ui_surface_carrier_active = frame_metrics.surface_carrier_active;
    diagnostics.ui_surface_carrier_target_rebuilt = frame_metrics.surface_carrier_target_rebuilt;
    diagnostics.presented_external_texture_batches = frame_metrics.external_texture_batches;
    diagnostics.presented_surface_code_value_batches = frame_metrics.surface_code_value_batches;
    diagnostics.presented_device_code_value_batches = frame_metrics.device_code_value_batches;
    diagnostics
}

pub(super) fn trace_viewer_gpu_output_telemetry(
    host: &AppUiHost,
    telemetry: &AppUiViewerGpuOutputTelemetry,
    display_target: &AppUiDisplayTarget,
    runtime_report: RenderGpuOutputRuntimeDiagnosticsReport,
    display_snapshot: Option<&mondrian_core::display_contract::DisplayOutputSnapshot>,
    display_calibration: Option<&mondrian_core::display_calibration::DisplayCalibrationLut3d>,
    display_calibration_rendering_intent: Option<mondrian_core::IccRenderingIntent>,
    renderer_adapter: Option<&AppUiRendererAdapterDiagnostics>,
    frame_metrics: AppUiFrameMetrics,
) {
    let diagnostics = viewer_gpu_output_diagnostics(
        host,
        telemetry,
        display_target,
        runtime_report,
        display_snapshot,
        display_calibration,
        display_calibration_rendering_intent,
        renderer_adapter,
        frame_metrics,
    );
    tracing::trace!(
        invocations = diagnostics.invocations,
        non_workspace_skips = diagnostics.non_workspace_skips,
        current_skips = diagnostics.current_skips,
        loading_skips = diagnostics.loading_skips,
        unavailable_skips = diagnostics.unavailable_skips,
        invalid_texture_keys = diagnostics.invalid_texture_keys,
        display_contract_blockers = diagnostics.display_contract_blockers,
        display_contract_hdr_surface_blockers = diagnostics.display_contract_hdr_surface_blockers,
        display_contract_surface_color_space_blockers =
            diagnostics.display_contract_surface_color_space_blockers,
        display_presentation_reconfigure_candidates =
            diagnostics.display_presentation_reconfigure_candidates,
        display_presentation_payload_blockers = diagnostics.display_presentation_payload_blockers,
        display_presentation_unsupported_contracts =
            diagnostics.display_presentation_unsupported_contracts,
        ui_surface_carrier_active = diagnostics.ui_surface_carrier_active,
        ui_surface_carrier_target_rebuilt = diagnostics.ui_surface_carrier_target_rebuilt,
        presented_external_texture_batches = diagnostics.presented_external_texture_batches,
        presented_surface_code_value_batches = diagnostics.presented_surface_code_value_batches,
        presented_device_code_value_batches = diagnostics.presented_device_code_value_batches,
        creative_lut_cache_hits = diagnostics
            .compositor_creative_luts
            .map_or(0, |value| value.cache_hits),
        creative_lut_cache_misses = diagnostics
            .compositor_creative_luts
            .map_or(0, |value| value.cache_misses),
        creative_lut_texture_uploads = diagnostics
            .compositor_creative_luts
            .map_or(0, |value| value.texture_uploads),
        creative_lut_resident_entries = diagnostics
            .compositor_creative_luts
            .map_or(0, |value| value.resident_entries),
        creative_lut_resident_texture_bytes = diagnostics
            .compositor_creative_luts
            .map_or(0, |value| value.resident_texture_bytes),
        record_failures = diagnostics.record_failures,
        missing_output_textures = diagnostics.missing_output_textures,
        registered_frames = diagnostics.registered_frames,
        rejected_external_frames = diagnostics.rejected_external_frames,
        stage_total_stages = diagnostics.stage_total_stages,
        stage_upload_stages = diagnostics.stage_upload_stages,
        stage_gpu_color_stages = diagnostics.stage_gpu_color_stages,
        stage_readback_stages = diagnostics.stage_readback_stages,
        stage_gpu_blockers = diagnostics.stage_gpu_blockers,
        stage_gpu_shader_module_blockers = diagnostics.stage_gpu_shader_module_blockers,
        stage_gpu_ocio_resource_blockers = diagnostics.stage_gpu_ocio_resource_blockers,
        stage_gpu_wrapper_blockers = diagnostics.stage_gpu_wrapper_blockers,
        stage_gpu_render_pipeline_blockers = diagnostics.stage_gpu_render_pipeline_blockers,
        stage_pixels = diagnostics.stage_pixels,
        viewer_output_health_status = ?diagnostics.health.status,
        viewer_output_ready = diagnostics.health.viewer_output_ready,
        native_gpu_boundary_ready = diagnostics.health.native_gpu_boundary_ready,
        display_boundary_ready = diagnostics.health.display_boundary_ready,
        presentation_ready = diagnostics.health.presentation_ready,
        stage_sequence_ready = diagnostics.health.stage_sequence_ready,
        no_gpu_blockers = diagnostics.health.no_gpu_blockers,
        output_texture_available = diagnostics.health.output_texture_available,
        external_texture_registered = diagnostics.health.external_texture_registered,
        health_count_waiting = diagnostics.health_counts.waiting,
        health_count_blocked = diagnostics.health_counts.blocked,
        health_count_failed = diagnostics.health_counts.failed,
        health_count_rejected = diagnostics.health_counts.rejected,
        health_count_degraded = diagnostics.health_counts.degraded,
        health_count_ready = diagnostics.health_counts.ready,
        last_preview_candidate_id = diagnostics.last_preview_candidate_id,
        last_preview_candidate_state = ?diagnostics.last_preview_candidate_state,
        last_frame_context = ?diagnostics.last_frame_context,
        last_color_rejection = ?diagnostics.last_color_rejection,
        last_display_contract_blocker = ?diagnostics.last_display_contract_blocker,
        last_display_presentation_readiness = ?diagnostics.last_display_presentation_readiness,
        display_issue_summary = ?diagnostics.display_issue_summary,
        last_outcome = ?diagnostics.last_outcome,
        "app UI viewer GPU output telemetry"
    );
    write_viewer_gpu_output_diagnostics_if_needed(&diagnostics);
}

/// One process-owned diagnostic stream, independent of Window/Device generations.
/// Counts describe published health observations, not unique frames or GPU work.
pub(super) struct ViewerGpuOutputDiagnosticStream {
    pub(super) path: PathBuf,
    pub(super) counts: AppUiViewerGpuOutputHealthCounts,
}

impl ViewerGpuOutputDiagnosticStream {
    pub(super) fn write(
        &mut self,
        diagnostics: &AppUiViewerGpuOutputDiagnostics,
    ) -> anyhow::Result<()> {
        // Advance before I/O: a lost observation remains detectable by replay.
        self.counts.record(diagnostics.health.status);
        write_viewer_gpu_output_diagnostics_to_path(&self.path, diagnostics, self.counts)
    }
}

fn write_viewer_gpu_output_diagnostics_if_needed(diagnostics: &AppUiViewerGpuOutputDiagnostics) {
    let Some(path) = viewer_gpu_output_diagnostics_output_path() else {
        return;
    };
    static STREAM: OnceLock<Mutex<ViewerGpuOutputDiagnosticStream>> = OnceLock::new();
    let stream = STREAM.get_or_init(|| {
        Mutex::new(ViewerGpuOutputDiagnosticStream {
            path: path.clone(),
            counts: AppUiViewerGpuOutputHealthCounts::default(),
        })
    });
    let result = (|| {
        let mut stream = stream
            .lock()
            .map_err(|_| anyhow::anyhow!("Viewer diagnostic stream poisoned"))?;
        anyhow::ensure!(
            stream.path == path,
            "Viewer diagnostic destination changed within a process"
        );
        stream.write(diagnostics)
    })();
    if let Err(err) = result {
        tracing::warn!(
            output_path = %path.display(),
            "failed to write viewer GPU output diagnostics JSONL: {err:?}"
        );
    }
}

fn write_viewer_gpu_output_diagnostics_to_path(
    path: &Path,
    diagnostics: &AppUiViewerGpuOutputDiagnostics,
    health_counts: AppUiViewerGpuOutputHealthCounts,
) -> anyhow::Result<()> {
    #[derive(serde::Serialize)]
    struct Record<'a> {
        #[serde(flatten)]
        snapshot: &'a AppUiViewerGpuOutputDiagnostics,
        health_counts: AppUiViewerGpuOutputHealthCounts,
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let report_json = serde_json::to_string(&Record { snapshot: diagnostics, health_counts })?;
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(file, "{report_json}")?;
    Ok(())
}

pub(super) fn viewer_gpu_output_diagnostics_output_path() -> Option<PathBuf> {
    std::env::var_os(VIEWER_GPU_OUTPUT_DIAGNOSTICS_OUTPUT_ENV).map(PathBuf::from)
}

fn viewer_qualification_run_id() -> Option<String> {
    std::env::var(VIEWER_QUALIFICATION_RUN_ID_ENV)
        .ok()
        .filter(|value| !value.trim().is_empty())
}

fn viewer_process_instance_id() -> &'static str {
    static PROCESS_INSTANCE_ID: OnceLock<String> = OnceLock::new();
    PROCESS_INSTANCE_ID.get_or_init(|| uuid::Uuid::new_v4().to_string()).as_str()
}

fn next_viewer_qualification_record() -> u64 {
    static RECORD_SEQUENCE: AtomicU64 = AtomicU64::new(1);
    RECORD_SEQUENCE.fetch_add(1, Ordering::Relaxed)
}

pub(super) fn viewer_runtime_image_sha256() -> Option<String> {
    static RUNTIME_IMAGE_SHA256: OnceLock<Option<String>> = OnceLock::new();
    RUNTIME_IMAGE_SHA256
        .get_or_init(|| {
            let started = Instant::now();
            #[cfg(target_os = "linux")]
            let mut file = File::open("/proc/self/exe").ok()?;
            #[cfg(not(target_os = "linux"))]
            let mut file = File::open(std::env::current_exe().ok()?).ok()?;
            let mut buffer = [0_u8; 128 * 1024];
            let mut hasher = Sha256::new();
            loop {
                let read = file.read(&mut buffer).ok()?;
                if read == 0 {
                    break;
                }
                hasher.update(&buffer[..read]);
            }
            let identity = format!("{:x}", hasher.finalize());
            tracing::debug!(
                elapsed_us = started.elapsed().as_micros(),
                "Viewer runtime image identity initialized"
            );
            Some(identity)
        })
        .clone()
}
