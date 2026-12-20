use super::*;

pub(super) fn trace_window_gpu_profile_samples(
    profile: &mut mondrian_renderer::profile::GpuTimestampQueryRing,
    generation: Option<ViewerGpuDeviceGenerationId>,
) {
    for sample in profile.take_completed() {
        tracing::info!(
            target: "mondrian_app::gpu_profile",
            device_generation = ?generation.map(ViewerGpuDeviceGenerationId::get),
            sample_id = sample.token.id(),
            gpu_execution_us = sample.elapsed_us,
            stages_json = %serde_json::to_string(&sample.stages).expect("integer GPU stage timings"),
            discarded_samples = profile.discarded_samples(),
            "Window GPU hardware timestamp sample"
        );
    }
}

fn record_window_viewer_gpu_profile(
    runtime: &mut ViewerGpuExecutionRuntime,
    profile: Option<&mut mondrian_renderer::profile::GpuTimestampQueryRing>,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    encoder: &mut wgpu::CommandEncoder,
    request: ViewerGpuExecutionRequest<'_>,
    generation: Option<ViewerGpuDeviceGenerationId>,
) -> (
    Result<mondrian_renderer::ViewerGpuExecutionRecord, ViewerGpuExecutionError>,
    Option<mondrian_renderer::profile::GpuTimestampToken>,
) {
    let Some(profile) = profile else {
        return (runtime.record(device, queue, encoder, request), None);
    };
    let scope = match profile.begin_pass_frame(device, encoder) {
        Ok(scope) => scope,
        Err(error) => {
            tracing::error!(%error, "Window GPU timestamp observation failed before recording");
            trace_window_gpu_profile_samples(profile, generation);
            return (runtime.record(device, queue, encoder, request), None);
        }
    };
    let Some((token, mut recorder)) = scope else {
        trace_window_gpu_profile_samples(profile, generation);
        return (runtime.record(device, queue, encoder, request), None);
    };
    let result = runtime.record(device, queue, &mut recorder, request);
    let receipt = recorder.finish();
    let coverage = profile.finish_pass_frame(receipt);
    trace_window_gpu_profile_samples(profile, generation);
    match coverage {
        Ok(true) => {}
        Ok(false) => tracing::warn!("Window GPU timestamp scope has incomplete command coverage"),
        Err(error) => {
            // Recording already happened. A diagnostic failure cannot replace
            // its result or free queries that submitted commands may reference.
            tracing::error!(%error, "Window GPU timestamp recording receipt rejected");
        }
    }
    if result.is_err() {
        if let Err(error) = profile.abandon_frame(token) {
            tracing::error!(%error, "Window GPU timestamp failed-frame abandonment failed");
        }
        (result, None)
    } else {
        (result, Some(token))
    }
}

fn fail_viewer_gpu_frame(host: &AppUiHost, frame: &mut PreviewGpuFrame) {
    if let Some(execution) = frame.take_heterogeneous_gpu_execution() {
        let _ = host.fail_heterogeneous_viewer_gpu(execution);
    }
}

pub(super) fn report_successful_viewer_gpu_fallbacks(
    reasons: &[String],
    mut record_diagnostic: impl FnMut(&str),
) {
    for reason in reasons {
        record_diagnostic(reason);
    }
}

fn retain_viewer_backend_candidate(
    pending: &mut Option<Box<PreviewGpuFrame>>,
    staged: &mut PreviewGpuFrameStaging,
    frame: Box<PreviewGpuFrame>,
) {
    if frame.is_successor_preparation() {
        staged.stage(frame);
    } else {
        debug_assert!(pending.is_none());
        *pending = Some(frame);
    }
}

pub(in crate::app_ui) fn take_window_viewer_gpu_candidate(
    host: &AppUiHost,
    preparation: ViewerGpuPreparation,
    pending: &mut Option<Box<PreviewGpuFrame>>,
    staged: &mut PreviewGpuFrameStaging,
    submission_capacity_full: bool,
) -> Option<PreviewGpuFrameState> {
    let pending_current =
        pending.take().and_then(|frame| host.bind_staged_gpu_frame_for_current(frame));
    let candidate = match preparation {
        ViewerGpuPreparation::Current => {
            let retained_current = pending_current.or_else(|| {
                staged
                    .take_exact(host.viewer_gpu_current_intent())
                    .and_then(|frame| host.bind_staged_gpu_frame_for_current(frame))
            });
            retained_current.map_or_else(
                || host.gpu_preview_frame_for_current_state(),
                PreviewGpuFrameState::Ready,
            )
        }
        ViewerGpuPreparation::Successor => {
            let successor =
                host.viewer_gpu_successor_intent().and_then(|intent| staged.take_exact(intent));
            successor.map_or_else(
                || host.gpu_preview_successor_for_current_state(),
                PreviewGpuFrameState::Ready,
            )
        }
    };
    // Submitted owners retain media until real GPU completion. Their capacity
    // gates new work, not consumption of an already registered physical output
    // or a transparent canvas through the existing presentation ticket.
    if submission_capacity_full && let PreviewGpuFrameState::Ready(frame) = candidate {
        retain_viewer_backend_candidate(pending, staged, frame);
        return None;
    }
    Some(candidate)
}

fn viewer_program_backend_preparation(
    host: &AppUiHost,
    session: &AppUiWindowSession,
) -> Result<mondrian_renderer::ViewerGpuBackendPreparation, String> {
    // Resolve only the canonical Program and existing machine-local monitor
    // policy. This is a device-object plan, never a second color interpretation.
    let context = host.active_program_color_context().map_err(|error| error.to_string())?;
    let boundary = crate::app::preview_cpu_execution::output_boundary_from_color_context(&context)
        .map_err(|error| error.to_string())?;
    let monitor = session
        .display_management_policy
        .resolve_output_color_space(&session.color_engine, boundary.output_color_space())
        .map_err(|error| error.to_string())?;
    let adaptation = RenderMonitorAdaptation::new(
        boundary.output_color_space(),
        monitor,
        session.color_engine.clone(),
    )
    .map_err(|error| error.to_string())?;
    Ok(mondrian_renderer::ViewerGpuBackendPreparation {
        working_color_space: context.working_color_space(),
        program_output_boundary: boundary,
        monitor_adaptation: adaptation,
        output_precision: ViewerGpuOutputPrecision::minimum_for_display(
            monitor,
            session.display_calibration.is_some(),
        ),
        signal_monitoring_active: host.video_scopes_settings().monitoring.is_active(),
        waveform_mode: (session.role == AppUiWindowRole::Workspace
            && host.is_panel_active(PanelKind::Scopes))
        .then_some(host.video_scopes_settings().waveform_mode),
    })
}

pub(super) fn observe_window_viewer_gpu_preroll(session: &AppUiWindowSession, host: &AppUiHost) {
    let _ = host.observe_prepared_viewer_gpu_preroll(|key, output| {
        session.viewer_gpu_presentation.publications.retains_artifact(key, |artifact| {
            artifact.texture_key().as_str() == output.key
        })
    });
}

