use super::*;

impl AppUiInitialWindowCandidate {
    /// A deferred drawable or a generation change ends this dispatch. Only a
    /// completed draw can fall through to the event loop's accessibility update.
    pub(super) fn redraw(
        &mut self,
        host: &mut AppUiHost,
        elwt: &winit::event_loop::ActiveEventLoop,
        #[cfg(feature = "validation")] surface_reopen_validation: Option<
            &mut AppUiSurfaceDeviceReopenValidation,
        >,
        #[cfg(feature = "validation")] question_validation: Option<
            &RefCell<crate::app_ui::native_question_validation::NativeQuestionWindowPump>,
        >,
    ) -> std::ops::ControlFlow<()> {
        use std::ops::ControlFlow::{Break, Continue};
        let Self {
            preview_work_event_proxy,
            instance,
            adapter,
            device,
            queue,
            session,
            ..
        } = self;
        let redraw_started = Instant::now();
        sync_window_session_role(host, elwt, instance, adapter, device, session);
        let refresh_started = Instant::now();
        host.refresh_if_dirty(session.current_bounds.get());
        session.event_loop_telemetry.record_stage_duration(
            AppUiEventLoopStage::RefreshIfDirty,
            refresh_started.elapsed(),
        );
        // Native drawable acquisition must not suspend Clock/producer
        // observation on the event-loop thread. The worker has no
        // picture authority; paint uses the current production slots.
        if session.surface_acquisition.is_none() {
            let proxy = preview_work_event_proxy.clone();
            let surface_generation = session.surface_generation_id.get();
            match SurfaceAcquisition::start(
                surface_generation,
                Arc::clone(&session.surface),
                device.clone(),
                session.config.clone(),
                move || proxy.send_event(AppUiUserEvent::Surface { surface_generation }).is_ok(),
            ) {
                Ok(owner) => session.surface_acquisition = Some(owner),
                Err(error) => {
                    session.event_loop_failure =
                        Some(format!("native surface worker could not start: {error}"));
                    elwt.exit();
                    return Break(());
                }
            }
        }
        let frame =
            match session.surface_acquisition.as_ref().expect("started surface owner").poll() {
                Ok(Some(frame)) => frame,
                Ok(None) => return Break(()),
                Err(error) => {
                    session.event_loop_failure = Some(error.into());
                    elwt.exit();
                    return Break(());
                }
            };
        let paint_started = Instant::now();
        let mut encoder = DrawEncoder::new();
        let theme = mondrian_ui_theme::current_theme();
        let b = session.current_bounds.get();
        let pixels_per_point = UiWindowCoordinates::from_window(&session.window).pixels_per_point();
        if session.role == AppUiWindowRole::Workspace {
            encoder.draw_rect(b, theme.colors.background, 0.0);
        }
        session.frame_renderer.sync_web_panels(device, queue, &session.web_panels);
        host.update_selected_openfx_overlay(&theme, pixels_per_point);
        if !session.frame_renderer.sync_openfx_overlay_texture(
            device,
            queue,
            host.selected_openfx_overlay_raster(),
        ) {
            tracing::warn!("OpenFX legacy overlay exceeds the Viewer texture limit");
            host.discard_openfx_overlay_raster();
        }
        host.update_parametric_backgrounds(b, pixels_per_point);
        TreeWalker::paint_clipped(
            host.active_root(),
            &mut encoder,
            &theme,
            b,
            pixels_per_point,
        );
        session.ui_runtime.paint_shell_overlays(
            &mut encoder,
            &theme,
            b,
            session.last_cursor,
            &session.router,
            pixels_per_point,
        );
        let painted_native_question = host.painted_native_visual_question();
        #[cfg(feature = "validation")]
        let question_validation_painted = painted_native_question.clone();
        #[cfg(feature = "validation")]
        let question_validation_before =
            question_validation_painted.as_ref().map(|question| question.validation_state());
        let frame_result = frame.paint(|acquired| {
            session.frame_renderer.render_acquired_draw_commands(
                device,
                queue,
                acquired,
                &session.config,
                encoder.finish_scaled(pixels_per_point),
            )
        });
        host.finish_native_visual_question_surface(painted_native_question, frame_result);
        #[cfg(feature = "validation")]
        if let Some(validation) = question_validation {
            validation.borrow_mut().observe_surface(
                host,
                question_validation_painted,
                crate::app_ui::native_question_validation::NativeQuestionSurfaceFrame {
                    state_before: question_validation_before,
                    result: frame_result,
                    pixels_per_point,
                },
                format!("{:?}", session.window.id()),
                session.surface_generation_id.get(),
                format!("{:?}", session.renderer_adapter),
            );
        }
        if matches!(
            frame_result,
            crate::app_ui::rendering::AppUiFrameResult::Reconfigured { .. }
        ) {
            session.configure_surface(device);
        } else if matches!(
            frame_result,
            crate::app_ui::rendering::AppUiFrameResult::Skipped {
                backend_event: AppUiBackendEvent::SurfaceTimeout,
            }
        ) {
            // Retry native admission through the same capacity-one
            // owner; no busy UI wait or renewed Playback deadline.
            session.window.request_redraw();
        }
        if let Some(diagnostics) = session.render_diagnostic_reporter.changed_failure(frame_result)
        {
            tracing::warn!(
        "app UI render resource failures: missing_glyphs={}, raster_image_failures={}, unsupported_raster_color_spaces={}, external_texture_failures={}",
        diagnostics.text_missing_glyphs,
        diagnostics.raster_image_failures,
        diagnostics.unsupported_raster_color_spaces,
        diagnostics.external_texture_failures
    );
            host.mark_dirty();
            session.window.request_redraw();
        }
        if let Some(event) = session.render_diagnostic_reporter.changed_backend_event(frame_result)
        {
            log_backend_event(event);
        }
        if let Some(pressure) = session.render_diagnostic_reporter.changed_pressure(frame_result) {
            log_frame_pressure(pressure);
        }
        if mondrian_renderer::profile::profiling_enabled()
            && matches!(
                frame_result,
                crate::app_ui::rendering::AppUiFrameResult::Presented { .. }
            )
        {
            tracing::info!(
                target: "mondrian_app::gpu_profile",
                width = session.config.width,
                height = session.config.height,
                metrics = ?frame_result.metrics(),
                "Window UI production submission metrics"
            );
        }
        trace_color_output_runtime(
            session.viewer_gpu_execution.color_output_diagnostics(),
            &session.display_output_contract,
        );
        trace_viewer_gpu_output_telemetry(
            host,
            &session.viewer_gpu_output_telemetry,
            &session.display_output_contract.display_target,
            session.viewer_gpu_execution.color_output_diagnostics().into(),
            session.display_snapshot.as_ref(),
            session.display_calibration.as_deref(),
            Some(session.display_management_policy.icc_rendering_intent()),
            Some(&session.renderer_adapter),
            frame_result.metrics(),
        );
        #[cfg(feature = "validation")]
        if let Some(validation) = surface_reopen_validation {
            let surface_generation_before = session.surface_generation_id;
            match advance_surface_device_reopen_validation(
                validation,
                frame_result,
                elwt,
                instance,
                adapter,
                device,
                queue,
                host,
                session,
                preview_work_event_proxy,
            ) {
                Ok(true) => {
                    elwt.exit();
                    return Break(());
                }
                Ok(false) if session.surface_generation_id != surface_generation_before => {
                    // The fresh generation already requested
                    // its own redraw. Do not mutate it using
                    // the retiring frame's result.
                    return Break(());
                }
                Ok(false) => {}
                Err(error) => {
                    publish_surface_reopen_validation_failure(validation, error.to_string());
                    elwt.exit();
                    return Break(());
                }
            }
        }
        if frame_result.needs_follow_up_redraw() {
            session.window.request_redraw();
        }
        session.pending_initial_redraw = false;
        session
            .event_loop_telemetry
            .record_stage_duration(AppUiEventLoopStage::PaintAndRender, paint_started.elapsed());
        session.event_loop_telemetry.record_stage_duration(
            AppUiEventLoopStage::RedrawRequested,
            redraw_started.elapsed(),
        );
        Continue(())
    }
}