fn admit_viewer_display(
    session: &mut AppUiWindowSession,
    host: &AppUiHost,
    frame: &mut PreviewGpuFrame,
) -> bool {
    let monitor_color_space = frame.monitor_adaptation.monitor_color_space();
    let presentation_intent = if session.display_calibration.is_some() {
        AppUiSurfacePresentationIntent::SdrSrgb
    } else {
        AppUiSurfacePresentationIntent::DisplayOutput(monitor_color_space)
    };
    let presentation_readiness = session
        .display_output_contract
        .presentation_readiness_for_intent(monitor_color_space, presentation_intent);
    session
        .viewer_gpu_output_telemetry
        .record_display_presentation_readiness(presentation_readiness);
    if presentation_readiness.status != AppUiDisplayPresentationReadinessStatus::Current {
        tracing::warn!(
            sequence_id = %frame.sequence_id,
            frame = frame.frame,
            width = frame.width,
            height = frame.height,
            presentation_readiness = ?presentation_readiness,
            "viewer GPU preview display presentation is not ready for the requested boundary"
        );
    }

    if let Some(ref snapshot) = session.display_snapshot
        && !snapshot.is_valid()
    {
        tracing::warn!(
            sequence_id = %frame.sequence_id,
            frame = frame.frame,
            validation_status = ?snapshot.validation_status,
            blockers = ?snapshot.blockers,
            monitor_profile = ?snapshot.monitor_profile_status,
            hdr_status = ?snapshot.hdr_status,
            "v2 display output contract invalid — blocking preview"
        );
        let preview_blockers =
            crate::app::preview_display_contract::preview_blockers_from_snapshot(snapshot);
        for blocker in &snapshot.blockers {
            host.record_preview_gpu_output_blocker(
                &preview_blockers
                    .iter()
                    .find(|b| b.code() == blocker.code())
                    .cloned()
                    .unwrap_or_else(|| PreviewGpuOutputBlocker::UnsupportedFeature {
                        feature: blocker.code().to_owned(),
                        reason: format!("{blocker:?}"),
                    }),
            );
        }
        unregister_program_scopes_textures(session);
        fail_viewer_gpu_frame(host, frame);
        host.clear_external_viewer_frame();
        return false;
    }

    if let Some(blocker) = session
        .display_output_contract
        .boundary_blocker_for_intent(monitor_color_space, presentation_intent)
    {
        unregister_program_scopes_textures(session);
        session.viewer_gpu_output_telemetry.record_display_contract_blocker(&blocker);
        match &blocker {
            AppUiDisplayBoundaryBlocker::HdrOutputRequiresHdrSurface {
                output_color_space,
                selected_surface_format,
                ..
            } => {
                host.record_preview_gpu_output_blocker(
                    &PreviewGpuOutputBlocker::SurfaceContractMismatch {
                        surface_format: format!("{selected_surface_format:?}"),
                        output_color_space: format!("{output_color_space:?}"),
                    },
                );
            }
            AppUiDisplayBoundaryBlocker::OutputColorSpaceRequiresSurfaceColorSpace {
                output_color_space,
                selected_surface_format,
                ..
            } => {
                host.record_preview_gpu_output_blocker(
                    &PreviewGpuOutputBlocker::SurfaceContractMismatch {
                        surface_format: format!("{selected_surface_format:?}"),
                        output_color_space: format!("{output_color_space:?}"),
                    },
                );
            }
        }
        let supported_surface_color_spaces = session
            .display_output_contract
            .supported_surface_color_spaces_for_selected_format();
        tracing::warn!(
            sequence_id = %frame.sequence_id,
            frame = frame.frame,
            width = frame.width,
            height = frame.height,
            program_output_color_space = ?frame.program_output_boundary.output_color_space(),
            monitor_color_space = ?frame.monitor_adaptation.monitor_color_space(),
            display_target = ?session.display_output_contract.display_target,
            surface_format = ?session.display_output_contract.surface_color.format,
            surface_color_space = ?session.display_output_contract.surface_color.color_space,
            surface_hdr_mode = ?session.display_output_contract.surface_color.hdr_mode,
            supported_surface_color_spaces = ?supported_surface_color_spaces,
            blocker = ?blocker,
            "viewer GPU preview output boundary blocked by display output contract"
        );
        fail_viewer_gpu_frame(host, frame);
        host.clear_external_viewer_frame();
        return false;
    }

    true
}

pub(super) fn prepare_viewer_gpu_preview(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    session: &mut AppUiWindowSession,
    host: &AppUiHost,
) {
    host.sync_native_visual_gui_presence();
    let prepare_started = Instant::now();
    let mut renderer_record_us = None;
    let mut renderer_cpu_stage_timings: Option<ViewerGpuExecutionCpuStageTimings> = None;
    macro_rules! finish_prepare {
        () => {{
            let prepare_duration = prepare_started.elapsed();
            session.viewer_gpu_output_telemetry.record_prepare_duration(prepare_duration);
            if prepare_duration.as_micros() >= u128::from(APP_UI_EVENT_LOOP_SLOW_STAGE_BUDGET_US) {
                tracing::warn!(
                    prepare_duration_us = prepare_duration.as_micros(),
                    ?renderer_record_us,
                    ?renderer_cpu_stage_timings,
                    "slow Window Viewer GPU preparation stage breakdown"
                );
            }
            return;
        }};
    }

    let _ = poll_viewer_heterogeneous_completion(device, session, host);
    if let Some(terminal) = session.viewer_gpu_device_progress.generation_terminal() {
        let fallback_reason = format!(
            "Window Viewer GPU device generation is terminal; publication remains disabled until rebuild: {}",
            terminal.reason
        );
        host.set_effect_frontier_device(None);
        unregister_program_scopes_textures(session);
        if !retire_window_published_gpu_output(session, host) {
            host.clear_external_viewer_frame();
        }
        host.record_preview_gpu_output_blocker(&PreviewGpuOutputBlocker::CpuFallbackRequested {
            reason: fallback_reason.clone(),
        });
        host.request_viewer_cpu_fallback(fallback_reason);
        finish_prepare!();
    }
    let pixels_per_point = UiWindowCoordinates::from_window(&session.window).pixels_per_point();
    let Some(presentation_geometry) = host.viewer_presentation_geometry(pixels_per_point) else {
        clear_viewer_spatial_presentation(session, host);
        session.viewer_gpu_output_telemetry.record_unavailable_skip();
        finish_prepare!();
    };
    let backdrop = {
        let colors = host
            .preferences()
            .viewer_canvas_background
            .paint_colors(&mondrian_ui_theme::current_theme());
        mondrian_renderer::GpuDisplayCalibrationBackdrop {
            canvas: colors[0],
            dark: colors[1],
            light: colors[2],
            tile_size: mondrian_ui_widgets::ViewerCanvasBackground::CHECKER_TILE_SIZE,
            offset: [
                presentation_geometry.visible_rect.x - presentation_geometry.canvas_rect.x,
                presentation_geometry.visible_rect.y - presentation_geometry.canvas_rect.y,
            ],
            pixel_step: [
                presentation_geometry.visible_rect.width
                    / presentation_geometry.presentation.output_width as f32,
                presentation_geometry.visible_rect.height
                    / presentation_geometry.presentation.output_height as f32,
            ],
        }
    };
    if let Err(error) = synchronize_viewer_spatial_presentation(
        session,
        host,
        presentation_geometry.presentation,
        Some(backdrop),
    ) {
        tracing::error!(%error, "Window spatial output retirement could not bind a new still ticket");
        finish_prepare!();
    }
    let submission_in_flight = session.viewer_gpu_submissions.is_occupied();
    let expected_prepared_output = host.exact_prepared_viewer_gpu_output_key();
    let expected_current_output = host.exact_current_viewer_gpu_output_key();
    if let Some(stale) = session.viewer_gpu_presentation.publications.retire_prepared_unless(
        expected_prepared_output.as_ref(),
        expected_current_output.as_ref(),
    ) {
        let _ = host.clear_external_viewer_frame_for_artifact(
            stale.output_key(),
            stale.artifact().texture_key().as_str(),
        );
        session
            .frame_renderer
            .unregister_external_texture(stale.artifact().texture_key());
        drop(stale);
    }
    let program_scopes_requested =
        session.role == AppUiWindowRole::Workspace && host.is_panel_active(PanelKind::Scopes);
    let scopes_settings = host.video_scopes_settings();
    let program_scopes_analysis_identity =
        program_scopes_requested.then_some(scopes_settings.analysis_identity());
    if !program_scopes_requested {
        unregister_program_scopes_textures(session);
        session.program_scopes_refresh_requested = false;
    } else if (session.program_scopes_registered
        && session.program_scopes_analysis_identity != program_scopes_analysis_identity)
        || (!session.program_scopes_registered && !session.program_scopes_refresh_requested)
    {
        // Opening/changing Scopes must renew an already consumed still ticket
        // before admission. Retire the old physical output first; Playback
        // remains the sole authority and preserves timed playback deadlines.
        tracing::debug!(
            previous = ?session.program_scopes_analysis_identity,
            requested = ?program_scopes_analysis_identity,
            "Window Scopes analysis contract changed"
        );
        unregister_program_scopes_textures(session);
        if !retire_window_published_gpu_output(session, host) {
            host.clear_external_viewer_frame();
        }
        if let Err(error) = host.renew_still_frame_demand_after_output_retirement() {
            tracing::error!(%error, "Window Scopes could not bind a new still ticket");
            finish_prepare!();
        }
        session.program_scopes_refresh_requested = true;
    }
    let Some(preparation) = host.viewer_gpu_preparation(Instant::now()) else {
        finish_prepare!();
    };
    let backend_plan = match viewer_program_backend_preparation(host, session) {
        Ok(plan) => plan,
        Err(error) => {
            host.record_preview_gpu_output_blocker(&PreviewGpuOutputBlocker::UnsupportedFeature {
                feature: "viewer_program_backend_preparation".to_owned(),
                reason: error,
            });
            finish_prepare!();
        }
    };
    if !submission_in_flight {
        host.apply_preview_execution_resource_decision(&mut *session.viewer_gpu_execution);
    }

    // Native import copies decoder surfaces into renderer-owned textures. The
    // source must live through that GPU copy, but retaining it until the next
    // decoded frame creates a circular wait when the decoder pool is bounded.
    // Advance copy-fence retirement on every prepare tick, including Loading
    // ticks for a following seek.
    if !submission_in_flight
        && let Err(error) = session.viewer_gpu_execution.retire_completed_native_import_sources()
    {
        let fallback_reason = format!("native video source retirement failed: {error}");
        unregister_program_scopes_textures(session);
        host.record_preview_gpu_output_blocker(&PreviewGpuOutputBlocker::UnsupportedFeature {
            feature: "native_video_source_retirement".to_owned(),
            reason: error.to_string(),
        });
        tracing::warn!("native video source retirement failed: {error}");
        host.request_viewer_cpu_fallback(fallback_reason);
        if !retire_window_published_gpu_output(session, host) {
            host.clear_external_viewer_frame();
        }
        finish_prepare!();
    }

    session.viewer_gpu_output_telemetry.record_invocation();
    if session.role != AppUiWindowRole::Workspace {
        unregister_program_scopes_textures(session);
        session.program_scopes_refresh_requested = false;
        session.viewer_gpu_output_telemetry.record_non_workspace_skip();
        finish_prepare!();
    }
    // Stage a measured slow CPU target first only when the Window has
    // no matching staged picture to bind. Retaining the future horizon
    // before that bind could otherwise evict the exact current candidate.
    let preferred = host.preferred_cpu_lookahead();
    let mut staged = false;
    let mut stage_lookahead = |session: &mut AppUiWindowSession| {
        // An exact current alias can request its successor on this same turn.
        if !staged {
            stage_window_viewer_gpu_lookahead(session, host, preferred);
            staged = true;
        }
    };
    if preferred.is_some_and(|offset| offset > 1)
        && session.pending_viewer_backend_frame.is_none()
        && !session.viewer_gpu_submissions.is_at_capacity()
        && !session.staged_viewer_gpu_successors.contains(host.viewer_gpu_current_intent())
    {
        stage_lookahead(session);
    }
    let current_candidate = take_window_viewer_gpu_candidate(
        host,
        preparation,
        &mut session.pending_viewer_backend_frame,
        &mut session.staged_viewer_gpu_successors,
        session.viewer_gpu_submissions.is_at_capacity(),
    );
    if preparation == ViewerGpuPreparation::Successor || current_candidate.is_none() {
        stage_lookahead(session);
    }
    let Some(current_candidate) = current_candidate else {
        finish_prepare!();
    };
    let mut frame = match current_candidate {
        PreviewGpuFrameState::Ready(frame) => frame,
        PreviewGpuFrameState::Current(candidate) => {
            let physical_slot_is_exact =
                if let Some(output_key) = host.exact_current_viewer_gpu_output_key() {
                    let promotion = session
                        .viewer_gpu_presentation
                        .publications
                        .promote_prepared_exact(&output_key);
                    let exact_output_available = promotion.exact_output_available();
                    if let Some(previous) = promotion.into_retired() {
                        let _ = host.clear_external_viewer_frame_for_artifact(
                            previous.output_key(),
                            previous.artifact().texture_key().as_str(),
                        );
                        session
                            .frame_renderer
                            .unregister_external_texture(previous.artifact().texture_key());
                        drop(previous);
                    }
                    exact_output_available
                } else {
                    false
                };
            let physical_is_exact = physical_slot_is_exact
                && session.viewer_gpu_presentation.published_output().is_some_and(|physical| {
                    host.has_external_viewer_frame_artifact(
                        physical.output_key(),
                        physical.artifact().texture_key().as_str(),
                    )
                });
            if physical_is_exact
                && session.viewer_gpu_device_progress.generation_terminal().is_none()
            {
                let ticket = candidate.presentation_ticket();
                let disposition = host.present_current_viewer_output(
                    candidate,
                    crate::app::preview_runtime::PreviewPresentationCarrier::ExternalGpu,
                );
                if !matches!(disposition, FramePresentationDisposition::NoDemand) {
                    tracing::debug!(
                        target: "mondrian_app::viewer_submission",
                        ?ticket,
                        ?disposition,
                        "Window Viewer consumed exact current physical output"
                    );
                }
                if matches!(
                    disposition,
                    FramePresentationDisposition::Presented(_)
                        | FramePresentationDisposition::NoDemand
                ) {
                    register_current_window_program_scopes(session, device);
                } else {
                    unregister_program_scopes_textures(session);
                    session.program_scopes_refresh_requested = program_scopes_requested;
                }
            } else {
                let _ = retire_window_published_gpu_output(session, host);
                host.clear_external_viewer_frame();
                tracing::warn!(
                    "semantic Viewer output reported Current without an exact Window physical slot"
                );
            }
            session.viewer_gpu_output_telemetry.record_preview_candidate_state(
                AppUiViewerGpuOutputPreviewCandidateState::Current,
                None,
            );
            session.viewer_gpu_output_telemetry.record_current_skip();
            let successor = take_window_viewer_gpu_candidate(
                host,
                ViewerGpuPreparation::Successor,
                &mut session.pending_viewer_backend_frame,
                &mut session.staged_viewer_gpu_successors,
                session.viewer_gpu_submissions.is_at_capacity(),
            );
            let Some(successor) = successor else {
                stage_lookahead(session);
                finish_prepare!();
            };
            match successor {
                PreviewGpuFrameState::Ready(frame) => {
                    stage_lookahead(session);
                    frame
                }
                PreviewGpuFrameState::Unavailable(reason) => {
                    host.observe_stopped_viewer_gpu_preroll(&reason);
                    stage_lookahead(session);
                    finish_prepare!()
                }
                PreviewGpuFrameState::PreparedRaster(intent) => {
                    host.observe_prepared_raster_preroll(intent);
                    stage_lookahead(session);
                    finish_prepare!()
                }
                PreviewGpuFrameState::Prepared => {
                    observe_window_viewer_gpu_preroll(session, host);
                    stage_lookahead(session);
                    finish_prepare!()
                }
                PreviewGpuFrameState::Current(_)
                | PreviewGpuFrameState::Transparent(_)
                | PreviewGpuFrameState::Loading => {
                    stage_lookahead(session);
                    finish_prepare!()
                }
            }
        }
        PreviewGpuFrameState::PreparedRaster(intent) => {
            host.observe_prepared_raster_preroll(intent);
            session.viewer_gpu_output_telemetry.record_current_skip();
            finish_prepare!();
        }
        PreviewGpuFrameState::Prepared => {
            if preparation == ViewerGpuPreparation::Successor {
                observe_window_viewer_gpu_preroll(session, host);
            }
            session.viewer_gpu_output_telemetry.record_current_skip();
            finish_prepare!();
        }
        PreviewGpuFrameState::Transparent(candidate) => {
            let disposition = host.present_transparent_viewer_output(candidate);
            if matches!(
                disposition,
                FramePresentationDisposition::Presented(_) | FramePresentationDisposition::NoDemand
            ) {
                let _ = retire_window_published_gpu_output(session, host);
            }
            unregister_program_scopes_textures(session);
            session.program_scopes_refresh_requested = program_scopes_requested;
            session.viewer_gpu_output_telemetry.record_preview_candidate_state(
                AppUiViewerGpuOutputPreviewCandidateState::Transparent,
                None,
            );
            session.viewer_gpu_output_telemetry.record_current_skip();
            finish_prepare!();
        }
        PreviewGpuFrameState::Loading => {
            // An exact CPU result can be one frame early. Move it to
            // existing staging after trying the current demand. A later
            // turn can then use the same CPU slot for another coordinate.
            if preparation == ViewerGpuPreparation::Current
                && preferred == Some(1)
                && !session.viewer_gpu_submissions.is_at_capacity()
                && host.can_stage_completed_successor()
                && let Some(intent) = host.viewer_gpu_successor_intent()
                && !session.staged_viewer_gpu_successors.contains(intent)
                && let PreviewGpuFrameState::Ready(frame) =
                    host.gpu_preview_successor_for_current_state()
                && frame.is_successor_preparation()
                && frame.playback_intent() == intent
            {
                session.staged_viewer_gpu_successors.stage(frame);
            }
            session.viewer_gpu_output_telemetry.record_preview_candidate_state(
                AppUiViewerGpuOutputPreviewCandidateState::Loading,
                None,
            );
            session.viewer_gpu_output_telemetry.record_loading_skip();
            finish_prepare!();
        }
        PreviewGpuFrameState::Unavailable(reason) => {
            if preparation == ViewerGpuPreparation::Successor {
                host.observe_stopped_viewer_gpu_preroll(&reason);
            }
            unregister_program_scopes_textures(session);
            session.program_scopes_refresh_requested = program_scopes_requested;
            session.viewer_gpu_output_telemetry.record_preview_candidate_state(
                AppUiViewerGpuOutputPreviewCandidateState::Unavailable,
                None,
            );
            session.viewer_gpu_output_telemetry.record_unavailable_skip();
            tracing::debug!(
                code = reason.code(),
                stage = ?reason.stage(),
                detail = reason.detail(),
                "Viewer GPU Preview candidate is unavailable"
            );
            finish_prepare!();
        }
    };
    if !frame.is_successor_preparation()
        && !host.preflight_viewer_gpu_presentation(frame.presentation_ticket())
    {
        finish_prepare!();
    }
    let exact_backend_plan = mondrian_renderer::ViewerGpuBackendPreparation {
        working_color_space: frame.working_color_space,
        program_output_boundary: frame.program_output_boundary.clone(),
        monitor_adaptation: frame.monitor_adaptation.clone(),
        output_precision: ViewerGpuOutputPrecision::minimum_for_display(
            frame.monitor_adaptation.monitor_color_space(),
            session.display_calibration.is_some(),
        ),
        signal_monitoring_active: scopes_settings.monitoring.is_active(),
        waveform_mode: program_scopes_requested.then_some(scopes_settings.waveform_mode),
    };
    if exact_backend_plan != backend_plan {
        // A stale/foreign candidate cannot authorize an unprepared contract or
        // silently compile it on the UI path. Its original deadline remains.
        fail_viewer_gpu_frame(host, &mut frame);
        host.record_preview_gpu_output_blocker(&PreviewGpuOutputBlocker::UnsupportedFeature {
            feature: "viewer_program_backend_preparation_contract".to_owned(),
            reason:
                "candidate Program/monitor contract differs from the canonical prepared backend"
                    .to_owned(),
        });
        finish_prepare!();
    }
    {
        let Some(event_proxy) = session.viewer_backend_event_proxy.clone() else {
            host.record_preview_gpu_output_blocker(&PreviewGpuOutputBlocker::UnsupportedFeature {
                feature: "viewer_program_backend_preparation".to_owned(),
                reason: "native Window preparation wake route is unavailable".to_owned(),
            });
            finish_prepare!();
        };
        let PreviewGpuWorkingInput::GpuComposite { layers } = &frame.working_input;
        // Warm device objects need no cache loan. Record through the existing
        // queue-ordered turnover even while earlier submitted owners retire.
        // A cold contract still waits for their exact completion before the
        // worker may clear/loan caches; neither path renews a picture ticket.
        let preparation = session
            .viewer_gpu_execution
            .backend_is_prepared_for(&backend_plan, layers)
            .and_then(|prepared| {
                if prepared {
                    Ok(mondrian_renderer::ViewerGpuBackendPreparationStatus::Ready)
                } else if submission_in_flight {
                    Ok(mondrian_renderer::ViewerGpuBackendPreparationStatus::Pending)
                } else {
                    session.viewer_gpu_execution.prepare_backend_async(
                        device,
                        queue,
                        backend_plan.clone(),
                        layers,
                        move || {
                            let _ =
                                event_proxy.send_event(AppUiUserEvent::ViewerBackendPreparation);
                        },
                    )
                }
            });
        match preparation {
            Ok(mondrian_renderer::ViewerGpuBackendPreparationStatus::Ready) => {}
            Ok(mondrian_renderer::ViewerGpuBackendPreparationStatus::Pending) => {
                session.viewer_gpu_output_telemetry.record_loading_skip();
                retain_viewer_backend_candidate(
                    &mut session.pending_viewer_backend_frame,
                    &mut session.staged_viewer_gpu_successors,
                    frame,
                );
                finish_prepare!();
            }
            Err(error) => {
                fail_viewer_gpu_frame(host, &mut frame);
                host.record_preview_gpu_output_blocker(
                    &PreviewGpuOutputBlocker::UnsupportedFeature {
                        feature: "viewer_program_backend_preparation".to_owned(),
                        reason: error.to_string(),
                    },
                );
                finish_prepare!();
            }
        }
    }
    let Some(texture_key_base) = ExternalTextureKey::new(format!(
        "{}:{}:{}",
        frame.external_texture_key(),
        presentation_geometry.presentation.key_suffix(),
        backdrop.key_suffix()
    )) else {
        session.viewer_gpu_output_telemetry.record_invalid_texture_key();
        tracing::warn!(
            sequence_id = %frame.sequence_id,
            frame = frame.frame,
            "viewer GPU preview produced an invalid external texture key"
        );
        fail_viewer_gpu_frame(host, &mut frame);
        host.clear_external_viewer_frame();
        finish_prepare!();
    };
    let declared_residency = declared_viewer_gpu_output_residency(&frame);
    session.viewer_gpu_output_telemetry.record_frame_context(
        &frame,
        texture_key_base.as_str().to_owned(),
        declared_residency,
    );
    session.viewer_gpu_output_telemetry.record_preview_candidate_state(
        AppUiViewerGpuOutputPreviewCandidateState::Ready,
        Some(frame.candidate_id()),
    );
    if !admit_viewer_display(session, host, &mut frame) {
        finish_prepare!();
    }

    // Progress capacity is part of submission admission, not fallible
    // post-submit bookkeeping. Once `Queue::submit` returns, committing its
    // exact index through this move-only permit cannot reject the batch.
    let mut progress_permit = match session.viewer_gpu_device_progress.reserve_submission() {
        Ok(permit) => permit,
        Err(ViewerGpuDeviceProgressReserveError::Backpressured) => finish_prepare!(),
        Err(error) => {
            let reason = format!(
                "Window Viewer GPU output is unavailable until the device generation is rebuilt: {error}"
            );
            fail_viewer_gpu_frame(host, &mut frame);
            unregister_program_scopes_textures(session);
            if !retire_window_published_gpu_output(session, host) {
                host.clear_external_viewer_frame();
            }
            host.record_preview_gpu_output_blocker(
                &PreviewGpuOutputBlocker::CpuFallbackRequested { reason: reason.clone() },
            );
            host.request_viewer_cpu_fallback(reason);
            finish_prepare!();
        }
    };
    let completion_signal = progress_permit.completion_signal();
    let reservation = match session.viewer_gpu_submissions.reserve() {
        Ok(reservation) => reservation,
        Err(ViewerGpuSubmissionAdmissionError::Backpressured) => finish_prepare!(),
        Err(ViewerGpuSubmissionAdmissionError::IdentityExhausted) => {
            fail_viewer_gpu_frame(host, &mut frame);
            host.record_preview_gpu_output_blocker(&PreviewGpuOutputBlocker::UnsupportedFeature {
                feature: "viewer_gpu_submission_identity".to_owned(),
                reason: "Viewer GPU submission identity space is exhausted".to_owned(),
            });
            finish_prepare!();
        }
    };
    let submission_id = reservation.submission_id();
    let Some(texture_key) = ExternalTextureKey::new(format!(
        "{}:submission:{}",
        texture_key_base.as_str(),
        submission_id.get()
    )) else {
        fail_viewer_gpu_frame(host, &mut frame);
        host.clear_external_viewer_frame();
        finish_prepare!();
    };
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("app_ui_viewer_gpu_preview_output_encoder"),
    });
    let heterogeneous_inputs = frame.take_heterogeneous_gpu_inputs();
    let layers = match &frame.working_input {
        PreviewGpuWorkingInput::GpuComposite { layers } => layers,
    };
    let display_calibration = match session.display_calibration.clone() {
        Some(calibration) => {
            if let Err(error) =
                validate_display_calibration_proof(session.display_snapshot.as_ref(), &calibration)
            {
                host.record_preview_gpu_output_blocker(
                    &PreviewGpuOutputBlocker::UnsupportedFeature {
                        feature: "viewer_display_calibration_proof".to_owned(),
                        reason: error.clone(),
                    },
                );
                tracing::warn!(
                    sequence_id = %frame.sequence_id,
                    frame = frame.frame,
                    "viewer GPU preview display calibration proof failed: {error}"
                );
                fail_viewer_gpu_frame(host, &mut frame);
                host.clear_external_viewer_frame();
                finish_prepare!();
            }
            Some(calibration)
        }
        None => None,
    };
    let output_precision = ViewerGpuOutputPrecision::minimum_for_display(
        frame.monitor_adaptation.monitor_color_space(),
        display_calibration.is_some(),
    );
    let source_rect = presentation_geometry.presentation.normalized_source_rect();
    let renderer_record_started = Instant::now();
    let (record_result, timestamp_token) = record_window_viewer_gpu_profile(
        &mut session.viewer_gpu_execution,
        session.viewer_gpu_profile.as_mut(),
        device,
        queue,
        &mut encoder,
        ViewerGpuExecutionRequest {
            sequence_id: frame.sequence_id,
            timeline_frame: frame.frame,
            width: frame.width,
            height: frame.height,
            working_color_space: frame.working_color_space,
            layers,
            heterogeneous_inputs,
            program_output_boundary: &frame.program_output_boundary,
            monitor_adaptation: &frame.monitor_adaptation,
            source_rect: ViewerSourceRect {
                x: source_rect.x,
                y: source_rect.y,
                width: source_rect.width,
                height: source_rect.height,
            },
            output_width: presentation_geometry.presentation.output_width,
            output_height: presentation_geometry.presentation.output_height,
            output_precision,
            display_calibration,
            presentation_backdrop: Some(backdrop),
            program_scopes: viewer_program_scopes_request(
                program_scopes_requested,
                frame.program_output_boundary.output_color_space(),
                frame.monitor_adaptation.monitor_color_space(),
                scopes_settings,
            )
            .unwrap_or_else(|error| {
                tracing::warn!(
                    sequence_id = %frame.sequence_id,
                    frame = frame.frame,
                    %error,
                    "active scopes panel rejected the Program Output signal"
                );
                None
            }),
            signal_monitoring: viewer_signal_monitor_request(
                frame.program_output_boundary.output_color_space(),
                frame.monitor_adaptation.monitor_color_space(),
                scopes_settings,
            )
            .unwrap_or_else(|error| {
                tracing::warn!(
                    sequence_id = %frame.sequence_id,
                    frame = frame.frame,
                    %error,
                    "Viewer signal-monitoring controls rejected the selected signal"
                );
                None
            }),
        },
        session.viewer_gpu_device_progress.generation_id(),
    );
    let mut record = match record_result {
        Ok(record) => record,
        Err(error) => {
            if let ViewerGpuExecutionError::Backpressure(reason) = &error {
                progress_permit.drive_renderer_cleanup(submission_id);
                tracing::debug!(
                    sequence_id = %frame.sequence_id,
                    frame = frame.frame,
                    width = frame.width,
                    height = frame.height,
                    reason,
                    "viewer GPU preview retained the current output under bounded backpressure"
                );
                finish_prepare!();
            }
            fail_viewer_gpu_frame(host, &mut frame);
            match &error {
                error if error.working_composite_blocker().is_some() => {
                    host.record_preview_gpu_compositing(
                        mondrian_renderer::GpuCompositingDiagnostics {
                            cpu_fallback_composites: 1,
                            cpu_composited_pixels: u64::from(frame.width)
                                .saturating_mul(u64::from(frame.height)),
                            first_blocker: error.working_composite_blocker(),
                            ..mondrian_renderer::GpuCompositingDiagnostics::default()
                        },
                    );
                }
                error if error.is_program_output_failure() => {
                    session.viewer_gpu_output_telemetry.record_record_failure();
                    host.record_preview_cpu_output_fallback(frame.width, frame.height);
                    if let Some(breakdown) = error.program_output_blocker_breakdown() {
                        host.record_preview_gpu_output_blocker_breakdown(
                            PreviewGpuOutputBlockerBreakdown::from_renderer_breakdown(breakdown),
                        );
                    } else {
                        host.record_preview_gpu_output_blocker(
                            &PreviewGpuOutputBlocker::CpuFallbackRequested {
                                reason: error.to_string(),
                            },
                        );
                    }
                }
                _ => {
                    host.record_preview_gpu_output_blocker(
                        &PreviewGpuOutputBlocker::CpuFallbackRequested {
                            reason: error.to_string(),
                        },
                    );
                }
            }
            tracing::warn!(
                sequence_id = %frame.sequence_id,
                frame = frame.frame,
                width = frame.width,
                height = frame.height,
                "viewer GPU preview recording failed: {error}"
            );
            host.request_viewer_cpu_fallback(error.to_string());
            finish_prepare!();
        }
    };
    renderer_record_us =
        Some(renderer_record_started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64);
    renderer_cpu_stage_timings = Some(record.cpu_stage_timings);
    host.record_preview_gpu_compositing(record.compositing_diagnostics);
    let uniform_arena = session.viewer_gpu_execution.compositor_uniform_arena_diagnostics();
    session
        .viewer_gpu_output_telemetry
        .record_compositor_uniform_arena(uniform_arena);
    let texture_bindings = session.viewer_gpu_execution.compositor_texture_binding_diagnostics();
    session
        .viewer_gpu_output_telemetry
        .record_compositor_texture_bindings(texture_bindings);
    let creative_luts = session.viewer_gpu_execution.compositor_creative_lut_diagnostics();
    session
        .viewer_gpu_output_telemetry
        .record_compositor_creative_luts(creative_luts);
    session
        .viewer_gpu_output_telemetry
        .record_spatial_runtime(record.spatial_diagnostics);
    let actual_frame_residency = preview_gpu_composite_frame_residency(
        record.residency,
        session.viewer_gpu_execution.native_import_support(),
    );
    #[cfg(feature = "validation")]
    let frame_context = AppUiViewerGpuOutputFrameContext::from_frame(
        &frame,
        texture_key.as_str().to_owned(),
        actual_frame_residency.clone(),
    );
    session
        .viewer_gpu_output_telemetry
        .record_actual_frame_residency(actual_frame_residency);
    report_successful_viewer_gpu_fallbacks(&record.fallback_reasons, |reason| {
        host.record_preview_gpu_output_blocker(&PreviewGpuOutputBlocker::CpuFallbackRequested {
            reason: reason.to_owned(),
        });
    });
    let heterogeneous_recorded = record.heterogeneous_continuation_count() != 0;
    let stage_diagnostics = record.stage_diagnostics;
    let submission =
        if let Some(terminal) = session.viewer_gpu_device_progress.generation_terminal() {
            drop(encoder);
            Err(format!(
                "Window Viewer GPU device generation became terminal before queue submission: {}",
                terminal.reason
            ))
        } else {
            progress_permit.arm_native_completion_wake(queue);
            record
                .submit_commands(queue, encoder.finish())
                .map_err(|error| error.to_string())
        };
    let submission_index = match submission {
        Ok(submission) => submission,
        Err(reason) => {
            drop(record);
            if let (Some(profile), Some(token)) = (&mut session.viewer_gpu_profile, timestamp_token)
                && let Err(error) = profile.abandon_frame(token)
            {
                tracing::error!(%error, "Window GPU profiling pre-submit abandonment failed");
            }
            session.viewer_gpu_execution.clear_frame_resources();
            drop(progress_permit);
            fail_viewer_gpu_frame(host, &mut frame);
            unregister_program_scopes_textures(session);
            if !retire_window_published_gpu_output(session, host) {
                host.clear_external_viewer_frame();
            }
            host.record_preview_gpu_output_blocker(
                &PreviewGpuOutputBlocker::CpuFallbackRequested { reason: reason.clone() },
            );
            tracing::error!(%reason, "Window Viewer rejected frame submission");
            finish_prepare!();
        }
    };
    if let (Some(profile), Some(token)) = (&mut session.viewer_gpu_profile, timestamp_token) {
        if let Err(error) = profile.after_submit(token) {
            tracing::error!(%error, "Window GPU profiling submission tracking failed");
        }
        tracing::info!(
            target: "mondrian_app::gpu_profile",
            device_generation = ?session
                .viewer_gpu_device_progress
                .generation_id()
                .map(ViewerGpuDeviceGenerationId::get),
            sample_id = token.id(),
            submission_id = submission_id.get(),
            frame = frame.frame,
            "Window GPU profiling submission"
        );
    }
    tracing::debug!(
        target: "mondrian_app::viewer_submission",
        submission_id = submission_id.get(),
        frame = frame.frame,
        candidate_id = frame.candidate_id(),
        generation = frame.generation(),
        playback_intent = ?frame.playback_intent(),
        ticket = ?frame.presentation_ticket(),
        successor = frame.is_successor_preparation(),
        prepare_duration_us = prepare_started.elapsed().as_micros(),
        "Window Viewer submitted exact GPU candidate"
    );
    let heterogeneous_submission = record.assert_adapter_submission(submission_index.clone());
    let output_lease = match session.viewer_gpu_execution.take_presentation_output(&mut record) {
        Ok(lease) => lease,
        Err(error) => {
            let fallback_reason = format!("submitted Viewer output lease transfer failed: {error}");
            session.viewer_gpu_output_telemetry.record_missing_output_texture();
            tracing::error!(
                sequence_id = %frame.sequence_id,
                frame = frame.frame,
                "submitted Viewer GPU output could not transfer its physical lease: {error}"
            );
            let terminal = frame.take_heterogeneous_gpu_execution();
            let submitted_at = Instant::now();
            let completion_deadline = submitted_at
                .checked_add(VIEWER_HETEROGENEOUS_COMPLETION_TIMEOUT)
                .unwrap_or(submitted_at);
            let owner = WindowViewerGpuSubmissionOwner {
                frame,
                #[cfg(feature = "validation")]
                frame_context,
                terminal,
                texture_key,
                texture_registered: false,
                output_lease: None,
                presentation: presentation_geometry.presentation,
                stage_diagnostics: record.stage_diagnostics,
                program_scopes: record.program_scopes.take(),
                program_scopes_requested,
                program_scopes_analysis_identity,
            };
            reservation.commit(
                owner,
                completion_deadline,
                move |callback| {
                    heterogeneous_submission.register_completion_callback(queue, callback);
                },
                move || {
                    completion_signal.mark_observed();
                },
            );
            progress_permit.commit(submission_id, submission_index);
            if let Some(quarantine) =
                session.viewer_gpu_submissions.quarantine_submission_after_authority_revocation(
                    submission_id,
                    format!("submitted Viewer output lease transfer failed: {error}"),
                )
            {
                begin_window_viewer_gpu_quarantine(
                    session,
                    host,
                    quarantine,
                    WindowViewerGpuDeferredCleanup::ClearFrameResources,
                );
            }
            host.request_viewer_cpu_fallback(fallback_reason);
            finish_prepare!();
        }
    };
    let authority_error = if heterogeneous_recorded && !frame.has_heterogeneous_gpu_execution() {
        Some("renderer recorded a heterogeneous continuation without a visual Broker lease")
    } else if !heterogeneous_recorded && frame.has_heterogeneous_gpu_execution() {
        Some("visual Broker lease produced no renderer GPU continuation")
    } else {
        None
    };
    let terminal = if heterogeneous_recorded {
        frame.take_heterogeneous_gpu_execution()
    } else {
        None
    };
    let submitted_at = Instant::now();
    let completion_deadline = submitted_at
        .checked_add(VIEWER_HETEROGENEOUS_COMPLETION_TIMEOUT)
        .unwrap_or(submitted_at);
    let owner = WindowViewerGpuSubmissionOwner {
        frame,
        #[cfg(feature = "validation")]
        frame_context,
        terminal,
        texture_key,
        texture_registered: false,
        output_lease: Some(output_lease),
        presentation: presentation_geometry.presentation,
        stage_diagnostics,
        program_scopes: record.program_scopes.take(),
        program_scopes_requested,
        program_scopes_analysis_identity,
    };
    reservation.commit(
        owner,
        completion_deadline,
        move |callback| {
            heterogeneous_submission.register_completion_callback(queue, callback);
        },
        move || {
            completion_signal.mark_observed();
        },
    );
    progress_permit.commit(submission_id, submission_index);

    let registration = {
        let owner = session.viewer_gpu_submissions.owner(submission_id);
        owner
            .and_then(|owner| owner.output_lease.as_ref())
            .ok_or_else(|| "submitted Window output lease is missing".to_owned())
            .and_then(|lease| {
                session
                    .frame_renderer
                    .register_external_texture_view(
                        device,
                        owner
                            .map(|owner| owner.texture_key.clone())
                            .ok_or_else(|| "submitted Window owner is missing".to_owned())?,
                        lease.texture_view(),
                        if session.display_calibration.is_some() {
                            ExternalTextureTransfer::DeviceCodeValuesOpaque
                        } else {
                            ExternalTextureTransfer::SurfaceCodeValues
                        },
                    )
                    .map_err(|error| error.to_string())
            })
    };
    if let Err(error) = registration {
        host.record_preview_gpu_output_blocker(&PreviewGpuOutputBlocker::UnsupportedFeature {
            feature: "viewer_encoded_code_value_presentation".to_owned(),
            reason: error.clone(),
        });
        if let Some(quarantine) =
            session.viewer_gpu_submissions.quarantine_submission_after_authority_revocation(
                submission_id,
                format!("Window texture registration failed: {error}"),
            )
        {
            begin_window_viewer_gpu_quarantine(
                session,
                host,
                quarantine,
                WindowViewerGpuDeferredCleanup::ClearFrameResources,
            );
        }
        finish_prepare!();
    }
    if let Some(owner) = session.viewer_gpu_submissions.owner_mut(submission_id) {
        owner.texture_registered = true;
    }
    if let Some(reason) = authority_error {
        host.record_preview_gpu_output_blocker(&PreviewGpuOutputBlocker::UnsupportedFeature {
            feature: "heterogeneous_viewer_gpu_lease".to_owned(),
            reason: reason.to_owned(),
        });
        if let Some(quarantine) = session
            .viewer_gpu_submissions
            .quarantine_submission_after_authority_revocation(submission_id, reason.to_owned())
        {
            begin_window_viewer_gpu_quarantine(
                session,
                host,
                quarantine,
                WindowViewerGpuDeferredCleanup::ClearFrameResources,
            );
        }
        finish_prepare!();
    }
    if heterogeneous_recorded {
        finish_prepare!();
    }
    publish_ordinary_window_viewer_gpu_submission(session, host, device, submission_id);
    finish_prepare!();
}

/// Warm a bounded CPU-side horizon beyond the immediate successor.
///
/// The staged frame is deliberately not registered with Preview semantics and
/// owns no physical Viewer output. Transport rotation drops it through RAII.
pub(super) fn stage_window_viewer_gpu_lookahead(
    session: &mut AppUiWindowSession,
    host: &AppUiHost,
    preferred: Option<usize>,
) {
    use crate::app::preview_runtime::WINDOW_CPU_LOOKAHEAD as LAST_LOOKAHEAD_OFFSET;
    const FIRST_LOOKAHEAD_OFFSET: usize = 2;
    let far = preferred.unwrap_or_default().max(LAST_LOOKAHEAD_OFFSET);
    let offsets = [FIRST_LOOKAHEAD_OFFSET, FIRST_LOOKAHEAD_OFFSET + 1, far];
    let expected = std::iter::once(host.viewer_gpu_successor_intent())
        .chain(offsets.into_iter().map(|offset| host.viewer_gpu_lookahead_intent(offset)))
        .flatten()
        .collect::<Vec<_>>();
    session.staged_viewer_gpu_successors.retain_only(&expected);

    for offset in offsets {
        if preferred.is_some_and(|target| target != offset) {
            continue;
        }
        let Some(intent) = host.viewer_gpu_lookahead_intent(offset) else {
            continue;
        };
        if session.staged_viewer_gpu_successors.contains(intent) {
            continue;
        }
        if let PreviewGpuFrameState::Ready(frame) =
            host.gpu_preview_lookahead_for_current_state(offset)
            && frame.is_successor_preparation()
            && frame.playback_intent() == intent
        {
            session.staged_viewer_gpu_successors.stage(frame);
        }
        // Start at most one speculative coordinate. Without a CPU
        // preference we still pick the nearest missing frame.
        break;
    }
    if let Err(error) = session.viewer_gpu_execution.prewarm_cpu_yuv_upload_horizon(
        session.staged_viewer_gpu_successors.ordered_frames(&expected).map(|frame| {
            let PreviewGpuWorkingInput::GpuComposite { layers } = &frame.working_input;
            layers.as_slice()
        }),
    ) {
        tracing::warn!(%error, "failed to refresh compact CPU YUV Viewer upload horizon");
    }
}

pub(super) fn register_current_window_program_scopes(
    session: &mut AppUiWindowSession,
    device: &wgpu::Device,
) {
    let Some(current) = session.viewer_gpu_presentation.published_output() else {
        unregister_program_scopes_textures(session);
        return;
    };
    let submission_id = current.source_submission_id();
    if session.program_scopes_submission_id == Some(submission_id) {
        return;
    }
    let artifact = current.artifact();
    let scopes = artifact.program_scopes.clone();
    let identity = artifact.program_scopes_analysis_identity;
    let requested = artifact.program_scopes_requested;
    if let Some(scopes) = scopes {
        if let Err(error) = register_program_scopes_textures(session, device, &scopes, identity) {
            unregister_program_scopes_textures(session);
            session.program_scopes_refresh_requested = true;
            tracing::warn!(%error, "current GPU Program Output scope registration failed");
        } else {
            session.program_scopes_submission_id = Some(submission_id);
        }
    } else {
        unregister_program_scopes_textures(session);
        session.program_scopes_refresh_requested = requested;
    }
}

fn publish_ordinary_window_viewer_gpu_submission(
    session: &mut AppUiWindowSession,
    host: &AppUiHost,
    device: &wgpu::Device,
    submission_id: ViewerGpuSubmissionId,
) {
    if let Some(terminal) = session.viewer_gpu_device_progress.generation_terminal() {
        tracing::warn!(
            submission_id = submission_id.get(),
            reason = terminal.reason,
            "ordinary Window Viewer output was not published from a terminal device generation"
        );
        return;
    }
    let Some((output_key, texture_key, artifact, presentation, output_lease)) =
        session.viewer_gpu_submissions.owner_mut(submission_id).and_then(|owner| {
            if !owner.texture_registered {
                return None;
            }
            Some((
                owner.frame.output_key.clone(),
                owner.texture_key.clone(),
                owner.publication_artifact(),
                owner.presentation,
                owner.output_lease.take()?,
            ))
        })
    else {
        tracing::error!(
            submission_id = submission_id.get(),
            "ordinary Window publication requires a registered texture and physical output lease"
        );
        return;
    };
    let successor_preparation = session
        .viewer_gpu_submissions
        .owner(submission_id)
        .is_some_and(|owner| owner.frame.is_successor_preparation());
    if successor_preparation {
        let Some(owner) = session.viewer_gpu_submissions.owner(submission_id) else {
            session.frame_renderer.unregister_external_texture(&texture_key);
            drop(output_lease);
            return;
        };
        let Some(visible_output) = mondrian_ui_widgets::ViewerExternalTextureFrame::new_spatial(
            texture_key.as_str().to_owned(),
            owner.frame.width,
            owner.frame.height,
            presentation,
        ) else {
            session.frame_renderer.unregister_external_texture(&texture_key);
            drop(output_lease);
            return;
        };
        host.register_prepared_viewer_gpu_successor(&owner.frame, visible_output);
        if session.viewer_gpu_device_progress.generation_terminal().is_some() {
            let _ =
                host.clear_external_viewer_frame_for_artifact(&output_key, texture_key.as_str());
            session.frame_renderer.unregister_external_texture(&texture_key);
            drop(output_lease);
            return;
        }
        if let Some(owner) = session.viewer_gpu_submissions.owner_mut(submission_id) {
            owner.texture_registered = false;
        }
        if let Some(previous) = session.viewer_gpu_presentation.publications.publish_prepared(
            submission_id,
            output_key,
            artifact,
            output_lease,
        ) {
            session
                .frame_renderer
                .unregister_external_texture(previous.artifact().texture_key());
            let _ = host.clear_external_viewer_frame_for_artifact(
                previous.output_key(),
                previous.artifact().texture_key().as_str(),
            );
            drop(previous);
        }
        if let Some(owner) = session.viewer_gpu_submissions.owner(submission_id) {
            session
                .viewer_gpu_output_telemetry
                .record_registered_frame(owner.stage_diagnostics);
        }
        observe_window_viewer_gpu_preroll(session, host);
        tracing::debug!(
            target: "mondrian_app::viewer_submission",
            submission_id = submission_id.get(),
            capacity_full = session.viewer_gpu_submissions.is_at_capacity(),
            "Window Viewer published queue-ordered prepared physical output"
        );
        return;
    }
    let disposition = {
        let Some(owner) = session.viewer_gpu_submissions.owner(submission_id) else {
            tracing::error!(
                submission_id = submission_id.get(),
                "ordinary Window publication lost its submission owner"
            );
            session.frame_renderer.unregister_external_texture(&texture_key);
            drop(output_lease);
            return;
        };
        host.set_external_viewer_frame(&owner.frame, texture_key.as_str().to_owned(), presentation)
    };
    tracing::debug!(
        target: "mondrian_app::viewer_submission",
        submission_id = submission_id.get(),
        capacity_full = session.viewer_gpu_submissions.is_at_capacity(),
        ?disposition,
        "Window Viewer arbitrated queue-ordered current physical output"
    );
    if let Some(terminal) = session.viewer_gpu_device_progress.generation_terminal() {
        let _ = host.clear_external_viewer_frame_for_artifact(&output_key, texture_key.as_str());
        if let Some(owner) = session.viewer_gpu_submissions.owner_mut(submission_id)
            && owner.texture_registered
        {
            owner.texture_registered = false;
            session.frame_renderer.unregister_external_texture(&owner.texture_key);
        }
        drop(output_lease);
        tracing::warn!(
            submission_id = submission_id.get(),
            reason = terminal.reason,
            "ordinary Window Viewer publication raced a terminal device generation and was revoked"
        );
        return;
    }
    match disposition {
        FramePresentationDisposition::Presented(_) | FramePresentationDisposition::NoDemand => {
            if let Some(owner) = session.viewer_gpu_submissions.owner_mut(submission_id) {
                owner.texture_registered = false;
            } else {
                // The lifecycle cannot concurrently remove an owner on the
                // Window event thread. Fail closed if that invariant is ever
                // violated after the semantic commit.
                let _ = host
                    .clear_external_viewer_frame_for_artifact(&output_key, texture_key.as_str());
                session.frame_renderer.unregister_external_texture(&texture_key);
                drop(output_lease);
                tracing::error!(
                    submission_id = submission_id.get(),
                    "ordinary Window owner disappeared after presentation commit"
                );
                return;
            }
            let previous = session.viewer_gpu_presentation.publications.publish_current(
                submission_id,
                output_key,
                artifact,
                output_lease,
            );
            register_current_window_program_scopes(session, device);
            if let Some(previous) = previous {
                session
                    .frame_renderer
                    .unregister_external_texture(previous.artifact().texture_key());
                drop(previous);
            }
            if let Some(owner) = session.viewer_gpu_submissions.owner(submission_id) {
                session
                    .viewer_gpu_output_telemetry
                    .record_registered_frame(owner.stage_diagnostics);
            }
        }
        FramePresentationDisposition::DroppedLate(_) => {
            if let Some(owner) = session.viewer_gpu_submissions.owner_mut(submission_id)
                && owner.texture_registered
            {
                owner.texture_registered = false;
                session.frame_renderer.unregister_external_texture(&owner.texture_key);
            }
            drop(output_lease);
        }
        FramePresentationDisposition::OutputRejected
        | FramePresentationDisposition::LostAuthority => {
            if let Some(owner) = session.viewer_gpu_submissions.owner_mut(submission_id) {
                session
                    .viewer_gpu_output_telemetry
                    .record_rejected_external_frame(owner.stage_diagnostics);
                if owner.texture_registered {
                    owner.texture_registered = false;
                    session.frame_renderer.unregister_external_texture(&owner.texture_key);
                }
            }
            drop(output_lease);
        }
    }
}

pub(super) fn viewer_program_scopes_request(
    active: bool,
    program_output_color_space: ColorSpace,
    monitor_output_color_space: ColorSpace,
    settings: VideoScopesSettings,
) -> Result<Option<GpuProgramScopesRequest>, mondrian_core::ProgramColorScopeError> {
    active
        .then(|| {
            let signal_color_space = match settings.tap {
                ProgramScopesTap::ProgramOutput => program_output_color_space,
                ProgramScopesTap::MonitorOutput => monitor_output_color_space,
            };
            GpuProgramScopesRequest::with_controls(
                signal_color_space,
                settings.waveform_mode,
                settings.scale,
                settings.tap,
                256,
                512,
            )
        })
        .transpose()
}

pub(super) fn viewer_signal_monitor_request(
    program_output_color_space: ColorSpace,
    monitor_output_color_space: ColorSpace,
    settings: VideoScopesSettings,
) -> Result<Option<GpuSignalMonitorRequest>, mondrian_renderer::GpuSignalMonitorError> {
    if !settings.monitoring.is_active() {
        return Ok(None);
    }
    let signal_color_space = match settings.tap {
        ProgramScopesTap::ProgramOutput => program_output_color_space,
        ProgramScopesTap::MonitorOutput => monitor_output_color_space,
    };
    GpuSignalMonitorRequest::new(
        SignalComplianceContract::normalized_rgb(signal_color_space)?,
        settings.monitoring,
        settings.tap,
    )
    .map(Some)
}

fn synchronize_viewer_spatial_presentation(
    session: &mut AppUiWindowSession,
    host: &AppUiHost,
    presentation: ViewerExternalTexturePresentation,
    backdrop: Option<mondrian_renderer::GpuDisplayCalibrationBackdrop>,
) -> Result<(), mondrian_playback::PlaybackError> {
    if session.viewer_gpu_presentation.presentation() == Some(presentation)
        && session.viewer_gpu_presentation.backdrop == backdrop
    {
        return Ok(());
    }
    let replaced_carrier = session.viewer_gpu_presentation.presentation().is_some();
    clear_viewer_spatial_presentation(session, host);
    if replaced_carrier {
        // Geometry is part of the physical output identity. Retire it before
        // renewing the Engine's still demand, including an already consumed
        // ticket; timed playback demands keep their original deadlines.
        host.renew_still_frame_demand_after_output_retirement()?;
    }
    session.viewer_gpu_presentation.set_presentation(presentation, backdrop);
    Ok(())
}

pub(super) fn clear_viewer_spatial_presentation(
    session: &mut AppUiWindowSession,
    host: &AppUiHost,
) {
    // These candidates have not crossed Window GPU submission. Retire their
    // source leases with the old presentation even when backend preparation is
    // pending or the next root has no Viewer geometry. Submitted owners remain
    // in the existing completion/quarantine lifecycle below.
    session.pending_viewer_backend_frame = None;
    session.staged_viewer_gpu_successors.retain_only(&[]);
    let cleanup_deferred = cancel_viewer_gpu_submission(
        session,
        host,
        WindowViewerGpuDeferredCleanup::ClearFrameResources,
    );
    let had_presentation = session.viewer_gpu_presentation.take_presentation();
    let _ = retire_window_published_gpu_output(session, host);
    if !cleanup_deferred {
        session.viewer_gpu_execution.clear_frame_resources();
    }
    unregister_program_scopes_textures(session);
    if had_presentation {
        host.clear_external_viewer_frame();
    }
}

pub(super) fn cancel_viewer_gpu_submission(
    session: &mut AppUiWindowSession,
    host: &AppUiHost,
    deferred_cleanup: WindowViewerGpuDeferredCleanup,
) -> bool {
    let quarantines =
        session
            .viewer_gpu_submissions
            .quarantine_all_after_authority_revocation(format!(
                "Window Viewer cleanup requested: {deferred_cleanup:?}"
            ));
    if quarantines.is_empty() {
        return false;
    }
    for quarantine in quarantines {
        begin_window_viewer_gpu_quarantine(session, host, quarantine, deferred_cleanup);
    }
    true
}

fn register_program_scopes_textures(
    session: &mut AppUiWindowSession,
    device: &wgpu::Device,
    scopes: &mondrian_renderer::GpuProgramScopesRecord,
    analysis_identity: Option<(WaveformMode, ProgramScopeScale, ProgramScopesTap)>,
) -> Result<(), String> {
    // Claim all stable keys before the first fallible insertion so callers can
    // roll back a partially registered texture set transactionally.
    session.program_scopes_registered = true;
    for (key, view) in [
        (
            crate::app_ui::scopes::HISTOGRAM_TEXTURE_KEY,
            &scopes.histogram_view,
        ),
        (
            crate::app_ui::scopes::WAVEFORM_TEXTURE_KEY,
            &scopes.waveform_view,
        ),
        (
            crate::app_ui::scopes::VECTORSCOPE_TEXTURE_KEY,
            &scopes.vectorscope_view,
        ),
    ] {
        let key = ExternalTextureKey::new(key)
            .ok_or_else(|| "Program Output scope texture key is empty".to_owned())?;
        session
            .frame_renderer
            .register_external_texture_view(device, key, view, ExternalTextureTransfer::Linear)
            .map_err(|error| error.to_string())?;
    }
    session.program_scopes_refresh_requested = false;
    session.program_scopes_analysis_identity = analysis_identity;
    tracing::debug!(
        ?analysis_identity,
        "Window Program Output scopes registered"
    );
    Ok(())
}

pub(super) fn unregister_program_scopes_textures(session: &mut AppUiWindowSession) {
    session.program_scopes_submission_id = None;
    session.program_scopes_analysis_identity = None;
    if !session.program_scopes_registered {
        return;
    }
    tracing::debug!("Window Program Output scopes unregistered");
    for raw_key in [
        crate::app_ui::scopes::HISTOGRAM_TEXTURE_KEY,
        crate::app_ui::scopes::WAVEFORM_TEXTURE_KEY,
        crate::app_ui::scopes::VECTORSCOPE_TEXTURE_KEY,
    ] {
        if let Some(key) = ExternalTextureKey::new(raw_key) {
            session.frame_renderer.unregister_external_texture(&key);
        }
    }
    session.program_scopes_registered = false;
}
