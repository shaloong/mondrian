#[test]
fn workspace_resize_edges_and_corners_respect_window_state() {
    use winit::window::ResizeDirection::*;
    let samples = [
        (Point::new(1.0, 1.0), NorthWest),
        (Point::new(799.0, 1.0), NorthEast),
        (Point::new(1.0, 599.0), SouthWest),
        (Point::new(799.0, 599.0), SouthEast),
        (Point::new(1.0, 300.0), West),
        (Point::new(799.0, 300.0), East),
        (Point::new(400.0, 1.0), North),
        (Point::new(400.0, 599.0), South),
        (Point::new(12.0, 1.0), NorthWest),
    ];
    for (point, expected) in samples {
        assert_eq!(
            resize_direction_at_point(AppUiWindowRole::Workspace, false, point, 800.0, 600.0),
            Some(expected)
        );
        assert_eq!(
            resize_direction_at_point(AppUiWindowRole::Startup, false, point, 800.0, 600.0),
            None
        );
        assert_eq!(
            resize_direction_at_point(AppUiWindowRole::Workspace, true, point, 800.0, 600.0),
            None
        );
    }
    for point in [
        Point::new(6.0, 300.0),
        Point::new(12.0, 12.0),
        Point::new(400.0, 300.0),
        Point::new(-1.0, 0.0),
        Point::new(800.0, 0.0),
        Point::new(f32::NAN, 0.0),
    ] {
        assert_eq!(
            resize_direction_at_point(AppUiWindowRole::Workspace, false, point, 800.0, 600.0),
            None
        );
    }
}

#[test]
fn pre_active_construction_error_releases_scope_before_building_evidence() {
    struct DropProbe(std::sync::Arc<std::sync::atomic::AtomicBool>);

    impl Drop for DropProbe {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::Release);
        }
    }

    let dropped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let observed = std::sync::Arc::clone(&dropped);
    let failure = super::catch_pre_active_window_construction(
        std::time::Instant::now() + std::time::Duration::from_secs(1),
        |stage, _viewer_gpu_startup| {
            *stage = super::AppUiPreActiveWindowStartupStage::SurfaceCreated;
            let _probe = DropProbe(observed);
            Err::<(), _>("injected native construction error".to_owned())
        },
    )
    .expect_err("injected error should fail construction");

    assert!(dropped.load(std::sync::atomic::Ordering::Acquire));
    assert_eq!(failure.primary, "injected native construction error");
    assert_eq!(
        failure.shutdown.last_stage,
        super::AppUiPreActiveWindowStartupStage::SurfaceCreated
    );
    assert!(failure.shutdown.rust_native_authority_released_on_event_loop_thread);
    assert!(matches!(
        failure.shutdown.viewer_gpu,
        super::AppUiPreActiveViewerGpuShutdownEvidence::NotStarted
    ));
    assert!(failure.shutdown.all_created_resources_released());
}

#[test]
fn pre_active_construction_panic_preserves_stage_and_primary_diagnostic() {
    let failure = super::catch_pre_active_window_construction(
        std::time::Instant::now() + std::time::Duration::from_secs(1),
        |stage, _viewer_gpu_startup| -> Result<(), String> {
            *stage = super::AppUiPreActiveWindowStartupStage::DeviceQueueCreated;
            panic!("injected native construction panic")
        },
    )
    .expect_err("injected panic should fail construction");

    assert!(failure.primary.contains("injected native construction panic"));
    assert_eq!(
        failure.shutdown.last_stage,
        super::AppUiPreActiveWindowStartupStage::DeviceQueueCreated
    );
    assert!(failure.shutdown.all_created_resources_released());
}

#[test]
fn caught_event_loop_panic_returns_borrowed_owner_to_the_outer_transaction() {
    let mut owner_marker = 0_u8;
    let result = catch_app_ui_event_loop(|| {
        owner_marker = 1;
        panic!("injected event-loop callback panic")
    });

    assert!(matches!(result, Err(AppUiEventLoopFailure::Panicked(_))));
    owner_marker = 2;
    assert_eq!(owner_marker, 2);
}

#[test]
fn callback_failure_cannot_become_a_normal_event_loop_exit() {
    let result = merge_app_ui_event_loop_failure(
        Ok(()),
        Some("injected role replacement failure".to_owned()),
    );

    assert!(matches!(
        result,
        Err(AppUiEventLoopFailure::Execution(failure))
            if failure == "injected role replacement failure"
    ));
}

#[test]
fn event_loop_and_callback_failures_are_both_retained() {
    let result = merge_app_ui_event_loop_failure(
        Err(AppUiEventLoopFailure::Panicked(
            "event-loop panic".to_owned(),
        )),
        Some("role replacement failure".to_owned()),
    );

    assert!(matches!(
        result,
        Err(AppUiEventLoopFailure::Multiple { primary, callback })
            if matches!(*primary, AppUiEventLoopFailure::Panicked(ref panic)
                if panic == "event-loop panic")
                && callback == "role replacement failure"
    ));
}

#[test]
fn candidate_owner_is_installed_before_fallible_host_publication() {
    let mut active = "old-generation";
    let mut candidate = "candidate-generation";

    let publication = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        with_window_candidate_installed(&mut active, &mut candidate, |installed, retired| {
            assert_eq!(*installed, "candidate-generation");
            assert_eq!(*retired, "old-generation");
            panic!("injected Host publication panic");
        });
    }));

    assert!(publication.is_err());
    assert_eq!(active, "candidate-generation");
    assert_eq!(candidate, "old-generation");
}

#[test]
fn candidate_owner_remains_installed_when_retirement_fails() {
    let mut active = "old-generation";
    let mut candidate = "candidate-generation";

    let transition =
        with_window_candidate_installed(&mut active, &mut candidate, |installed, retired| {
            assert_eq!(*installed, "candidate-generation");
            assert_eq!(*retired, "old-generation");
            Err::<(), _>("injected retirement failure")
        });

    assert_eq!(transition, Err("injected retirement failure"));
    assert_eq!(active, "candidate-generation");
    assert_eq!(candidate, "old-generation");
}

#[cfg(feature = "validation")]
#[test]
fn ordinary_window_shutdown_consumes_app_owner_with_product_deadline() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let host = AppUiHost::new(AppState::new());
    let mut owner = AppUiHostSessionOwner::new(host, None, None);
    let deadline = Instant::now() + APP_UI_WINDOW_PRODUCT_SHUTDOWN_TIMEOUT;
    let result = owner.shutdown_until(deadline, clean_final_window_gpu_shutdown());
    assert!(
        result.as_ref().is_ok_and(|ui| ui.all_resources_released()),
        "{result:?}"
    );
    assert!(owner.host.is_none());
}

#[cfg(feature = "validation")]
#[test]
fn ordinary_window_shutdown_reports_expired_app_owner_deadline() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let host = AppUiHost::new(AppState::new());
    let mut owner = AppUiHostSessionOwner::new(host, None, None);
    let result = owner.shutdown_until(Instant::now(), clean_final_window_gpu_shutdown());
    assert!(
        result.is_err(),
        "ordinary Window accepted an unclosed App owner: {result:?}"
    );
}

#[cfg(feature = "validation")]
#[test]
fn ordinary_window_shutdown_handback_keeps_one_consuming_deadline() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let host = AppUiHost::new(AppState::new());
    let returned: AppUiValidationReturnSlot = Rc::new(RefCell::new(None));
    let deadline = window_consuming_shutdown_deadline(None, Instant::now());
    let mut owner = AppUiHostSessionOwner::new(host, Some(Rc::clone(&returned)), None);
    let result = owner.shutdown_until(deadline, clean_final_window_gpu_shutdown());
    assert!(
        result.as_ref().is_ok_and(|ui| ui.all_resources_released()),
        "{result:?}"
    );
    assert!(owner.host.is_none());
    let handback = returned.borrow_mut().take().expect("actual consuming Host handback");
    assert_eq!(
        handback.shutdown_deadline, deadline,
        "App must receive the exact remaining budget"
    );
    let closed = handback.app_state.shutdown_for_endurance(handback.shutdown_deadline);
    assert!(closed.all_resources_released(), "{closed:?}");
}

#[cfg(feature = "validation")]
#[test]
fn ordinary_window_shutdown_expired_handback_does_not_renew_app_budget() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let host = AppUiHost::new(AppState::new());
    let returned: AppUiValidationReturnSlot = Rc::new(RefCell::new(None));
    let deadline = Instant::now();
    let mut owner = AppUiHostSessionOwner::new(host, Some(Rc::clone(&returned)), Some(deadline));
    let _ = owner.shutdown_until(deadline, clean_final_window_gpu_shutdown());
    assert!(owner.host.is_none());
    let handback = returned.borrow_mut().take().expect("actual expired Host handback");
    assert_eq!(handback.shutdown_deadline, deadline);
    let closed = handback.app_state.shutdown_for_endurance(handback.shutdown_deadline);
    assert!(
        !closed.all_resources_released(),
        "expired shared budget was silently renewed: {closed:?}"
    );
}

#[cfg(feature = "validation")]
#[test]
fn ordinary_window_shutdown_budget_preserves_surface_external_deadline() {
    let now = Instant::now();
    let expired_external = now.checked_sub(Duration::from_secs(1)).expect("past Instant");
    assert_eq!(
        window_consuming_shutdown_deadline(Some(expired_external), now),
        expired_external
    );
    assert_eq!(
        window_consuming_shutdown_deadline(None, now),
        now + APP_UI_WINDOW_PRODUCT_SHUTDOWN_TIMEOUT
    );
}

#[cfg(feature = "validation")]
fn clean_final_window_gpu_shutdown() -> AppUiActiveWindowGpuShutdownEvidence {
    AppUiActiveWindowGpuShutdownEvidence {
        surface_generation: 2,
        device_generation: Some(4),
        publication_cleanup: Ok(()),
        surface_acquisitions: Ok(SurfaceAcquisitionsShutdown {
            active: SurfaceAcquisitionShutdown {
                surface_generation: 2,
                worker_shutdown:
                    crate::app::owned_worker_lifecycle::OwnedWorkerShutdown::Terminated,
                ready_outputs: 0,
                in_use_outputs: 0,
                acquisition_in_flight: false,
                wake_failures: 0,
            },
            retired: Vec::new(),
        }),
        retirement: AppUiWindowGpuRetirementEvidence::Retired(
            ViewerGpuDeviceProgressShutdownEvidence {
                worker_shutdown:
                    crate::app::owned_worker_lifecycle::OwnedWorkerShutdown::Terminated,
                wake_callbacks: serde_json::from_value(
                    serde_json::from_str::<serde_json::Value>(include_str!(concat!(
                        env!("CARGO_MANIFEST_DIR"),
                        "/../../tests/validation/fixtures/window-owner-closure.json"
                    )))
                    .expect("owner fixture")["host_shutdown"]["preview"]["work_callbacks"]
                        .clone(),
                )
                .expect("callback fixture"),
                native_completion_wake_captures_pending: Some(0),
                native_completion_wake_registrations: Some(0),
                native_wake_failures: 0,
                wake_registration_rejections: 0,
                worker_started: true,
                worker_terminated: true,
                worker_panicked: false,
                timed_out: false,
                retirement_requested: true,
                retirement_handoff_accepted: true,
                retirement_completed: true,
                renderer_retirement: Some(mondrian_renderer::ViewerGpuRetirementReceipt {
                    backend_preparation:
                        mondrian_renderer::ViewerBackendPreparationWorkerExit::NotStarted,
                    cpu_yuv_upload: mondrian_renderer::ViewerCpuYuvUploadWorkerExit::Returned,
                    native_device_removed: false,
                }),
                generation_terminal_kind: None,
            },
        ),
    }
}

#[cfg(feature = "validation")]
#[test]
fn final_window_gpu_qualification_requires_active_publication_and_raw_retirement() {
    let clean = clean_final_window_gpu_shutdown();
    assert!(clean.qualifies_normal_runtime());
    assert!(clean.qualification_failure().is_none());

    let mut unregistered = clean_final_window_gpu_shutdown();
    if let AppUiWindowGpuRetirementEvidence::Retired(evidence) = &mut unregistered.retirement {
        evidence.wake_callbacks =
            crate::app::preview_work_notification::preview_work_notification_channel()
                .1
                .shutdown_until(Instant::now() + Duration::from_secs(1));
        assert!(evidence.qualifies_created_inventory(true));
    }
    assert!(!unregistered.qualifies_normal_runtime());

    let mut dirty_publication = clean;
    dirty_publication.publication_cleanup = Err("publication panic".to_owned());
    assert!(!dirty_publication.qualifies_normal_runtime());
    assert!(dirty_publication
        .qualification_failure()
        .is_some_and(|failure| failure.contains("publication panic")));
}

#[cfg(feature = "validation")]
#[test]
fn window_result_preserves_operation_loop_and_cleanup_failures() {
    let result = super::merge_window_operation_result::<u32>(
        Some(Err("original operation".to_owned())),
        Ok(()),
        Some("thumbnail timeout".to_owned()),
    )
    .expect_err("cleanup cannot replace operation failure");
    assert!(result.starts_with("original operation"));
    assert!(result.contains("thumbnail timeout"));
    let result = super::merge_window_operation_result::<u32>(
        Some(Err("original operation".to_owned())),
        Err("event loop".to_owned()),
        Some("catalog timeout".to_owned()),
    )
    .expect_err("all failures retained");
    assert!(result.starts_with("original operation"));
    assert!(result.contains("event loop"));
    assert!(result.contains("catalog timeout"));
    assert_eq!(
        super::merge_window_operation_result(Some(Ok(7)), Ok(()), None),
        Ok(7)
    );
    assert!(super::merge_window_operation_result::<u32>(None, Ok(()), None).is_err());
    assert!(super::merge_window_operation_result(
        Some(Ok(7)),
        Ok(()),
        Some("missing receipt".to_owned())
    )
    .is_err());
    assert_eq!(
        super::merge_window_cleanup_failures(
            Some("GPU timeout".to_owned()),
            Some("UI timeout".to_owned())
        ),
        Some("GPU timeout; UI timeout".to_owned())
    );
}
use super::*;
use crate::app::preview_work_notification::preview_work_notification_channel;
use crate::app::viewer_gpu_output_residency::{
    ViewerGpuOutputDecodeResidency as AppUiViewerGpuOutputDecodeResidency,
    ViewerGpuOutputInputTransformPath as AppUiViewerGpuOutputInputTransformPath,
    ViewerGpuOutputWorkingResidency as AppUiViewerGpuOutputWorkingResidency,
};
use mondrian_core::WorkingColorSpace;
use mondrian_media::{DecodedFrameResidency, DecodedGpuFrameHandleKind};
use mondrian_renderer::{
    GpuNativeDecodedFrameImportSupport, GpuNativeDecodedFrameTextureFormat,
    GpuNativeDecodedFrameVideoSampling, GpuVideoChromaLocation, GpuVideoRange,
    ViewerGpuExecutionResidency, ViewerGpuNativeVideoFacts,
};
use mondrian_ui_core::widget::{EventContext, PaintContext};
use mondrian_ui_core::Widget;

#[test]
fn qualification_diagnostics_bind_full_contract_and_runtime_image() {
    let snapshot = mondrian_core::display_probe::FakeDisplayProbe::sdr_pass().snapshot;
    let diagnostics = DisplaySnapshotDiagnostics::from_snapshot(&snapshot);
    assert_eq!(diagnostics.contract_sha256.len(), 64);
    assert!(diagnostics.contract_sha256.chars().all(|value| value.is_ascii_hexdigit()));

    let runtime_image = viewer_runtime_image_sha256().expect("test runtime image must hash");
    assert_eq!(runtime_image.len(), 64);
    assert!(runtime_image.chars().all(|value| value.is_ascii_hexdigit()));
}

#[cfg(all(target_os = "windows", feature = "validation"))]
#[test]
#[ignore = "requires a native Windows desktop and GPU; run alone"]
fn native_window_role_cycle_retains_surface_and_device_authority() {
    use winit::platform::run_on_demand::EventLoopExtRunOnDemand;
    use winit::platform::windows::EventLoopBuilderExtWindows;

    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let deadline = Instant::now() + Duration::from_secs(120);
    let background = AppUiBackgroundRuntimeOwner::start(deadline)
        .unwrap_or_else(|_| panic!("native test background startup failed"));
    let runtime_guard = background.enter();
    let project_dir = tempfile::tempdir().expect("native role project directory");
    let mut host = AppUiHost::new_with_preferences_path(
        AppState::new(),
        crate::app_ui::preferences_store::AppUiPreferences::default(),
        project_dir.path().join("preferences.json"),
    );
    let project_file = project_dir.path().join("窗口角色.mdp");
    let mut builder = winit::event_loop::EventLoop::<AppUiUserEvent>::with_user_event();
    builder.with_any_thread(true);
    let mut event_loop = builder.build().expect("native role event loop");
    let event_proxy = event_loop.create_proxy();
    let mut candidate: Option<AppUiInitialWindowCandidate> = None;
    let mut exercised = false;
    let result = catch_app_ui_event_loop(|| {
        #[allow(deprecated)]
        event_loop.run_on_demand(|event, elwt| {
            if !matches!(event, winit::event::Event::Resumed) || exercised {
                return;
            }
            exercised = true;
            candidate = Some(
                prepare_initial_window_candidate(elwt, event_proxy.clone(), &host, deadline)
                    .unwrap_or_else(|failure| panic!("native candidate: {}", failure.primary)),
            );
            let candidate = candidate.as_mut().expect("Resumed native candidate");
            let id = candidate.session.window.id();
            let surface_generation = candidate.session.surface_generation_id;
            let device_generation = candidate.session.viewer_gpu_device_progress.generation_id();
            assert!(device_generation.is_some());
            assert!(!candidate.session.window.is_resizable());
            host.with_validation_app_state_mut(|app| {
                app.create_new_project_at(
                    project_file.clone(),
                    "Native role cycle",
                    1280,
                    720,
                    mondrian_core::Rational::new(24, 1),
                )
                .expect("create native role project");
            });
            host.mark_dirty();
            host.refresh_if_dirty(candidate.session.current_bounds.get());
            assert_eq!(host.mode(), AppUiMode::Workspace);
            sync_window_session_role(
                &mut host,
                elwt,
                &candidate.instance,
                &candidate.adapter,
                &candidate.device,
                &mut candidate.session,
            );
            assert!(candidate.session.window.is_resizable());
            mondrian_core::ensure_mondrian_default_ocio_loaded()
                .expect("native staging color context");
            host.with_validation_app_state_mut(|app| {
                let mut sequence = mondrian_timeline::Sequence::new("Native staging");
                sequence.video_tracks[0]
                    .add_clip(
                        mondrian_timeline::Clip::new_solid_color(
                            mondrian_core::AssetId::new(),
                            mondrian_core::Color::from_rgba8(24, 80, 160, 255),
                            mondrian_core::TimelineTime::ZERO,
                            mondrian_core::TimelineTime::new(1, 1).expect("one second"),
                        )
                        .expect("solid source"),
                    )
                    .expect("staging source placement");
                app.test_set_sequence(Some(sequence));
                app.seek(4).expect("staging seek");
                app.play().expect("staging playback");
            });
            host.mark_dirty();
            host.refresh_if_dirty(candidate.session.current_bounds.get());
            stage_window_viewer_gpu_lookahead(
                &mut candidate.session,
                &host,
                host.preferred_cpu_lookahead(),
            );
            assert_eq!(candidate.session.staged_viewer_gpu_successors.len(), 1);
            let normal = logical_size(1300.0, 800.0);
            let _ = candidate.session.window.request_inner_size(normal);
            candidate.session.workspace_placement.observe(&candidate.session.window);
            assert_eq!(candidate.session.workspace_placement.normal_size, normal);
            candidate.session.window.set_maximized(true);
            assert!(candidate.session.window.is_maximized());
            host.with_validation_app_state_mut(|app| app.close_project())
                .expect("close native role project");
            host.mark_dirty();
            host.refresh_if_dirty(candidate.session.current_bounds.get());
            sync_window_session_role(
                &mut host,
                elwt,
                &candidate.instance,
                &candidate.adapter,
                &candidate.device,
                &mut candidate.session,
            );
            assert_eq!(host.mode(), AppUiMode::Startup);
            assert_eq!(candidate.session.staged_viewer_gpu_successors.len(), 0);
            assert!(!candidate.session.window.is_resizable());
            assert!(!candidate.session.window.is_maximized());
            assert_eq!(candidate.session.workspace_placement.normal_size, normal);
            assert!(candidate.session.workspace_placement.maximized);
            let startup_size = candidate
                .session
                .window
                .inner_size()
                .to_logical::<f64>(candidate.session.window.scale_factor());
            assert!((startup_size.width - f64::from(STARTUP_WINDOW_WIDTH)).abs() < 1.0);
            assert!((startup_size.height - f64::from(STARTUP_WINDOW_HEIGHT)).abs() < 1.0);
            host.with_validation_app_state_mut(|app| app.open_project_file(project_file.clone()))
                .expect("reopen native role project");
            host.mark_dirty();
            host.refresh_if_dirty(candidate.session.current_bounds.get());
            sync_window_session_role(
                &mut host,
                elwt,
                &candidate.instance,
                &candidate.adapter,
                &candidate.device,
                &mut candidate.session,
            );
            assert!(candidate.session.window.is_resizable());
            assert!(candidate.session.window.is_maximized());
            assert_eq!(candidate.session.workspace_placement.normal_size, normal);
            assert_eq!(candidate.session.window.id(), id);
            assert_eq!(candidate.session.surface_generation_id, surface_generation);
            assert_eq!(
                candidate.session.viewer_gpu_device_progress.generation_id(),
                device_generation
            );
            assert!(candidate.session.event_loop_failure.is_none());
            candidate.session.window.set_visible(true);
            match candidate.session.surface.get_current_texture() {
                wgpu::CurrentSurfaceTexture::Success(frame)
                | wgpu::CurrentSurfaceTexture::Suboptimal(frame) => candidate.queue.present(frame),
                failure => panic!("retained surface acquisition failed: {failure:?}"),
            }
            elwt.exit();
        })
    });
    let mut candidate = candidate.expect("native candidate created");
    let gpu = candidate.session.shutdown_viewer_gpu_until(&host, deadline);
    assert!(gpu.qualification_failure().is_none(), "{gpu:?}");
    drop(candidate);
    let (state, ui) = host.into_app_state_until(deadline);
    assert!(ui.all_resources_released(), "{ui:?}");
    let app = state.shutdown_for_endurance(deadline);
    assert!(app.all_resources_released(), "{app:?}");
    drop(runtime_guard);
    assert!(background.shutdown_until(deadline).all_created_resources_released());
    assert!(exercised);
    result.expect("native role cycle");
}

#[test]
fn role_change_relayouts_same_sized_surface_with_distinct_diagnostics() {
    let update = surface_lifecycle_update(
        SurfaceLifecycleReason::RoleChanged,
        (1280, 720),
        (1280, 720),
        UiWindowCoordinates::new(1.0),
    );
    assert!(!update.reconfigure_surface);
    assert!(update.relayout_root);
    assert!(update.request_redraw);
    assert_eq!(update.bounds, Some(Rect::new(0.0, 0.0, 1280.0, 720.0)));
    assert_eq!(
        AppUiDisplayContractRefreshReasonDiagnostic::from_reason(
            DisplayOutputContractRefreshReason::SurfaceLifecycle(
                SurfaceLifecycleReason::RoleChanged
            ),
        ),
        AppUiDisplayContractRefreshReasonDiagnostic::RoleChanged,
    );
}

#[test]
fn initial_window_bounds_fit_small_scaled_displays_and_preserve_user_size() {
    let screen = winit::dpi::PhysicalSize::new(1920_u32, 1200_u32);
    let available = screen.to_logical(1.5);
    let mut placement = WorkspaceWindowPlacement::default();
    let fit = |role, last, area| fitted_window_attributes(role, last, Some(area));
    let workspace = fit(AppUiWindowRole::Workspace, placement, available);
    assert!(workspace.maximized);
    assert_eq!(
        workspace.inner_size,
        Some(logical_size(1152.0, 720.0).into())
    );

    let resized = logical_size(1080.0, 620.0);
    placement.record(resized, false, false);
    let reopened = fit(AppUiWindowRole::Workspace, placement, available);
    assert!(!reopened.maximized);
    assert_eq!(reopened.inner_size, Some(resized.into()));

    let small = logical_size(960.0, 540.0);
    let compact = fit(AppUiWindowRole::Workspace, placement, small);
    assert_eq!(compact.min_inner_size, Some(small.into()));
    assert_eq!(compact.inner_size, Some(small.into()));
    let tiny = logical_size(700.0, 412.0);
    let startup = fit(AppUiWindowRole::Startup, placement, tiny);
    assert_eq!(startup.min_inner_size, Some(tiny.into()));
    assert_eq!(startup.inner_size, startup.min_inner_size);
    assert_eq!(startup.max_inner_size, startup.min_inner_size);
    assert!(!startup.maximized);
}

#[test]
fn workspace_placement_respects_scaled_work_area_and_restore_size() {
    let placement = WorkspaceWindowPlacement::default();
    for (width, height) in [(1366.0, 728.0), (1280.0, 680.0), (960.0, 500.0)] {
        let (normal, maximize) = placement.fitted(logical_size(width, height));
        assert!(maximize);
        assert!(normal.width <= f64::from(width) && normal.height <= f64::from(height));
        assert!(normal.width >= f64::from(WORKSPACE_MIN_WIDTH.min(width)));
        assert!(normal.height >= f64::from(WORKSPACE_MIN_HEIGHT.min(height)));
    }
    assert_eq!(
        placement.fitted(logical_size(1920.0, 1040.0)),
        (placement.normal_size, false)
    );
}

#[test]
fn workspace_placement_retains_normal_size_through_maximize_and_minimize() {
    let mut placement = WorkspaceWindowPlacement::default();
    let normal = winit::dpi::LogicalSize::new(1300.0, 800.0);
    placement.record(normal, false, false);
    placement.record(winit::dpi::LogicalSize::new(1920.0, 1080.0), true, false);
    assert_eq!(placement.normal_size, normal);
    assert!(placement.maximized);
    placement.record(winit::dpi::LogicalSize::new(0.0, 0.0), false, true);
    assert_eq!(placement.normal_size, normal);
    assert!(placement.maximized);
    placement.record(normal, false, false);
    assert!(!placement.maximized);
    placement.record(winit::dpi::LogicalSize::new(0.0, 0.0), false, false);
    assert_eq!(placement.normal_size, normal);
}

#[test]
fn preview_completion_burst_queues_one_native_event_until_consumed() {
    let (notifier, watch) = preview_work_notification_channel();
    let pending = Arc::new(AtomicBool::new(false));
    let queued = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let callback_pending = Arc::clone(&pending);
    let callback_queued = Arc::clone(&queued);
    watch
        .install_waker(move || {
            queue_preview_work_event(&callback_pending, || {
                callback_queued.fetch_add(1, Ordering::AcqRel);
                true
            });
        })
        .unwrap_or_else(|failure| panic!("{}", failure.reason));

    for _ in 0..128 {
        notifier.result_became_pollable();
    }

    assert!(pending.load(Ordering::Acquire));
    assert_eq!(queued.load(Ordering::Acquire), 1);
}

#[test]
fn publication_during_bounded_drain_is_requeued_after_rearm() {
    let (notifier, watch) = preview_work_notification_channel();
    let pending = Arc::new(AtomicBool::new(false));
    let queued = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let callback_pending = Arc::clone(&pending);
    let callback_queued = Arc::clone(&queued);
    watch
        .install_waker(move || {
            queue_preview_work_event(&callback_pending, || {
                callback_queued.fetch_add(1, Ordering::AcqRel);
                true
            });
        })
        .unwrap_or_else(|failure| panic!("{}", failure.reason));
    let drain_target_revision = watch.revision();

    // The publisher observes an already queued event and intentionally
    // coalesces. Rearm must compare revisions after clearing that bit.
    notifier.result_became_pollable();
    assert_eq!(queued.load(Ordering::Acquire), 1);
    let rearm_queued = Arc::clone(&queued);
    assert!(rearm_preview_work_event(
        &pending,
        drain_target_revision,
        &watch,
        move || {
            rearm_queued.fetch_add(1, Ordering::AcqRel);
            true
        }
    ));
    assert!(pending.load(Ordering::Acquire));
    assert_eq!(queued.load(Ordering::Acquire), 2);
}

#[test]
fn panicking_native_event_send_restores_the_coalescing_bit() {
    let pending = AtomicBool::new(false);

    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        queue_preview_work_event(&pending, || panic!("test native event send panic"));
    }));

    assert!(panic.is_err());
    assert!(!pending.load(Ordering::Acquire));
    assert!(queue_preview_work_event(&pending, || true));
}

#[test]
fn interactive_playback_poll_never_renews_an_owner_wake() {
    let now = Instant::now();
    for deadline in [
        now - Duration::from_millis(25),
        now + Duration::from_micros(250),
    ] {
        for pending in [false, true] {
            assert_eq!(
                app_ui_interactive_playback_wake_deadline(deadline, now, pending),
                deadline
            );
        }
    }
    let later = now + Duration::from_millis(100);
    assert_eq!(
        app_ui_interactive_playback_wake_deadline(later, now, false),
        later
    );
    assert_eq!(
        app_ui_interactive_playback_wake_deadline(later, now, true),
        now + APP_UI_BUFFERING_INTERACTIVE_WAKE_DELAY
    );
}

#[test]
fn resource_deadline_never_downgrades_polling() {
    let deadline = Instant::now() + Duration::from_secs(1);

    assert_eq!(
        control_flow_wake_no_later_than(winit::event_loop::ControlFlow::Poll, deadline),
        winit::event_loop::ControlFlow::Poll
    );
}

#[test]
fn resource_deadline_arms_an_idle_event_loop() {
    let deadline = Instant::now() + Duration::from_secs(1);

    assert_eq!(
        control_flow_wake_no_later_than(winit::event_loop::ControlFlow::Wait, deadline),
        winit::event_loop::ControlFlow::WaitUntil(deadline)
    );
}

#[test]
fn resource_deadline_preserves_the_earliest_wakeup() {
    let now = Instant::now();
    let earlier = now + Duration::from_millis(100);
    let later = now + Duration::from_secs(1);

    assert_eq!(
        control_flow_wake_no_later_than(winit::event_loop::ControlFlow::WaitUntil(earlier), later,),
        winit::event_loop::ControlFlow::WaitUntil(earlier)
    );
    assert_eq!(
        control_flow_wake_no_later_than(winit::event_loop::ControlFlow::WaitUntil(later), earlier,),
        winit::event_loop::ControlFlow::WaitUntil(earlier)
    );
}

#[test]
fn changing_only_the_color_engine_refreshes_display_management() {
    let policy = mondrian_core::color_models::DisplayManagementPolicy::default();
    assert!(display_color_management_changed(
        &mondrian_core::ColorEngine::mondrian_standard(),
        &policy,
        &mondrian_core::ColorEngine::Aces { preset: mondrian_core::AcesConfigPreset::default() },
        &policy,
    ));
}

#[test]
fn hidden_scopes_create_no_viewer_gpu_request() {
    assert_eq!(
        viewer_program_scopes_request(
            false,
            ColorSpace::Rec709,
            ColorSpace::DisplayP3,
            VideoScopesSettings::default(),
        ),
        Ok(None)
    );
    let visible = viewer_program_scopes_request(
        true,
        ColorSpace::Rec709,
        ColorSpace::DisplayP3,
        VideoScopesSettings::default(),
    )
    .expect("supported Program Output")
    .expect("visible request");
    assert_eq!(visible.signal_color_space(), ColorSpace::Rec709);
    assert_eq!(visible.waveform_mode(), WaveformMode::Luma);

    let monitor_settings = VideoScopesSettings {
        waveform_mode: WaveformMode::RgbParade,
        scale: ProgramScopeScale::Nits1000,
        tap: ProgramScopesTap::MonitorOutput,
        ..VideoScopesSettings::default()
    };
    let monitor = viewer_program_scopes_request(
        true,
        ColorSpace::Rec709,
        ColorSpace::DisplayP3,
        monitor_settings,
    )
    .expect("supported Monitor Output")
    .expect("visible monitor request");
    assert_eq!(monitor.signal_color_space(), ColorSpace::DisplayP3);
    assert_eq!(monitor.waveform_mode(), WaveformMode::RgbParade);
    assert_eq!(monitor.scale(), ProgramScopeScale::Nits1000);
    assert_eq!(monitor.tap(), ProgramScopesTap::MonitorOutput);
}

#[test]
fn viewer_monitoring_is_independent_from_scope_panel_visibility() {
    assert!(viewer_signal_monitor_request(
        ColorSpace::Rec709,
        ColorSpace::DisplayP3,
        VideoScopesSettings::default(),
    )
    .expect("inactive settings")
    .is_none());
    let settings = VideoScopesSettings {
        tap: ProgramScopesTap::MonitorOutput,
        monitoring: mondrian_core::SignalMonitoringSettings {
            false_color: true,
            zebra: true,
            gamut_alarm: true,
            ..Default::default()
        },
        ..VideoScopesSettings::default()
    };
    let request =
        viewer_signal_monitor_request(ColorSpace::Rec709, ColorSpace::DisplayP3, settings)
            .expect("supported monitoring signal")
            .expect("active request");
    assert_eq!(request.tap, ProgramScopesTap::MonitorOutput);
    assert_eq!(request.compliance.signal_color_space, ColorSpace::DisplayP3);
}

#[test]
fn display_calibration_proof_requires_exact_source_and_full_fingerprint() {
    let edge = 17_u16;
    let mut samples = Vec::new();
    let denominator = f32::from(edge - 1);
    for blue in 0..edge {
        for green in 0..edge {
            for red in 0..edge {
                samples.extend_from_slice(&[
                    f32::from(red) / denominator,
                    f32::from(green) / denominator,
                    f32::from(blue) / denominator,
                    1.0,
                ]);
            }
        }
    }
    let fingerprint =
        mondrian_core::display_calibration::IccProfileFingerprint::from_bytes(b"profile-a");
    let calibration =
        mondrian_core::display_calibration::DisplayCalibrationLut3d::from_rgba32f_samples(
            ColorSpace::Srgb,
            fingerprint,
            edge,
            samples,
        )
        .expect("test calibration");
    let mut snapshot = mondrian_core::display_probe::FakeDisplayProbe::sdr_pass().snapshot;
    snapshot.monitor_profile_status =
        mondrian_core::display_contract::MonitorProfileStatus::ManagedIccCalibration {
            source_color_space: ColorSpace::Srgb,
            profile_fingerprint: fingerprint,
        };

    assert!(validate_display_calibration_proof(Some(&snapshot), &calibration).is_ok());

    snapshot.monitor_profile_status =
        mondrian_core::display_contract::MonitorProfileStatus::ManagedIccCalibration {
            source_color_space: ColorSpace::Srgb,
            profile_fingerprint:
                mondrian_core::display_calibration::IccProfileFingerprint::from_bytes(b"profile-b"),
        };
    assert!(validate_display_calibration_proof(Some(&snapshot), &calibration).is_err());
}

#[test]
fn srgb_surface_format_detection_matches_presentation_formats() {
    assert!(is_srgb_surface_format(wgpu::TextureFormat::Bgra8UnormSrgb));
    assert!(is_srgb_surface_format(wgpu::TextureFormat::Rgba8UnormSrgb));
    assert!(!is_srgb_surface_format(wgpu::TextureFormat::Bgra8Unorm));
    assert!(!is_srgb_surface_format(wgpu::TextureFormat::Rgba8Unorm));
}

fn test_surface_capabilities(
    formats: Vec<wgpu::TextureFormat>,
    format_capabilities: Vec<wgpu::SurfaceFormatCapabilities>,
) -> wgpu::SurfaceCapabilities {
    wgpu::SurfaceCapabilities {
        formats,
        format_capabilities,
        present_modes: vec![wgpu::PresentMode::Fifo],
        alpha_modes: vec![wgpu::CompositeAlphaMode::Auto],
        usages: wgpu::TextureUsages::RENDER_ATTACHMENT,
    }
}

fn native_import_support_unavailable() -> GpuNativeDecodedFrameImportSupport {
    GpuNativeDecodedFrameImportSupport::unavailable()
}

fn native_video_sampling() -> GpuNativeDecodedFrameVideoSampling {
    GpuNativeDecodedFrameVideoSampling::from_source_color_space(
        ColorSpace::Rec709,
        GpuVideoRange::Limited,
        8,
        GpuVideoChromaLocation::Left,
    )
}

#[test]
fn surface_format_choice_prefers_srgb_without_fallback() {
    let capabilities = test_surface_capabilities(
        vec![
            wgpu::TextureFormat::Bgra8Unorm,
            wgpu::TextureFormat::Rgba8UnormSrgb,
            wgpu::TextureFormat::Bgra8UnormSrgb,
        ],
        vec![
            wgpu::SurfaceFormatCapabilities {
                format: wgpu::TextureFormat::Rgba8UnormSrgb,
                color_spaces: wgpu::SurfaceColorSpaces::SRGB | wgpu::SurfaceColorSpaces::DISPLAY_P3,
            },
            wgpu::SurfaceFormatCapabilities {
                format: wgpu::TextureFormat::Bgra8UnormSrgb,
                color_spaces: wgpu::SurfaceColorSpaces::SRGB,
            },
        ],
    );

    assert_eq!(
        choose_app_ui_surface_format(&capabilities),
        Ok(AppUiSurfaceColorContract {
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            color_space: wgpu::SurfaceColorSpace::Srgb,
            encoding: AppUiSurfaceEncoding::Srgb,
            hdr_mode: AppUiSurfaceHdrMode::SdrOnly,
        })
    );
}

#[test]
fn surface_format_choice_rejects_non_srgb_formats() {
    let capabilities = test_surface_capabilities(
        vec![
            wgpu::TextureFormat::Bgra8Unorm,
            wgpu::TextureFormat::Rgba8Unorm,
        ],
        Vec::new(),
    );

    assert_eq!(
        choose_app_ui_surface_format(&capabilities),
        Err(AppUiSurfaceColorContractError {
            intent: AppUiSurfacePresentationIntent::SdrSrgb,
            required_color_space: Some(wgpu::SurfaceColorSpace::Srgb),
            available_formats: vec![
                wgpu::TextureFormat::Bgra8Unorm,
                wgpu::TextureFormat::Rgba8Unorm,
            ],
        })
    );
}

#[test]
fn rec601_output_requires_display_transform_before_surface_presentation() {
    assert_eq!(
        app_ui_surface_color_space_for_intent(AppUiSurfacePresentationIntent::DisplayOutput(
            ColorSpace::Rec601Pal
        )),
        None
    );
    assert_eq!(
        app_ui_surface_color_space_for_intent(AppUiSurfacePresentationIntent::DisplayOutput(
            ColorSpace::Rec601Ntsc
        )),
        None
    );
}

#[test]
fn surface_format_choice_rejects_srgb_format_without_srgb_color_space() {
    let capabilities = test_surface_capabilities(
        vec![wgpu::TextureFormat::Bgra8UnormSrgb],
        vec![wgpu::SurfaceFormatCapabilities {
            format: wgpu::TextureFormat::Bgra8UnormSrgb,
            color_spaces: wgpu::SurfaceColorSpaces::DISPLAY_P3,
        }],
    );

    assert_eq!(
        choose_app_ui_surface_format(&capabilities),
        Err(AppUiSurfaceColorContractError {
            intent: AppUiSurfacePresentationIntent::SdrSrgb,
            required_color_space: Some(wgpu::SurfaceColorSpace::Srgb),
            available_formats: vec![wgpu::TextureFormat::Bgra8UnormSrgb],
        })
    );
}

#[test]
fn surface_format_choice_can_select_display_p3_surface_contract() {
    let capabilities = test_surface_capabilities(
        vec![wgpu::TextureFormat::Bgra8UnormSrgb],
        vec![wgpu::SurfaceFormatCapabilities {
            format: wgpu::TextureFormat::Bgra8UnormSrgb,
            color_spaces: wgpu::SurfaceColorSpaces::SRGB | wgpu::SurfaceColorSpaces::DISPLAY_P3,
        }],
    );

    assert_eq!(
        choose_app_ui_surface_color_contract(
            &capabilities,
            AppUiSurfacePresentationIntent::DisplayOutput(ColorSpace::DisplayP3),
        ),
        Ok(AppUiSurfaceColorContract {
            format: wgpu::TextureFormat::Bgra8UnormSrgb,
            color_space: wgpu::SurfaceColorSpace::DisplayP3,
            encoding: AppUiSurfaceEncoding::Srgb,
            hdr_mode: AppUiSurfaceHdrMode::SdrOnly,
        })
    );
}

#[test]
fn surface_format_choice_can_select_pq_hdr_surface_contract() {
    let capabilities = test_surface_capabilities(
        vec![wgpu::TextureFormat::Bgra8UnormSrgb],
        vec![
            wgpu::SurfaceFormatCapabilities {
                format: wgpu::TextureFormat::Bgra8UnormSrgb,
                color_spaces: wgpu::SurfaceColorSpaces::SRGB,
            },
            wgpu::SurfaceFormatCapabilities {
                format: wgpu::TextureFormat::Rgba16Float,
                color_spaces: wgpu::SurfaceColorSpaces::BT2100_PQ
                    | wgpu::SurfaceColorSpaces::EXTENDED_SRGB_LINEAR,
            },
            wgpu::SurfaceFormatCapabilities {
                format: wgpu::TextureFormat::Rgb10a2Unorm,
                color_spaces: wgpu::SurfaceColorSpaces::BT2100_PQ,
            },
        ],
    );

    assert_eq!(
        choose_app_ui_surface_color_contract(
            &capabilities,
            AppUiSurfacePresentationIntent::DisplayOutput(ColorSpace::Rec2100Pq),
        ),
        Ok(AppUiSurfaceColorContract {
            format: wgpu::TextureFormat::Rgba16Float,
            color_space: if cfg!(target_os = "macos") {
                wgpu::SurfaceColorSpace::ExtendedSrgbLinear
            } else {
                wgpu::SurfaceColorSpace::Bt2100Pq
            },
            encoding: if cfg!(target_os = "macos") {
                AppUiSurfaceEncoding::ExtendedLinear
            } else {
                AppUiSurfaceEncoding::Pq
            },
            hdr_mode: AppUiSurfaceHdrMode::HdrPq,
        })
    );
}

#[test]
fn surface_format_choice_can_select_hlg_hdr_surface_contract() {
    let capabilities = test_surface_capabilities(
        vec![wgpu::TextureFormat::Bgra8UnormSrgb],
        vec![
            wgpu::SurfaceFormatCapabilities {
                format: wgpu::TextureFormat::Bgra8UnormSrgb,
                color_spaces: wgpu::SurfaceColorSpaces::SRGB,
            },
            wgpu::SurfaceFormatCapabilities {
                format: wgpu::TextureFormat::Rgb10a2Unorm,
                color_spaces: wgpu::SurfaceColorSpaces::BT2100_HLG,
            },
            wgpu::SurfaceFormatCapabilities {
                format: wgpu::TextureFormat::Rgba16Float,
                color_spaces: wgpu::SurfaceColorSpaces::EXTENDED_SRGB_LINEAR,
            },
        ],
    );

    assert_eq!(
        choose_app_ui_surface_color_contract(
            &capabilities,
            AppUiSurfacePresentationIntent::DisplayOutput(ColorSpace::Rec2100Hlg),
        ),
        Ok(AppUiSurfaceColorContract {
            format: if cfg!(target_os = "macos") {
                wgpu::TextureFormat::Rgba16Float
            } else {
                wgpu::TextureFormat::Rgb10a2Unorm
            },
            color_space: if cfg!(target_os = "macos") {
                wgpu::SurfaceColorSpace::ExtendedSrgbLinear
            } else {
                wgpu::SurfaceColorSpace::Bt2100Hlg
            },
            encoding: if cfg!(target_os = "macos") {
                AppUiSurfaceEncoding::ExtendedLinear
            } else {
                AppUiSurfaceEncoding::Hlg
            },
            hdr_mode: AppUiSurfaceHdrMode::HdrHlg,
        })
    );
}

#[test]
fn surface_format_choice_rejects_hdr_on_srgb_only_surface() {
    let capabilities = test_surface_capabilities(
        vec![wgpu::TextureFormat::Bgra8UnormSrgb],
        vec![wgpu::SurfaceFormatCapabilities {
            format: wgpu::TextureFormat::Bgra8UnormSrgb,
            color_spaces: wgpu::SurfaceColorSpaces::SRGB,
        }],
    );

    assert_eq!(
        choose_app_ui_surface_color_contract(
            &capabilities,
            AppUiSurfacePresentationIntent::DisplayOutput(ColorSpace::Rec2100Hlg),
        ),
        Err(AppUiSurfaceColorContractError {
            intent: AppUiSurfacePresentationIntent::DisplayOutput(ColorSpace::Rec2100Hlg),
            required_color_space: Some(if cfg!(target_os = "macos") {
                wgpu::SurfaceColorSpace::ExtendedSrgbLinear
            } else {
                wgpu::SurfaceColorSpace::Bt2100Hlg
            }),
            available_formats: vec![wgpu::TextureFormat::Bgra8UnormSrgb],
        })
    );
}

#[test]
fn surface_format_choice_rejects_log_as_presentation_contract() {
    let capabilities = test_surface_capabilities(
        vec![wgpu::TextureFormat::Bgra8UnormSrgb],
        vec![wgpu::SurfaceFormatCapabilities {
            format: wgpu::TextureFormat::Bgra8UnormSrgb,
            color_spaces: wgpu::SurfaceColorSpaces::SRGB,
        }],
    );

    assert_eq!(
        choose_app_ui_surface_color_contract(
            &capabilities,
            AppUiSurfacePresentationIntent::DisplayOutput(ColorSpace::SonySLog3SGamut3Cine,),
        ),
        Err(AppUiSurfaceColorContractError {
            intent: AppUiSurfacePresentationIntent::DisplayOutput(ColorSpace::SonySLog3SGamut3Cine,),
            required_color_space: None,
            available_formats: vec![wgpu::TextureFormat::Bgra8UnormSrgb],
        })
    );
}

fn test_display_output_contract() -> AppUiDisplayOutputContract {
    AppUiDisplayOutputContract {
        surface_color: AppUiSurfaceColorContract {
            format: wgpu::TextureFormat::Bgra8UnormSrgb,
            color_space: wgpu::SurfaceColorSpace::Srgb,
            encoding: AppUiSurfaceEncoding::Srgb,
            hdr_mode: AppUiSurfaceHdrMode::SdrOnly,
        },
        display_target: AppUiDisplayTarget {
            name: Some("test-display".to_owned()),
            position: (0, 0),
            physical_size: (3840, 2160),
            native_display_id: None,
            native_display_path_id: None,
            scale_factor_ppm: 1_000_000,
            refresh_rate_millihertz: Some(60_000),
        },
        display_hdr_info: wgpu::DisplayHdrInfo::default(),
        available_formats: vec![wgpu::TextureFormat::Bgra8UnormSrgb],
        format_color_spaces: vec![AppUiSurfaceFormatColorSpaces {
            format: wgpu::TextureFormat::Bgra8UnormSrgb,
            srgb: true,
            extended_srgb_linear: false,
            display_p3: false,
            bt2100_pq: false,
            bt2100_hlg: false,
            extended_srgb: false,
            extended_display_p3: false,
        }],
        present_modes: vec![wgpu::PresentMode::Fifo],
        alpha_modes: vec![wgpu::CompositeAlphaMode::Auto],
    }
}

#[test]
fn display_output_contract_blocks_hdr_boundary_on_sdr_surface() {
    let contract = test_display_output_contract();
    let boundary = ProgramOutputBoundary::display(
        ColorSpace::Rec2100Pq,
        false,
        mondrian_core::ColorEngine::mondrian_standard(),
    );

    assert_eq!(
        contract.boundary_blocker(&boundary),
        Some(AppUiDisplayBoundaryBlocker::HdrOutputRequiresHdrSurface {
            output_color_space: ColorSpace::Rec2100Pq,
            selected_surface_format: wgpu::TextureFormat::Bgra8UnormSrgb,
            selected_surface_color_space: wgpu::SurfaceColorSpace::Srgb,
            selected_surface_encoding: AppUiSurfaceEncoding::Srgb,
            surface_hdr_mode: AppUiSurfaceHdrMode::SdrOnly,
            supported_surface_color_spaces: vec![wgpu::SurfaceColorSpace::Srgb],
        })
    );
    assert_eq!(
        contract.boundary_blocker(&boundary).map(|blocker| blocker.diagnostics()),
        Some(AppUiDisplayBoundaryBlockerDiagnostics {
            kind: AppUiDisplayBoundaryBlockerKind::HdrOutputRequiresHdrSurface,
            output_color_space: ColorSpace::Rec2100Pq,
            selected_surface_format: AppUiSurfaceFormatDiagnostic::Bgra8UnormSrgb,
            selected_surface_color_space: AppUiSurfaceColorSpaceDiagnostic::Srgb,
            selected_surface_encoding: AppUiSurfaceEncodingDiagnostic::Srgb,
            surface_hdr_mode: AppUiSurfaceHdrMode::SdrOnly,
            supported_surface_color_space_count: 1,
            supports_srgb: true,
            supports_display_p3: false,
            supports_extended_srgb_linear: false,
            supports_extended_srgb: false,
            supports_extended_display_p3: false,
            supports_bt2100_pq: false,
            supports_bt2100_hlg: false,
        })
    );
}

#[test]
fn display_output_contract_accepts_sdr_boundary_on_srgb_surface() {
    let contract = test_display_output_contract();
    let boundary = ProgramOutputBoundary::display(
        ColorSpace::Rec709,
        false,
        mondrian_core::ColorEngine::mondrian_standard(),
    );

    assert_eq!(contract.boundary_blocker(&boundary), None);
}

#[test]
fn display_output_contract_accepts_srgb_boundary_on_srgb_surface() {
    let contract = test_display_output_contract();
    let boundary = ProgramOutputBoundary::display(
        ColorSpace::Srgb,
        false,
        mondrian_core::ColorEngine::mondrian_standard(),
    );

    assert_eq!(contract.boundary_blocker(&boundary), None);
}

#[test]
fn display_presentation_readiness_is_current_for_matching_srgb_surface() {
    let contract = test_display_output_contract();
    let boundary = ProgramOutputBoundary::display(
        ColorSpace::Rec709,
        false,
        mondrian_core::ColorEngine::mondrian_standard(),
    );

    assert_eq!(
        contract.presentation_readiness_for_boundary(&boundary),
        AppUiDisplayPresentationReadinessDiagnostics {
            status: AppUiDisplayPresentationReadinessStatus::Current,
            output_color_space: ColorSpace::Rec709,
            current_surface_format: AppUiSurfaceFormatDiagnostic::Bgra8UnormSrgb,
            current_surface_color_space: AppUiSurfaceColorSpaceDiagnostic::Srgb,
            current_surface_encoding: AppUiSurfaceEncodingDiagnostic::Srgb,
            current_surface_hdr_mode: AppUiSurfaceHdrMode::SdrOnly,
            desired_surface_format: Some(AppUiSurfaceFormatDiagnostic::Bgra8UnormSrgb),
            desired_surface_color_space: Some(AppUiSurfaceColorSpaceDiagnostic::Srgb),
            desired_surface_encoding: Some(AppUiSurfaceEncodingDiagnostic::Srgb),
            desired_surface_hdr_mode: Some(AppUiSurfaceHdrMode::SdrOnly),
            payload_blocker: None,
        }
    );
}

#[test]
fn display_output_contract_blocks_display_p3_boundary_on_srgb_surface() {
    let mut contract = test_display_output_contract();
    contract.format_color_spaces[0].display_p3 = true;
    let boundary = ProgramOutputBoundary::display(
        ColorSpace::DisplayP3,
        false,
        mondrian_core::ColorEngine::mondrian_standard(),
    );

    assert_eq!(
        contract.boundary_blocker(&boundary),
        Some(
            AppUiDisplayBoundaryBlocker::OutputColorSpaceRequiresSurfaceColorSpace {
                output_color_space: ColorSpace::DisplayP3,
                selected_surface_format: wgpu::TextureFormat::Bgra8UnormSrgb,
                selected_surface_color_space: wgpu::SurfaceColorSpace::Srgb,
                selected_surface_encoding: AppUiSurfaceEncoding::Srgb,
                surface_hdr_mode: AppUiSurfaceHdrMode::SdrOnly,
                supported_surface_color_spaces: vec![
                    wgpu::SurfaceColorSpace::Srgb,
                    wgpu::SurfaceColorSpace::DisplayP3,
                ],
            }
        )
    );
}

#[test]
fn display_presentation_readiness_reports_supported_p3_reconfiguration_required() {
    let mut contract = test_display_output_contract();
    contract.format_color_spaces[0].display_p3 = true;
    let boundary = ProgramOutputBoundary::display(
        ColorSpace::DisplayP3,
        false,
        mondrian_core::ColorEngine::mondrian_standard(),
    );

    assert_eq!(
        contract.presentation_readiness_for_boundary(&boundary),
        AppUiDisplayPresentationReadinessDiagnostics {
            status: AppUiDisplayPresentationReadinessStatus::ReconfigurationRequired,
            output_color_space: ColorSpace::DisplayP3,
            current_surface_format: AppUiSurfaceFormatDiagnostic::Bgra8UnormSrgb,
            current_surface_color_space: AppUiSurfaceColorSpaceDiagnostic::Srgb,
            current_surface_encoding: AppUiSurfaceEncodingDiagnostic::Srgb,
            current_surface_hdr_mode: AppUiSurfaceHdrMode::SdrOnly,
            desired_surface_format: Some(AppUiSurfaceFormatDiagnostic::Bgra8UnormSrgb),
            desired_surface_color_space: Some(AppUiSurfaceColorSpaceDiagnostic::DisplayP3),
            desired_surface_encoding: Some(AppUiSurfaceEncodingDiagnostic::Srgb),
            desired_surface_hdr_mode: Some(AppUiSurfaceHdrMode::SdrOnly),
            payload_blocker: None,
        }
    );
}

#[test]
fn display_output_contract_accepts_display_p3_boundary_on_display_p3_surface() {
    let mut contract = test_display_output_contract();
    contract.surface_color.color_space = wgpu::SurfaceColorSpace::DisplayP3;
    contract.format_color_spaces[0].display_p3 = true;
    let boundary = ProgramOutputBoundary::display(
        ColorSpace::DisplayP3,
        false,
        mondrian_core::ColorEngine::mondrian_standard(),
    );

    assert_eq!(contract.boundary_blocker(&boundary), None);
}

#[test]
fn display_output_contract_accepts_pq_boundary_on_pq_surface() {
    let mut contract = test_display_output_contract();
    contract.surface_color.color_space = if cfg!(target_os = "macos") {
        wgpu::SurfaceColorSpace::ExtendedSrgbLinear
    } else {
        wgpu::SurfaceColorSpace::Bt2100Pq
    };
    contract.surface_color.encoding = if cfg!(target_os = "macos") {
        AppUiSurfaceEncoding::ExtendedLinear
    } else {
        AppUiSurfaceEncoding::Pq
    };
    contract.surface_color.hdr_mode = AppUiSurfaceHdrMode::HdrPq;
    if cfg!(target_os = "macos") {
        contract.format_color_spaces[0].extended_srgb_linear = true;
    } else {
        contract.format_color_spaces[0].bt2100_pq = true;
    }
    let boundary = ProgramOutputBoundary::display(
        ColorSpace::Rec2100Pq,
        false,
        mondrian_core::ColorEngine::mondrian_standard(),
    );

    assert_eq!(contract.boundary_blocker(&boundary), None);
}

#[cfg(target_os = "macos")]
#[test]
fn switching_pq_to_hlg_on_the_same_edr_surface_rebuilds_the_ui_carrier() {
    let mut pq = test_display_output_contract();
    pq.surface_color.format = wgpu::TextureFormat::Rgba16Float;
    pq.surface_color.color_space = wgpu::SurfaceColorSpace::ExtendedSrgbLinear;
    pq.surface_color.encoding = AppUiSurfaceEncoding::ExtendedLinear;
    pq.surface_color.hdr_mode = AppUiSurfaceHdrMode::HdrPq;
    let mut hlg = pq.clone();
    hlg.surface_color.encoding = AppUiSurfaceEncoding::ExtendedLinear;
    hlg.surface_color.hdr_mode = AppUiSurfaceHdrMode::HdrHlg;

    assert!(app_ui_surface_color_space_matches_display_output(
        pq.surface_color,
        ColorSpace::Rec2100Pq
    ));
    assert!(!app_ui_surface_color_space_matches_display_output(
        pq.surface_color,
        ColorSpace::Rec2100Hlg
    ));
    assert!(display_output_contract_requires_gpu_preview_invalidation(
        &pq, &hlg
    ));
    assert!(display_output_contract_requires_renderer_rebuild(&pq, &hlg));
}

#[test]
fn display_output_contract_blocks_pq_boundary_on_hlg_surface_as_color_space_mismatch() {
    let mut contract = test_display_output_contract();
    contract.surface_color.color_space = if cfg!(target_os = "macos") {
        wgpu::SurfaceColorSpace::ExtendedSrgbLinear
    } else {
        wgpu::SurfaceColorSpace::Bt2100Hlg
    };
    contract.surface_color.encoding = if cfg!(target_os = "macos") {
        AppUiSurfaceEncoding::ExtendedLinear
    } else {
        AppUiSurfaceEncoding::Hlg
    };
    contract.surface_color.hdr_mode = AppUiSurfaceHdrMode::HdrHlg;
    contract.format_color_spaces[0].bt2100_pq = true;
    contract.format_color_spaces[0].bt2100_hlg = true;
    contract.format_color_spaces[0].extended_srgb_linear = cfg!(target_os = "macos");
    let boundary = ProgramOutputBoundary::display(
        ColorSpace::Rec2100Pq,
        false,
        mondrian_core::ColorEngine::mondrian_standard(),
    );

    assert_eq!(
        contract.boundary_blocker(&boundary),
        Some(
            AppUiDisplayBoundaryBlocker::OutputColorSpaceRequiresSurfaceColorSpace {
                output_color_space: ColorSpace::Rec2100Pq,
                selected_surface_format: wgpu::TextureFormat::Bgra8UnormSrgb,
                selected_surface_color_space: if cfg!(target_os = "macos") {
                    wgpu::SurfaceColorSpace::ExtendedSrgbLinear
                } else {
                    wgpu::SurfaceColorSpace::Bt2100Hlg
                },
                selected_surface_encoding: if cfg!(target_os = "macos") {
                    AppUiSurfaceEncoding::ExtendedLinear
                } else {
                    AppUiSurfaceEncoding::Hlg
                },
                surface_hdr_mode: AppUiSurfaceHdrMode::HdrHlg,
                supported_surface_color_spaces: vec![
                    wgpu::SurfaceColorSpace::Srgb,
                    #[cfg(target_os = "macos")]
                    wgpu::SurfaceColorSpace::ExtendedSrgbLinear,
                    wgpu::SurfaceColorSpace::Bt2100Pq,
                    wgpu::SurfaceColorSpace::Bt2100Hlg,
                ],
            }
        )
    );
}

#[test]
fn display_output_contract_blocks_rec2020_boundary_without_surface_contract() {
    let mut contract = test_display_output_contract();
    contract.format_color_spaces[0].display_p3 = true;
    contract.format_color_spaces[0].bt2100_pq = true;
    contract.format_color_spaces[0].bt2100_hlg = true;
    let boundary = ProgramOutputBoundary::display(
        ColorSpace::Rec2020,
        false,
        mondrian_core::ColorEngine::mondrian_standard(),
    );

    assert_eq!(
        contract.boundary_blocker(&boundary),
        Some(
            AppUiDisplayBoundaryBlocker::OutputColorSpaceRequiresSurfaceColorSpace {
                output_color_space: ColorSpace::Rec2020,
                selected_surface_format: wgpu::TextureFormat::Bgra8UnormSrgb,
                selected_surface_color_space: wgpu::SurfaceColorSpace::Srgb,
                selected_surface_encoding: AppUiSurfaceEncoding::Srgb,
                surface_hdr_mode: AppUiSurfaceHdrMode::SdrOnly,
                supported_surface_color_spaces: vec![
                    wgpu::SurfaceColorSpace::Srgb,
                    wgpu::SurfaceColorSpace::DisplayP3,
                    wgpu::SurfaceColorSpace::Bt2100Pq,
                    wgpu::SurfaceColorSpace::Bt2100Hlg,
                ],
            }
        )
    );
}

#[test]
fn display_output_contract_blocks_log_boundary_without_surface_contract() {
    let contract = test_display_output_contract();
    let boundary = ProgramOutputBoundary::display(
        ColorSpace::SonySLog3SGamut3Cine,
        false,
        mondrian_core::ColorEngine::mondrian_standard(),
    );

    assert_eq!(
        contract.boundary_blocker(&boundary),
        Some(
            AppUiDisplayBoundaryBlocker::OutputColorSpaceRequiresSurfaceColorSpace {
                output_color_space: ColorSpace::SonySLog3SGamut3Cine,
                selected_surface_format: wgpu::TextureFormat::Bgra8UnormSrgb,
                selected_surface_color_space: wgpu::SurfaceColorSpace::Srgb,
                selected_surface_encoding: AppUiSurfaceEncoding::Srgb,
                surface_hdr_mode: AppUiSurfaceHdrMode::SdrOnly,
                supported_surface_color_spaces: vec![wgpu::SurfaceColorSpace::Srgb],
            }
        )
    );
}

#[test]
fn display_presentation_readiness_reports_unsupported_log_presentation_intent() {
    let contract = test_display_output_contract();
    let boundary = ProgramOutputBoundary::display(
        ColorSpace::SonySLog3SGamut3Cine,
        false,
        mondrian_core::ColorEngine::mondrian_standard(),
    );

    assert_eq!(
        contract.presentation_readiness_for_boundary(&boundary),
        AppUiDisplayPresentationReadinessDiagnostics {
            status: AppUiDisplayPresentationReadinessStatus::UnsupportedPresentationIntent,
            output_color_space: ColorSpace::SonySLog3SGamut3Cine,
            current_surface_format: AppUiSurfaceFormatDiagnostic::Bgra8UnormSrgb,
            current_surface_color_space: AppUiSurfaceColorSpaceDiagnostic::Srgb,
            current_surface_encoding: AppUiSurfaceEncodingDiagnostic::Srgb,
            current_surface_hdr_mode: AppUiSurfaceHdrMode::SdrOnly,
            desired_surface_format: None,
            desired_surface_color_space: None,
            desired_surface_encoding: None,
            desired_surface_hdr_mode: None,
            payload_blocker: None,
        }
    );
}

#[test]
fn surface_format_supported_color_spaces_have_deterministic_order() {
    let color_spaces = AppUiSurfaceFormatColorSpaces {
        format: wgpu::TextureFormat::Bgra8UnormSrgb,
        srgb: true,
        extended_srgb_linear: true,
        display_p3: true,
        bt2100_pq: true,
        bt2100_hlg: true,
        extended_srgb: true,
        extended_display_p3: true,
    };

    assert_eq!(
        color_spaces.supported_surface_color_spaces(),
        vec![
            wgpu::SurfaceColorSpace::Srgb,
            wgpu::SurfaceColorSpace::DisplayP3,
            wgpu::SurfaceColorSpace::ExtendedSrgbLinear,
            wgpu::SurfaceColorSpace::ExtendedSrgb,
            wgpu::SurfaceColorSpace::ExtendedDisplayP3,
            wgpu::SurfaceColorSpace::Bt2100Pq,
            wgpu::SurfaceColorSpace::Bt2100Hlg,
        ]
    );
}

#[test]
fn app_ui_event_loop_telemetry_records_slow_stage_stats() {
    let mut telemetry = AppUiEventLoopTelemetry::default();

    telemetry.record_stage_duration(
        AppUiEventLoopStage::PollBackgroundTasks,
        Duration::from_micros(APP_UI_EVENT_LOOP_SLOW_STAGE_BUDGET_US - 1),
    );
    telemetry.record_stage_duration(
        AppUiEventLoopStage::PollBackgroundTasks,
        Duration::from_micros(APP_UI_EVENT_LOOP_SLOW_STAGE_BUDGET_US),
    );

    let stats = telemetry.stage_stats(AppUiEventLoopStage::PollBackgroundTasks);
    assert_eq!(stats.calls, 2);
    assert_eq!(stats.slow_calls, 1);
    assert_eq!(
        stats.accumulated_duration_us,
        APP_UI_EVENT_LOOP_SLOW_STAGE_BUDGET_US.saturating_mul(2).saturating_sub(1)
    );
    assert_eq!(
        stats.max_duration_us,
        APP_UI_EVENT_LOOP_SLOW_STAGE_BUDGET_US
    );
    assert_eq!(
        stats.last_duration_us,
        Some(APP_UI_EVENT_LOOP_SLOW_STAGE_BUDGET_US)
    );
}

#[test]
fn app_ui_event_loop_stage_names_are_stable() {
    assert_eq!(AppUiEventLoopStage::DrainActions.as_str(), "drain_actions");
    assert_eq!(
        AppUiEventLoopStage::RedrawRequested.as_str(),
        "redraw_requested"
    );
    assert_eq!(
        AppUiEventLoopStage::PrepareViewerGpuPreview.as_str(),
        "prepare_viewer_gpu_preview"
    );
    assert_eq!(
        AppUiEventLoopStage::RefreshIfDirty.as_str(),
        "refresh_if_dirty"
    );
    assert_eq!(
        AppUiEventLoopStage::PaintAndRender.as_str(),
        "paint_and_render"
    );
    assert_eq!(
        AppUiEventLoopStage::PollBackgroundTasks.as_str(),
        "poll_background_tasks"
    );
    assert_eq!(
        AppUiEventLoopStage::AdvancePlaybackClock.as_str(),
        "advance_playback_clock"
    );
}

#[test]
fn viewer_gpu_output_telemetry_records_skip_and_failure_outcomes() {
    let mut telemetry = AppUiViewerGpuOutputTelemetry::default();
    let blocker = AppUiDisplayBoundaryBlocker::HdrOutputRequiresHdrSurface {
        output_color_space: ColorSpace::Rec2100Pq,
        selected_surface_format: wgpu::TextureFormat::Bgra8UnormSrgb,
        selected_surface_color_space: wgpu::SurfaceColorSpace::Srgb,
        selected_surface_encoding: AppUiSurfaceEncoding::Srgb,
        surface_hdr_mode: AppUiSurfaceHdrMode::SdrOnly,
        supported_surface_color_spaces: vec![wgpu::SurfaceColorSpace::Srgb],
    };

    telemetry.record_invocation();
    telemetry.record_non_workspace_skip();
    telemetry.record_invocation();
    telemetry.record_current_skip();
    telemetry.record_invocation();
    telemetry.record_loading_skip();
    telemetry.record_invocation();
    telemetry.record_unavailable_skip();
    telemetry.record_invocation();
    telemetry.record_invalid_texture_key();
    telemetry.record_invocation();
    telemetry.record_display_contract_blocker(&blocker);
    telemetry.record_invocation();
    telemetry.record_record_failure();
    telemetry.record_invocation();
    telemetry.record_missing_output_texture();

    assert_eq!(telemetry.invocations, 8);
    assert_eq!(telemetry.non_workspace_skips, 1);
    assert_eq!(telemetry.current_skips, 1);
    assert_eq!(telemetry.loading_skips, 1);
    assert_eq!(telemetry.unavailable_skips, 1);
    assert_eq!(telemetry.invalid_texture_keys, 1);
    assert_eq!(telemetry.display_contract_blockers, 1);
    assert_eq!(telemetry.display_contract_hdr_surface_blockers, 1);
    assert_eq!(telemetry.display_contract_surface_color_space_blockers, 0);
    assert_eq!(telemetry.record_failures, 1);
    assert_eq!(telemetry.missing_output_textures, 1);
    assert_eq!(telemetry.last_display_contract_blocker, None);
    assert_eq!(
        telemetry.last_outcome,
        Some(AppUiViewerGpuOutputOutcome::OutputTextureMissing)
    );
    assert_eq!(
        telemetry.diagnostics(RenderGpuOutputRuntimeDiagnosticsReport::default()).health,
        AppUiViewerGpuOutputHealthSummary {
            status: AppUiViewerGpuOutputHealthStatus::Failed,
            display_boundary_ready: true,
            presentation_ready: true,
            ..AppUiViewerGpuOutputHealthSummary::default()
        }
    );
    assert_eq!(
        telemetry
            .diagnostics(RenderGpuOutputRuntimeDiagnosticsReport::default())
            .health_counts,
        AppUiViewerGpuOutputHealthCounts {
            waiting: 5,
            blocked: 1,
            failed: 2,
            ..AppUiViewerGpuOutputHealthCounts::default()
        }
    );
}

#[test]
fn viewer_gpu_output_telemetry_classifies_display_boundary_blockers() {
    let mut telemetry = AppUiViewerGpuOutputTelemetry::default();
    let hdr_blocker = AppUiDisplayBoundaryBlocker::HdrOutputRequiresHdrSurface {
        output_color_space: ColorSpace::Rec2100Pq,
        selected_surface_format: wgpu::TextureFormat::Bgra8UnormSrgb,
        selected_surface_color_space: wgpu::SurfaceColorSpace::Srgb,
        selected_surface_encoding: AppUiSurfaceEncoding::Srgb,
        surface_hdr_mode: AppUiSurfaceHdrMode::SdrOnly,
        supported_surface_color_spaces: vec![
            wgpu::SurfaceColorSpace::Srgb,
            wgpu::SurfaceColorSpace::Bt2100Pq,
        ],
    };
    let p3_blocker = AppUiDisplayBoundaryBlocker::OutputColorSpaceRequiresSurfaceColorSpace {
        output_color_space: ColorSpace::DisplayP3,
        selected_surface_format: wgpu::TextureFormat::Bgra8UnormSrgb,
        selected_surface_color_space: wgpu::SurfaceColorSpace::Srgb,
        selected_surface_encoding: AppUiSurfaceEncoding::Srgb,
        surface_hdr_mode: AppUiSurfaceHdrMode::SdrOnly,
        supported_surface_color_spaces: vec![
            wgpu::SurfaceColorSpace::Srgb,
            wgpu::SurfaceColorSpace::DisplayP3,
        ],
    };

    telemetry.record_display_contract_blocker(&hdr_blocker);
    telemetry.record_display_contract_blocker(&p3_blocker);

    assert_eq!(
        telemetry.diagnostics(RenderGpuOutputRuntimeDiagnosticsReport::default()),
        AppUiViewerGpuOutputDiagnostics {
            display_contract_blockers: 2,
            display_contract_hdr_surface_blockers: 1,
            display_contract_surface_color_space_blockers: 1,
            last_display_contract_blocker: Some(AppUiDisplayBoundaryBlockerDiagnostics {
                kind: AppUiDisplayBoundaryBlockerKind::OutputColorSpaceRequiresSurfaceColorSpace,
                output_color_space: ColorSpace::DisplayP3,
                selected_surface_format: AppUiSurfaceFormatDiagnostic::Bgra8UnormSrgb,
                selected_surface_color_space: AppUiSurfaceColorSpaceDiagnostic::Srgb,
                selected_surface_encoding: AppUiSurfaceEncodingDiagnostic::Srgb,
                surface_hdr_mode: AppUiSurfaceHdrMode::SdrOnly,
                supported_surface_color_space_count: 2,
                supports_srgb: true,
                supports_display_p3: true,
                supports_extended_srgb_linear: false,
                supports_extended_srgb: false,
                supports_extended_display_p3: false,
                supports_bt2100_pq: false,
                supports_bt2100_hlg: false,
            }),
            display_issue_summary: Some(AppUiDisplayIssueSummary {
                reason: AppUiDisplayIssueReason::OutputColorSpaceRequiresSurfaceColorSpace,
                output_color_space: ColorSpace::DisplayP3,
                preceding_display_contract_refresh: None,
                display_target: None,
                current_surface_format: None,
                current_surface_color_space: None,
                current_surface_encoding: None,
                selected_surface_format: Some(AppUiSurfaceFormatDiagnostic::Bgra8UnormSrgb),
                selected_surface_color_space: Some(AppUiSurfaceColorSpaceDiagnostic::Srgb),
                selected_surface_encoding: Some(AppUiSurfaceEncodingDiagnostic::Srgb),
                surface_hdr_mode: Some(AppUiSurfaceHdrMode::SdrOnly),
                desired_surface_format: None,
                desired_surface_color_space: Some(AppUiSurfaceColorSpaceDiagnostic::DisplayP3,),
                desired_surface_encoding: Some(AppUiSurfaceEncodingDiagnostic::Srgb),
                desired_surface_hdr_mode: Some(AppUiSurfaceHdrMode::SdrOnly),
                payload_blocker: None,
                supported_surface_color_space_count: Some(2),
                target_surface_color_space_supported: Some(true),
            }),
            health: AppUiViewerGpuOutputHealthSummary {
                status: AppUiViewerGpuOutputHealthStatus::Blocked,
                display_boundary_ready: false,
                presentation_ready: true,
                ..AppUiViewerGpuOutputHealthSummary::default()
            },
            health_counts: AppUiViewerGpuOutputHealthCounts {
                blocked: 2,
                ..AppUiViewerGpuOutputHealthCounts::default()
            },
            last_outcome: Some(AppUiViewerGpuOutputOutcome::DisplayContractBlocked),
            ..AppUiViewerGpuOutputDiagnostics::default()
        }
    );
}

#[test]
fn viewer_gpu_output_telemetry_records_display_presentation_readiness() {
    let mut telemetry = AppUiViewerGpuOutputTelemetry::default();
    let readiness = AppUiDisplayPresentationReadinessDiagnostics {
        status: AppUiDisplayPresentationReadinessStatus::ReconfigurationRequired,
        output_color_space: ColorSpace::DisplayP3,
        current_surface_format: AppUiSurfaceFormatDiagnostic::Bgra8UnormSrgb,
        current_surface_color_space: AppUiSurfaceColorSpaceDiagnostic::Srgb,
        current_surface_encoding: AppUiSurfaceEncodingDiagnostic::Srgb,
        current_surface_hdr_mode: AppUiSurfaceHdrMode::SdrOnly,
        desired_surface_format: Some(AppUiSurfaceFormatDiagnostic::Bgra8UnormSrgb),
        desired_surface_color_space: Some(AppUiSurfaceColorSpaceDiagnostic::DisplayP3),
        desired_surface_encoding: Some(AppUiSurfaceEncodingDiagnostic::Srgb),
        desired_surface_hdr_mode: Some(AppUiSurfaceHdrMode::SdrOnly),
        payload_blocker: None,
    };

    telemetry.record_display_presentation_readiness(readiness);

    assert_eq!(
        telemetry.diagnostics(RenderGpuOutputRuntimeDiagnosticsReport::default()),
        AppUiViewerGpuOutputDiagnostics {
            display_presentation_reconfigure_candidates: 1,
            last_display_presentation_readiness: Some(readiness),
            display_issue_summary: Some(AppUiDisplayIssueSummary {
                reason: AppUiDisplayIssueReason::ReconfigurationRequired,
                output_color_space: ColorSpace::DisplayP3,
                preceding_display_contract_refresh: None,
                display_target: None,
                current_surface_format: Some(AppUiSurfaceFormatDiagnostic::Bgra8UnormSrgb),
                current_surface_color_space: Some(AppUiSurfaceColorSpaceDiagnostic::Srgb),
                current_surface_encoding: Some(AppUiSurfaceEncodingDiagnostic::Srgb),
                selected_surface_format: None,
                selected_surface_color_space: None,
                selected_surface_encoding: None,
                surface_hdr_mode: Some(AppUiSurfaceHdrMode::SdrOnly),
                desired_surface_format: Some(AppUiSurfaceFormatDiagnostic::Bgra8UnormSrgb),
                desired_surface_color_space: Some(AppUiSurfaceColorSpaceDiagnostic::DisplayP3,),
                desired_surface_encoding: Some(AppUiSurfaceEncodingDiagnostic::Srgb),
                desired_surface_hdr_mode: Some(AppUiSurfaceHdrMode::SdrOnly),
                payload_blocker: None,
                supported_surface_color_space_count: None,
                target_surface_color_space_supported: Some(true),
            }),
            ..AppUiViewerGpuOutputDiagnostics::default()
        }
    );
}

#[test]
fn viewer_gpu_output_diagnostics_summarize_display_contract_blocker() {
    let mut telemetry = AppUiViewerGpuOutputTelemetry::default();
    telemetry.record_display_contract_blocker(
        &AppUiDisplayBoundaryBlocker::HdrOutputRequiresHdrSurface {
            output_color_space: ColorSpace::Rec2100Pq,
            selected_surface_format: wgpu::TextureFormat::Bgra8UnormSrgb,
            selected_surface_color_space: wgpu::SurfaceColorSpace::Srgb,
            selected_surface_encoding: AppUiSurfaceEncoding::Srgb,
            surface_hdr_mode: AppUiSurfaceHdrMode::SdrOnly,
            supported_surface_color_spaces: vec![
                wgpu::SurfaceColorSpace::Srgb,
                if cfg!(target_os = "macos") {
                    wgpu::SurfaceColorSpace::ExtendedSrgbLinear
                } else {
                    wgpu::SurfaceColorSpace::Bt2100Pq
                },
            ],
        },
    );

    assert_eq!(
        telemetry
            .diagnostics(RenderGpuOutputRuntimeDiagnosticsReport::default())
            .display_issue_summary,
        Some(AppUiDisplayIssueSummary {
            reason: AppUiDisplayIssueReason::HdrOutputRequiresHdrSurface,
            output_color_space: ColorSpace::Rec2100Pq,
            preceding_display_contract_refresh: None,
            display_target: None,
            current_surface_format: None,
            current_surface_color_space: None,
            current_surface_encoding: None,
            selected_surface_format: Some(AppUiSurfaceFormatDiagnostic::Bgra8UnormSrgb),
            selected_surface_color_space: Some(AppUiSurfaceColorSpaceDiagnostic::Srgb),
            selected_surface_encoding: Some(AppUiSurfaceEncodingDiagnostic::Srgb),
            surface_hdr_mode: Some(AppUiSurfaceHdrMode::SdrOnly),
            desired_surface_format: None,
            desired_surface_color_space: Some(if cfg!(target_os = "macos") {
                AppUiSurfaceColorSpaceDiagnostic::ExtendedSrgbLinear
            } else {
                AppUiSurfaceColorSpaceDiagnostic::Bt2100Pq
            }),
            desired_surface_encoding: Some(if cfg!(target_os = "macos") {
                AppUiSurfaceEncodingDiagnostic::ExtendedLinear
            } else {
                AppUiSurfaceEncodingDiagnostic::Pq
            }),
            desired_surface_hdr_mode: Some(AppUiSurfaceHdrMode::HdrPq),
            payload_blocker: None,
            supported_surface_color_space_count: Some(2),
            target_surface_color_space_supported: Some(true),
        })
    );
}

#[test]
fn viewer_gpu_output_diagnostics_summarize_reconfiguration_required() {
    let mut telemetry = AppUiViewerGpuOutputTelemetry::default();
    let readiness = AppUiDisplayPresentationReadinessDiagnostics {
        status: AppUiDisplayPresentationReadinessStatus::ReconfigurationRequired,
        output_color_space: ColorSpace::DisplayP3,
        current_surface_format: AppUiSurfaceFormatDiagnostic::Bgra8UnormSrgb,
        current_surface_color_space: AppUiSurfaceColorSpaceDiagnostic::Srgb,
        current_surface_encoding: AppUiSurfaceEncodingDiagnostic::Srgb,
        current_surface_hdr_mode: AppUiSurfaceHdrMode::SdrOnly,
        desired_surface_format: Some(AppUiSurfaceFormatDiagnostic::Bgra8UnormSrgb),
        desired_surface_color_space: Some(AppUiSurfaceColorSpaceDiagnostic::DisplayP3),
        desired_surface_encoding: Some(AppUiSurfaceEncodingDiagnostic::Srgb),
        desired_surface_hdr_mode: Some(AppUiSurfaceHdrMode::SdrOnly),
        payload_blocker: None,
    };
    telemetry.record_display_presentation_readiness(readiness);

    assert_eq!(
        telemetry
            .diagnostics(RenderGpuOutputRuntimeDiagnosticsReport::default())
            .display_issue_summary,
        Some(AppUiDisplayIssueSummary {
            reason: AppUiDisplayIssueReason::ReconfigurationRequired,
            output_color_space: ColorSpace::DisplayP3,
            preceding_display_contract_refresh: None,
            display_target: None,
            current_surface_format: Some(AppUiSurfaceFormatDiagnostic::Bgra8UnormSrgb),
            current_surface_color_space: Some(AppUiSurfaceColorSpaceDiagnostic::Srgb),
            current_surface_encoding: Some(AppUiSurfaceEncodingDiagnostic::Srgb),
            selected_surface_format: None,
            selected_surface_color_space: None,
            selected_surface_encoding: None,
            surface_hdr_mode: Some(AppUiSurfaceHdrMode::SdrOnly),
            desired_surface_format: Some(AppUiSurfaceFormatDiagnostic::Bgra8UnormSrgb),
            desired_surface_color_space: Some(AppUiSurfaceColorSpaceDiagnostic::DisplayP3),
            desired_surface_encoding: Some(AppUiSurfaceEncodingDiagnostic::Srgb),
            desired_surface_hdr_mode: Some(AppUiSurfaceHdrMode::SdrOnly),
            payload_blocker: None,
            supported_surface_color_space_count: None,
            target_surface_color_space_supported: Some(true),
        })
    );
}

#[test]
fn viewer_gpu_output_diagnostics_attach_display_target_to_issue_summary() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let host = AppUiHost::new(AppState::new());
    let mut telemetry = AppUiViewerGpuOutputTelemetry::default();
    telemetry.record_display_contract_blocker(
        &AppUiDisplayBoundaryBlocker::HdrOutputRequiresHdrSurface {
            output_color_space: ColorSpace::Rec2100Pq,
            selected_surface_format: wgpu::TextureFormat::Bgra8UnormSrgb,
            selected_surface_color_space: wgpu::SurfaceColorSpace::Srgb,
            selected_surface_encoding: AppUiSurfaceEncoding::Srgb,
            surface_hdr_mode: AppUiSurfaceHdrMode::SdrOnly,
            supported_surface_color_spaces: vec![
                wgpu::SurfaceColorSpace::Srgb,
                wgpu::SurfaceColorSpace::Bt2100Pq,
            ],
        },
    );
    let display_target = AppUiDisplayTarget {
        name: Some("Reference Monitor".to_owned()),
        position: (1920, 0),
        physical_size: (3840, 2160),
        native_display_id: None,
        native_display_path_id: None,
        scale_factor_ppm: 1_000_000,
        refresh_rate_millihertz: Some(60_000),
    };

    let diagnostics = viewer_gpu_output_diagnostics(
        &host,
        &telemetry,
        &display_target,
        RenderGpuOutputRuntimeDiagnosticsReport::default(),
        None,
        None,
        None,
        None,
        AppUiFrameMetrics::default(),
    );

    assert_eq!(
        diagnostics.display_issue_summary.expect("display issue summary").display_target,
        Some(display_target)
    );
}

#[test]
fn viewer_gpu_output_diagnostics_preserve_display_contract_refresh_history() {
    let mut telemetry = AppUiViewerGpuOutputTelemetry::default();
    let previous = test_display_output_contract();
    let mut next = previous.clone();
    next.display_target.name = Some("hdr-display".to_owned());
    next.display_target.position = (3840, 0);
    next.surface_color.format = wgpu::TextureFormat::Rgba16Float;
    next.surface_color.color_space = wgpu::SurfaceColorSpace::Bt2100Pq;
    next.surface_color.encoding = AppUiSurfaceEncoding::Pq;
    next.surface_color.hdr_mode = AppUiSurfaceHdrMode::HdrPq;
    next.available_formats.push(wgpu::TextureFormat::Rgba16Float);
    next.format_color_spaces.push(AppUiSurfaceFormatColorSpaces {
        format: wgpu::TextureFormat::Rgba16Float,
        srgb: false,
        extended_srgb_linear: false,
        display_p3: false,
        bt2100_pq: true,
        bt2100_hlg: false,
        extended_srgb: false,
        extended_display_p3: false,
    });
    next.present_modes.push(wgpu::PresentMode::Immediate);
    next.alpha_modes.push(wgpu::CompositeAlphaMode::Opaque);

    telemetry.record_display_contract_refresh(
        DisplayOutputContractRefreshReason::WindowMoved,
        &previous,
        &next,
        true,
    );

    let diagnostics = telemetry.diagnostics(RenderGpuOutputRuntimeDiagnosticsReport::default());

    assert_eq!(diagnostics.display_contract_refreshes, 1);
    assert_eq!(diagnostics.recent_display_contract_refreshes.len(), 1);
    assert_eq!(
        diagnostics.last_display_contract_refresh,
        Some(AppUiDisplayContractRefreshEvent {
            reason: AppUiDisplayContractRefreshReasonDiagnostic::WindowMoved,
            previous: AppUiDisplayOutputContractSnapshot::from_contract(&previous),
            next: AppUiDisplayOutputContractSnapshot::from_contract(&next),
            renderer_rebuilt: true,
            display_target_changed: true,
            surface_format_changed: true,
            surface_color_space_changed: true,
            surface_hdr_mode_changed: true,
            display_tone_map_headroom_changed: false,
            available_surface_formats_changed: true,
            format_color_spaces_changed: true,
            present_modes_changed: true,
            alpha_modes_changed: true,
        })
    );
}

#[test]
fn display_policy_changed_refresh_reason_has_diagnostic_code() {
    assert_eq!(
        AppUiDisplayContractRefreshReasonDiagnostic::from_reason(
            DisplayOutputContractRefreshReason::DisplayPolicyChanged
        ),
        AppUiDisplayContractRefreshReasonDiagnostic::DisplayPolicyChanged
    );
}

#[test]
fn viewer_gpu_output_diagnostics_correlate_issue_with_latest_refresh() {
    let mut telemetry = AppUiViewerGpuOutputTelemetry::default();
    let previous = test_display_output_contract();
    let mut next = previous.clone();
    next.display_target.position = (3840, 0);
    telemetry.record_display_contract_refresh(
        DisplayOutputContractRefreshReason::WindowMoved,
        &previous,
        &next,
        false,
    );
    telemetry.record_display_contract_blocker(
        &AppUiDisplayBoundaryBlocker::HdrOutputRequiresHdrSurface {
            output_color_space: ColorSpace::Rec2100Pq,
            selected_surface_format: wgpu::TextureFormat::Bgra8UnormSrgb,
            selected_surface_color_space: wgpu::SurfaceColorSpace::Srgb,
            selected_surface_encoding: AppUiSurfaceEncoding::Srgb,
            surface_hdr_mode: AppUiSurfaceHdrMode::SdrOnly,
            supported_surface_color_spaces: vec![wgpu::SurfaceColorSpace::Srgb],
        },
    );

    let diagnostics = telemetry.diagnostics(RenderGpuOutputRuntimeDiagnosticsReport::default());

    assert_eq!(
        diagnostics
            .display_issue_summary
            .expect("display issue summary")
            .preceding_display_contract_refresh
            .expect("preceding refresh")
            .reason,
        AppUiDisplayContractRefreshReasonDiagnostic::WindowMoved
    );
}

#[test]
fn viewer_gpu_output_telemetry_accumulates_recorded_stage_diagnostics() {
    let mut telemetry = AppUiViewerGpuOutputTelemetry::default();
    let first = RenderColorStageDiagnostics {
        total_stages: 2,
        upload_stages: 1,
        gpu_color_stages: 1,
        stage_pixels: 20,
        ..RenderColorStageDiagnostics::default()
    };
    let second = RenderColorStageDiagnostics {
        total_stages: 3,
        upload_stages: 1,
        gpu_color_stages: 1,
        readback_stages: 1,
        gpu_blockers: 1,
        gpu_blocker_breakdown: mondrian_renderer::color::RenderColorStageGpuBlockerBreakdown {
            render_pipeline_not_prepared: 1,
            ..mondrian_renderer::color::RenderColorStageGpuBlockerBreakdown::default()
        },
        stage_pixels: 30,
        ..RenderColorStageDiagnostics::default()
    };

    telemetry.record_registered_frame(first);
    telemetry.record_rejected_external_frame(second);

    assert_eq!(telemetry.registered_frames, 1);
    assert_eq!(telemetry.rejected_external_frames, 1);
    assert_eq!(
        telemetry.last_outcome,
        Some(AppUiViewerGpuOutputOutcome::ExternalFrameRejected)
    );
    assert_eq!(
        telemetry.accumulated_stage_diagnostics,
        RenderColorStageDiagnostics {
            total_stages: 5,
            upload_stages: 2,
            gpu_color_stages: 2,
            readback_stages: 1,
            gpu_blockers: 1,
            gpu_blocker_breakdown: mondrian_renderer::color::RenderColorStageGpuBlockerBreakdown {
                render_pipeline_not_prepared: 1,
                ..mondrian_renderer::color::RenderColorStageGpuBlockerBreakdown::default()
            },
            stage_pixels: 50,
            ..RenderColorStageDiagnostics::default()
        }
    );
    assert_eq!(
        telemetry.diagnostics(RenderGpuOutputRuntimeDiagnosticsReport::default()),
        AppUiViewerGpuOutputDiagnostics {
            registered_frames: 1,
            rejected_external_frames: 1,
            accumulated_stage_report: RenderGpuOutputStageDiagnosticsReport {
                total_stages: 5,
                upload_stages: 2,
                gpu_color_stages: 2,
                readback_stages: 1,
                gpu_blockers: 1,
                gpu_blocker_breakdown:
                    mondrian_renderer::color::RenderColorStageGpuBlockerBreakdown {
                        render_pipeline_not_prepared: 1,
                        ..mondrian_renderer::color::RenderColorStageGpuBlockerBreakdown::default()
                    },
                stage_pixels: 50,
            },
            last_stage_report: Some(RenderGpuOutputStageDiagnosticsReport {
                total_stages: 3,
                upload_stages: 1,
                gpu_color_stages: 1,
                readback_stages: 1,
                gpu_blockers: 1,
                gpu_blocker_breakdown:
                    mondrian_renderer::color::RenderColorStageGpuBlockerBreakdown {
                        render_pipeline_not_prepared: 1,
                        ..mondrian_renderer::color::RenderColorStageGpuBlockerBreakdown::default()
                    },
                stage_pixels: 30,
            }),
            stage_total_stages: 5,
            stage_upload_stages: 2,
            stage_gpu_color_stages: 2,
            stage_readback_stages: 1,
            stage_gpu_blockers: 1,
            stage_gpu_render_pipeline_blockers: 1,
            stage_pixels: 50,
            health: AppUiViewerGpuOutputHealthSummary {
                status: AppUiViewerGpuOutputHealthStatus::Rejected,
                display_boundary_ready: true,
                presentation_ready: true,
                output_texture_available: true,
                ..AppUiViewerGpuOutputHealthSummary::default()
            },
            health_counts: AppUiViewerGpuOutputHealthCounts {
                rejected: 1,
                ready: 1,
                ..AppUiViewerGpuOutputHealthCounts::default()
            },
            last_outcome: Some(AppUiViewerGpuOutputOutcome::ExternalFrameRejected),
            ..AppUiViewerGpuOutputDiagnostics::default()
        }
    );
}

#[test]
fn viewer_gpu_output_diagnostics_include_spatial_runtime_evidence() {
    let mut telemetry = AppUiViewerGpuOutputTelemetry::default();
    let spatial = mondrian_renderer::GpuViewerSpatialRuntimeDiagnostics {
        pipeline_builds: 1,
        records: 2,
        passthrough_frames: 0,
        prefilter_passes: 3,
        lanczos_passes: 4,
        output_pixels: 5,
    };
    telemetry.record_spatial_runtime(spatial);

    let diagnostics = telemetry.diagnostics(RenderGpuOutputRuntimeDiagnosticsReport::default());
    assert_eq!(diagnostics.spatial_runtime, Some(spatial));
    assert!(serde_json::to_string(&diagnostics)
        .expect("serialize Viewer diagnostics")
        .contains("\"spatial_runtime\""));

    telemetry.record_invocation();
    assert!(telemetry
        .diagnostics(RenderGpuOutputRuntimeDiagnosticsReport::default())
        .spatial_runtime
        .is_none());
}

#[test]
fn successful_viewer_gpu_fallback_evidence_does_not_replace_the_completed_frame() {
    let reasons = vec!["native import used the admitted CPU working source".to_owned()];
    let mut diagnostics = Vec::new();

    report_successful_viewer_gpu_fallbacks(&reasons, |reason| {
        diagnostics.push(reason.to_owned());
    });

    assert_eq!(diagnostics, reasons);
}

#[test]
fn viewer_gpu_output_diagnostics_include_uniform_arena_evidence() {
    let mut telemetry = AppUiViewerGpuOutputTelemetry::default();
    let arena = mondrian_renderer::GpuCompositorUniformArenaDiagnostics {
        buffer_creations: 1,
        uniform_writes: 7,
        high_watermark_slots: 3,
        high_watermark_pages: 1,
        frame_resets: 2,
    };
    telemetry.record_compositor_uniform_arena(arena);

    let diagnostics = telemetry.diagnostics(RenderGpuOutputRuntimeDiagnosticsReport::default());
    assert_eq!(diagnostics.compositor_uniform_arena, Some(arena));
    assert!(serde_json::to_string(&diagnostics)
        .expect("serialize Viewer diagnostics")
        .contains("\"compositor_uniform_arena\""));

    telemetry.record_invocation();
    assert!(telemetry
        .diagnostics(RenderGpuOutputRuntimeDiagnosticsReport::default())
        .compositor_uniform_arena
        .is_none());
}

#[test]
fn viewer_gpu_output_diagnostics_include_creative_lut_residency_evidence() {
    let mut telemetry = AppUiViewerGpuOutputTelemetry::default();
    let creative_luts = mondrian_renderer::GpuCreativeLutCacheDiagnostics {
        cache_hits: 5,
        cache_misses: 2,
        texture_uploads: 2,
        evictions: 1,
        oversized_bypasses: 1,
        resident_entries: 1,
        resident_texture_bytes: 32_768,
    };
    telemetry.record_compositor_creative_luts(creative_luts);

    let diagnostics = telemetry.diagnostics(RenderGpuOutputRuntimeDiagnosticsReport::default());
    assert_eq!(diagnostics.compositor_creative_luts, Some(creative_luts));
    assert!(serde_json::to_string(&diagnostics)
        .expect("serialize Viewer diagnostics")
        .contains("\"compositor_creative_luts\""));

    telemetry.record_invocation();
    assert!(telemetry
        .diagnostics(RenderGpuOutputRuntimeDiagnosticsReport::default())
        .compositor_creative_luts
        .is_none());
}

#[test]
fn viewer_gpu_output_telemetry_records_prepare_duration() {
    let mut telemetry = AppUiViewerGpuOutputTelemetry::default();

    telemetry.record_prepare_duration(Duration::from_micros(400));
    telemetry.record_prepare_duration(Duration::from_micros(900));

    let diagnostics = telemetry.diagnostics(RenderGpuOutputRuntimeDiagnosticsReport::default());
    assert_eq!(diagnostics.prepare_attempts_timed, 2);
    assert_eq!(diagnostics.accumulated_prepare_duration_us, 1_300);
    assert_eq!(diagnostics.max_prepare_duration_us, 900);
    assert_eq!(diagnostics.last_prepare_duration_us, Some(900));
}

#[test]
fn preview_gpu_composite_residency_reports_gpu_ocio_input_for_media_layers() {
    let residency = preview_gpu_composite_frame_residency(
        ViewerGpuExecutionResidency {
            media_layers: 2,
            gpu_input_layers: 2,
            ..ViewerGpuExecutionResidency::default()
        },
        native_import_support_unavailable(),
    );

    assert_eq!(
        residency.decode_residency,
        AppUiViewerGpuOutputDecodeResidency::CpuDecodedRgba
    );
    assert_eq!(
        residency.working_residency,
        AppUiViewerGpuOutputWorkingResidency::GpuWorkingCompositeExecuted
    );
    assert_eq!(
        residency.input_transform_path,
        AppUiViewerGpuOutputInputTransformPath::GpuOcio
    );
    assert!(!residency.zero_copy);
    assert!(residency.low_copy);
    assert_eq!(residency.upload_count, 2);
    assert!(residency.reason.contains("GPU OCIO input"));
    let native_video_import = residency
        .native_video_import
        .expect("media path reports native import readiness");
    assert_eq!(
        native_video_import.status,
        crate::app::native_video_import::NativeVideoImportReadinessStatus::CpuDecodedMedia
    );
    assert!(!native_video_import.zero_copy_ready);
}

#[test]
fn preview_gpu_composite_residency_preserves_native_decoder_facts() {
    let residency = preview_gpu_composite_frame_residency(
        ViewerGpuExecutionResidency {
            media_layers: 1,
            native_decoder_gpu_layers: 1,
            gpu_input_layers: 1,
            native_video_import: Some(ViewerGpuNativeVideoFacts {
                decoder_residency: DecodedFrameResidency::GpuTexture,
                decoder_handle_kind: Some(DecodedGpuFrameHandleKind::D3D11Texture2D),
                source_texture_format: Some(GpuNativeDecodedFrameTextureFormat::Nv12),
                source_video_sampling: Some(native_video_sampling()),
            }),
            ..ViewerGpuExecutionResidency::default()
        },
        native_import_support_unavailable(),
    );

    assert_eq!(
        residency.decode_residency,
        AppUiViewerGpuOutputDecodeResidency::NativeGpuDecoded
    );
    assert!(!residency.zero_copy);
    assert!(residency.low_copy);
    assert!(residency.reason.contains("Native decoded media"));
    let native_video_import = residency
        .native_video_import
        .expect("native decoded media reports import readiness");
    assert!(native_video_import.decoder_gpu_resident);
    assert_eq!(
        native_video_import.decoder_handle_kind.as_deref(),
        Some("D3D11Texture2D")
    );
    assert_ne!(
        native_video_import.status,
        crate::app::native_video_import::NativeVideoImportReadinessStatus::CpuDecodedMedia
    );
}

#[test]
fn preview_gpu_composite_residency_does_not_invent_a_native_copy_mode() {
    let residency = preview_gpu_composite_frame_residency(
        ViewerGpuExecutionResidency {
            media_layers: 1,
            native_decoder_gpu_layers: 1,
            native_video_import: Some(ViewerGpuNativeVideoFacts {
                decoder_residency: DecodedFrameResidency::GpuTexture,
                decoder_handle_kind: Some(DecodedGpuFrameHandleKind::D3D11Texture2D),
                source_texture_format: Some(GpuNativeDecodedFrameTextureFormat::Nv12),
                source_video_sampling: Some(native_video_sampling()),
            }),
            ..ViewerGpuExecutionResidency::default()
        },
        native_import_support_unavailable(),
    );

    assert_eq!(
        residency.decode_residency,
        AppUiViewerGpuOutputDecodeResidency::NativeGpuDecoded
    );
    assert_eq!(
        residency.input_transform_path,
        AppUiViewerGpuOutputInputTransformPath::GpuNativeVideoImport
    );
    assert_eq!(residency.upload_count, 0);
    assert!(!residency.zero_copy);
    assert!(!residency.low_copy);
    assert_eq!(residency.native_bridge_copy_count, 0);
    let native_video_import = residency
        .native_video_import
        .expect("native decoded media reports import readiness");
    assert!(native_video_import.decoder_gpu_resident);
    assert_ne!(
        native_video_import.status,
        crate::app::native_video_import::NativeVideoImportReadinessStatus::CpuDecodedMedia
    );
}

#[test]
fn preview_gpu_composite_residency_treats_cpu_transfer_as_cpu_decoded() {
    let residency = preview_gpu_composite_frame_residency(
        ViewerGpuExecutionResidency {
            media_layers: 1,
            gpu_input_layers: 1,
            native_video_import: Some(ViewerGpuNativeVideoFacts {
                decoder_residency: DecodedFrameResidency::CpuRgba,
                decoder_handle_kind: Some(DecodedGpuFrameHandleKind::D3D11Texture2D),
                source_texture_format: Some(GpuNativeDecodedFrameTextureFormat::Nv12),
                source_video_sampling: Some(native_video_sampling()),
            }),
            ..ViewerGpuExecutionResidency::default()
        },
        GpuNativeDecodedFrameImportSupport::ready_zero_copy(
            vec![DecodedGpuFrameHandleKind::D3D11Texture2D],
            vec![GpuNativeDecodedFrameTextureFormat::Nv12],
        ),
    );

    assert_eq!(
        residency.decode_residency,
        AppUiViewerGpuOutputDecodeResidency::CpuDecodedRgba
    );
    assert!(!residency.zero_copy);
    let native_video_import = residency
        .native_video_import
        .expect("media path reports native import readiness");
    assert_eq!(
        native_video_import.status,
        crate::app::native_video_import::NativeVideoImportReadinessStatus::CpuDecodedMedia
    );
    assert!(!native_video_import.decoder_gpu_resident);
    assert!(!native_video_import.zero_copy_ready);
}

#[test]
fn preview_gpu_composite_residency_reports_mixed_gpu_input_fallback() {
    let residency = preview_gpu_composite_frame_residency(
        ViewerGpuExecutionResidency {
            media_layers: 2,
            gpu_input_layers: 1,
            cpu_upload_layers: 1,
            gpu_input_failures: 1,
            ..ViewerGpuExecutionResidency::default()
        },
        native_import_support_unavailable(),
    );

    assert_eq!(
        residency.input_transform_path,
        AppUiViewerGpuOutputInputTransformPath::MixedCpuOcioAndGpuOcio
    );
    assert_eq!(residency.upload_count, 2);
    assert!(residency.reason.contains("succeeded for 1 media layer"));
    assert!(residency.reason.contains("1 GPU input failure"));
}

#[test]
fn preview_gpu_composite_residency_omits_native_video_report_for_procedural_layers() {
    let residency = preview_gpu_composite_frame_residency(
        ViewerGpuExecutionResidency {
            procedural_layers: 1,
            ..ViewerGpuExecutionResidency::default()
        },
        native_import_support_unavailable(),
    );

    assert_eq!(
        residency.decode_residency,
        AppUiViewerGpuOutputDecodeResidency::ProceduralGpuNative
    );
    assert!(residency.native_video_import.is_none());
}

#[test]
fn viewer_gpu_output_health_reports_ready_registered_native_boundary() {
    let mut telemetry = AppUiViewerGpuOutputTelemetry::default();
    telemetry.record_invocation();
    telemetry.record_display_presentation_readiness(AppUiDisplayPresentationReadinessDiagnostics {
        status: AppUiDisplayPresentationReadinessStatus::Current,
        output_color_space: ColorSpace::Srgb,
        current_surface_format: AppUiSurfaceFormatDiagnostic::Bgra8UnormSrgb,
        current_surface_color_space: AppUiSurfaceColorSpaceDiagnostic::Srgb,
        current_surface_encoding: AppUiSurfaceEncodingDiagnostic::Srgb,
        current_surface_hdr_mode: AppUiSurfaceHdrMode::SdrOnly,
        desired_surface_format: None,
        desired_surface_color_space: None,
        desired_surface_encoding: None,
        desired_surface_hdr_mode: None,
        payload_blocker: None,
    });
    telemetry.record_registered_frame(RenderColorStageDiagnostics {
        total_stages: 2,
        upload_stages: 1,
        gpu_color_stages: 1,
        stage_pixels: 20,
        ..RenderColorStageDiagnostics::default()
    });

    assert_eq!(
        telemetry.diagnostics(RenderGpuOutputRuntimeDiagnosticsReport::default()).health,
        AppUiViewerGpuOutputHealthSummary {
            status: AppUiViewerGpuOutputHealthStatus::Ready,
            viewer_output_ready: true,
            native_gpu_boundary_ready: true,
            display_boundary_ready: true,
            presentation_ready: true,
            stage_sequence_ready: true,
            no_gpu_blockers: true,
            output_texture_available: true,
            external_texture_registered: true,
        }
    );
    assert_eq!(
        telemetry
            .diagnostics(RenderGpuOutputRuntimeDiagnosticsReport::default())
            .health_counts,
        AppUiViewerGpuOutputHealthCounts {
            ready: 1,
            ..AppUiViewerGpuOutputHealthCounts::default()
        }
    );
}

#[test]
fn viewer_gpu_output_health_reports_degraded_registered_presentation() {
    let mut telemetry = AppUiViewerGpuOutputTelemetry::default();
    telemetry.record_invocation();
    let readiness = AppUiDisplayPresentationReadinessDiagnostics {
        status: AppUiDisplayPresentationReadinessStatus::ReconfigurationRequired,
        output_color_space: ColorSpace::DisplayP3,
        current_surface_format: AppUiSurfaceFormatDiagnostic::Bgra8UnormSrgb,
        current_surface_color_space: AppUiSurfaceColorSpaceDiagnostic::Srgb,
        current_surface_encoding: AppUiSurfaceEncodingDiagnostic::Srgb,
        current_surface_hdr_mode: AppUiSurfaceHdrMode::SdrOnly,
        desired_surface_format: Some(AppUiSurfaceFormatDiagnostic::Bgra8UnormSrgb),
        desired_surface_color_space: Some(AppUiSurfaceColorSpaceDiagnostic::DisplayP3),
        desired_surface_encoding: Some(AppUiSurfaceEncodingDiagnostic::Srgb),
        desired_surface_hdr_mode: Some(AppUiSurfaceHdrMode::SdrOnly),
        payload_blocker: None,
    };
    telemetry.record_display_presentation_readiness(readiness);
    telemetry.record_registered_frame(RenderColorStageDiagnostics {
        total_stages: 2,
        upload_stages: 1,
        gpu_color_stages: 1,
        stage_pixels: 20,
        ..RenderColorStageDiagnostics::default()
    });

    assert_eq!(
        telemetry.diagnostics(RenderGpuOutputRuntimeDiagnosticsReport::default()).health,
        AppUiViewerGpuOutputHealthSummary {
            status: AppUiViewerGpuOutputHealthStatus::Degraded,
            viewer_output_ready: false,
            native_gpu_boundary_ready: true,
            display_boundary_ready: true,
            presentation_ready: false,
            stage_sequence_ready: true,
            no_gpu_blockers: true,
            output_texture_available: true,
            external_texture_registered: true,
        }
    );
    assert_eq!(
        telemetry
            .diagnostics(RenderGpuOutputRuntimeDiagnosticsReport::default())
            .health_counts,
        AppUiViewerGpuOutputHealthCounts {
            degraded: 1,
            ..AppUiViewerGpuOutputHealthCounts::default()
        }
    );
}

#[test]
fn viewer_gpu_output_health_resets_last_stage_on_new_invocation() {
    let mut telemetry = AppUiViewerGpuOutputTelemetry::default();
    telemetry.record_invocation();
    telemetry.record_registered_frame(RenderColorStageDiagnostics {
        total_stages: 2,
        upload_stages: 1,
        gpu_color_stages: 1,
        stage_pixels: 20,
        ..RenderColorStageDiagnostics::default()
    });
    telemetry.record_invocation();
    telemetry.record_loading_skip();

    assert_eq!(
        telemetry.diagnostics(RenderGpuOutputRuntimeDiagnosticsReport::default()).health,
        AppUiViewerGpuOutputHealthSummary {
            status: AppUiViewerGpuOutputHealthStatus::Waiting,
            display_boundary_ready: true,
            presentation_ready: true,
            ..AppUiViewerGpuOutputHealthSummary::default()
        }
    );
}

#[test]
fn viewer_health_stream_replays_redraws_and_retains_failed_observations() {
    use crate::app::viewer_gpu_output_health::{evaluate_jsonl, ViewerGpuOutputBudget};
    let root = tempfile::tempdir().expect("stream directory");
    let mut stream = ViewerGpuOutputDiagnosticStream {
        path: root.path().join("health.jsonl"),
        counts: AppUiViewerGpuOutputHealthCounts::default(),
    };
    for status in [
        AppUiViewerGpuOutputHealthStatus::NoInvocation,
        AppUiViewerGpuOutputHealthStatus::Waiting,
        AppUiViewerGpuOutputHealthStatus::Blocked,
        AppUiViewerGpuOutputHealthStatus::Failed,
        AppUiViewerGpuOutputHealthStatus::Ready,
        AppUiViewerGpuOutputHealthStatus::Ready,
    ] {
        let diagnostics = AppUiViewerGpuOutputDiagnostics {
            health: AppUiViewerGpuOutputHealthSummary { status, ..Default::default() },
            health_counts: AppUiViewerGpuOutputHealthCounts { ready: 1, ..Default::default() },
            ..Default::default()
        };
        stream.write(&diagnostics).expect("publish observation");
    }
    let contents = std::fs::read_to_string(&stream.path).expect("stream");
    let summary = evaluate_jsonl(&contents, &ViewerGpuOutputBudget::default()).expect("replay");
    assert!(summary.reported_counts_match_replay);
    assert_eq!(summary.counts, stream.counts);
    assert_eq!(summary.counts.ready, 2);
    assert_eq!(summary.counts.blocked, 1);
    assert_eq!(summary.counts.failed, 1);
    assert!(!summary.passed);
    let records = contents
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("record"));
    for record in records {
        assert_eq!(record["outcome_counts"]["ready"], 1);
    }
}

#[test]
fn viewer_health_stream_lost_write_remains_a_replay_failure() {
    use crate::app::viewer_gpu_output_health::{evaluate_jsonl, ViewerGpuOutputBudget};
    let root = tempfile::tempdir().expect("stream directory");
    let parent = root.path().join("blocked-parent");
    std::fs::write(&parent, b"not a directory").expect("block writer");
    let mut stream = ViewerGpuOutputDiagnosticStream {
        path: parent.join("health.jsonl"),
        counts: AppUiViewerGpuOutputHealthCounts::default(),
    };
    let diagnostics = AppUiViewerGpuOutputDiagnostics::default();
    assert!(stream.write(&diagnostics).is_err());
    std::fs::remove_file(&parent).expect("release test-owned blocker");
    stream.write(&diagnostics).expect("publish later observation");
    let contents = std::fs::read_to_string(&stream.path).expect("stream");
    let summary = evaluate_jsonl(&contents, &ViewerGpuOutputBudget::default()).expect("replay");
    assert!(!summary.reported_counts_match_replay);
    assert_eq!(summary.count_mismatches.len(), 1);
    assert!(summary
        .failures
        .iter()
        .any(|failure| failure.metric == "health_counts_match_replay"));
}

#[test]
fn viewer_gpu_output_diagnostics_jsonl_includes_health_summary() {
    let mut telemetry = AppUiViewerGpuOutputTelemetry::default();
    let previous_contract = test_display_output_contract();
    let mut next_contract = previous_contract.clone();
    next_contract.display_target.position = (3840, 0);
    telemetry.record_display_contract_refresh(
        DisplayOutputContractRefreshReason::WindowMoved,
        &previous_contract,
        &next_contract,
        false,
    );
    telemetry.record_invocation();
    telemetry.record_display_presentation_readiness(AppUiDisplayPresentationReadinessDiagnostics {
        status: AppUiDisplayPresentationReadinessStatus::Current,
        output_color_space: ColorSpace::Srgb,
        current_surface_format: AppUiSurfaceFormatDiagnostic::Bgra8UnormSrgb,
        current_surface_color_space: AppUiSurfaceColorSpaceDiagnostic::Srgb,
        current_surface_encoding: AppUiSurfaceEncodingDiagnostic::Srgb,
        current_surface_hdr_mode: AppUiSurfaceHdrMode::SdrOnly,
        desired_surface_format: None,
        desired_surface_color_space: None,
        desired_surface_encoding: None,
        desired_surface_hdr_mode: None,
        payload_blocker: None,
    });
    telemetry.record_registered_frame(RenderColorStageDiagnostics {
        total_stages: 2,
        upload_stages: 1,
        gpu_color_stages: 1,
        stage_pixels: 20,
        ..RenderColorStageDiagnostics::default()
    });
    telemetry.record_prepare_duration(Duration::from_micros(1_234));
    telemetry.last_frame_context = Some(AppUiViewerGpuOutputFrameContext {
        sequence_id: "sequence-for-jsonl".to_owned(),
        frame: 42,
        width: 1920,
        height: 1080,
        external_texture_key: "app-ui.viewer.gpu:sequence-for-jsonl:1920x1080:feed".to_owned(),
        output_target: AppUiViewerGpuOutputTarget::Display,
        output_color_space: ColorSpace::Srgb,
        monitor_color_space: ColorSpace::Srgb,
        tone_map: false,
        preview_candidate_id: Some(2),
        preview_candidate_state: AppUiViewerGpuOutputPreviewCandidateState::Ready,
        display_view: Some(AppUiViewerGpuOutputDisplayView {
            display: "sRGB Display".to_owned(),
            view: "Standard".to_owned(),
        }),
        frame_residency: AppUiViewerGpuOutputFrameResidency {
            decode_residency: AppUiViewerGpuOutputDecodeResidency::CpuDecodedRgba,
            working_residency: AppUiViewerGpuOutputWorkingResidency::GpuWorkingCompositeExecuted,
            input_transform_path: AppUiViewerGpuOutputInputTransformPath::CpuOcio,
            execution_observed: true,
            zero_copy: false,
            low_copy: true,
            upload_count: 1,
            native_bridge_copy_count: 0,
            readback_count: 0,
            reason: "test residency".to_owned(),
            native_video_import: None,
        },
    });
    let mut diagnostics = telemetry.diagnostics(RenderGpuOutputRuntimeDiagnosticsReport::default());
    diagnostics.qualification_run_id = Some("qualification-run".to_owned());
    diagnostics.process_instance_id = Some("process-instance".to_owned());
    diagnostics.process_id = Some(42);
    diagnostics.qualification_record_sequence = Some(7);
    diagnostics.runtime_image_sha256 = Some("a".repeat(64));
    diagnostics.renderer_adapter = Some(AppUiRendererAdapterDiagnostics {
        name: "Qualification GPU".to_owned(),
        vendor_id: "10de".to_owned(),
        device_id: "2684".to_owned(),
        device_type: "DiscreteGpu".to_owned(),
        driver: "qualified-driver".to_owned(),
        driver_info: "qualified-driver-info".to_owned(),
        backend: "Dx12".to_owned(),
    });
    let display_output_contract =
        mondrian_core::display_probe::FakeDisplayProbe::sdr_pass().snapshot;
    diagnostics.display_snapshot = Some(DisplaySnapshotDiagnostics::from_snapshot(
        &display_output_contract,
    ));
    diagnostics.display_output_contract = Some(display_output_contract);
    diagnostics.display_calibration_identity_sha256 = Some("b".repeat(64));
    diagnostics.display_calibration_rendering_intent =
        Some(mondrian_core::IccRenderingIntent::RelativeColorimetric);
    diagnostics.last_color_rejection = Some(PreviewColorRejection {
        asset_id: mondrian_core::types::AssetId::new(),
        path: PathBuf::from("E:/media/missing-color-tags.mov"),
        missing_metadata_policy:
            mondrian_timeline::sequence::MissingColorMetadataPolicy::RejectMedia,
        source: mondrian_timeline::sequence::InputColorResolutionSource::MissingPolicyRejectMedia,
        override_color_space: None,
        executable_color_space: None,
        working_color_space: WorkingColorSpace::LinearRec2020,
        diagnostic_summary: "source=MissingMetadata,warnings=missing_cicp".to_string(),
        diagnostic_issue_summary: mondrian_media::VideoColorDiagnosticIssueSummary {
            executable_color_space: None,
            source: mondrian_media::VideoColorSpaceSource::MissingMetadata,
            method: mondrian_media::VideoColorDetectionMethod::MissingMetadata,
            confidence: mondrian_media::VideoColorInterpretationConfidence::None,
            has_raw_cicp_metadata: false,
            metadata_hint_count: 0,
            evidence_count: 0,
            warning_count: 1,
            multiple_metadata_hints: 0,
            ignored_metadata_hints: 0,
            metadata_hint_overrides_cicp_tags: 0,
            lower_priority_metadata_hints: 0,
            ignored_lower_priority_metadata_hints: 0,
            partial_cicp_tags: 0,
            missing_cicp_tags: 1,
            unsupported_cicp_tags: 0,
            decoder_unavailable: 0,
            hdr_side_data_count: 0,
            has_mastering_display_metadata: false,
            has_content_light_metadata: false,
            has_dynamic_hdr10_plus: false,
            has_dolby_vision_config: false,
            has_icc_profile: false,
            icc_cicp_mismatch: 0,
            icc_profile_unmapped: 0,
            has_user_visible_warnings: true,
        },
    });
    let output_path = std::env::temp_dir().join(format!(
        "mondrian-viewer-gpu-output-diagnostics-{}-{}.jsonl",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after unix epoch")
            .as_nanos()
    ));

    let mut stream = ViewerGpuOutputDiagnosticStream {
        path: output_path.clone(),
        counts: AppUiViewerGpuOutputHealthCounts::default(),
    };
    stream.write(&diagnostics).expect("write viewer GPU output JSONL");
    let contents = std::fs::read_to_string(&output_path).expect("read viewer GPU output JSONL");
    let _ = std::fs::remove_file(&output_path);
    let json: serde_json::Value =
        serde_json::from_str(contents.trim()).expect("parse viewer GPU output JSONL");

    assert_eq!(json["health"]["status"], "Ready");
    assert_eq!(json["health"]["viewer_output_ready"], true);
    assert_eq!(json["health"]["native_gpu_boundary_ready"], true);
    assert_eq!(json["health"]["presentation_ready"], true);
    assert_eq!(json["health_counts"]["ready"], 1);
    assert_eq!(json["health_counts"]["degraded"], 0);
    assert_eq!(json["health_counts"]["failed"], 0);
    assert_eq!(json["qualification_run_id"], "qualification-run");
    assert_eq!(json["process_instance_id"], "process-instance");
    assert_eq!(json["process_id"], 42);
    assert_eq!(json["qualification_record_sequence"], 7);
    assert_eq!(json["runtime_image_sha256"], "a".repeat(64));
    assert_eq!(json["renderer_adapter"]["backend"], "Dx12");
    assert_eq!(
        json["display_snapshot"]["contract_sha256"].as_str().map(str::len),
        Some(64)
    );
    assert_eq!(
        json["display_output_contract"]["surface_color_space"],
        "Srgb"
    );
    assert_eq!(json["display_calibration_identity_sha256"], "b".repeat(64));
    assert_eq!(
        json["display_calibration_rendering_intent"],
        "RelativeColorimetric"
    );
    assert_eq!(json["stage_gpu_color_stages"], 1);
    assert_eq!(json["accumulated_stage_report"]["gpu_color_stages"], 1);
    assert_eq!(json["accumulated_stage_report"]["upload_stages"], 1);
    assert_eq!(json["last_stage_report"]["gpu_color_stages"], 1);
    assert_eq!(json["runtime_report"]["shader_cache_entries"], 0);
    assert_eq!(json["runtime_report"]["backend_object_entries"], 0);
    assert_eq!(json["last_outcome"], "Registered");
    assert_eq!(json["display_contract_refreshes"], 1);
    assert_eq!(json["prepare_attempts_timed"], 1);
    assert_eq!(json["accumulated_prepare_duration_us"], 1234);
    assert_eq!(json["max_prepare_duration_us"], 1234);
    assert_eq!(json["last_prepare_duration_us"], 1234);
    assert_eq!(
        json["recent_display_contract_refreshes"][0]["reason"],
        "WindowMoved"
    );
    assert_eq!(
        json["last_display_contract_refresh"]["display_target_changed"],
        true
    );
    assert_eq!(
        json["last_frame_context"]["sequence_id"],
        "sequence-for-jsonl"
    );
    assert_eq!(json["last_frame_context"]["frame"], 42);
    assert_eq!(json["last_frame_context"]["width"], 1920);
    assert_eq!(json["last_frame_context"]["height"], 1080);
    assert_eq!(json["last_frame_context"]["output_target"], "Display");
    assert_eq!(json["last_frame_context"]["output_color_space"], "Srgb");
    assert_eq!(json["last_frame_context"]["preview_candidate_id"], 2);
    assert_eq!(
        json["last_frame_context"]["preview_candidate_state"],
        "Ready"
    );
    assert_eq!(
        json["last_frame_context"]["display_view"]["view"],
        "Standard"
    );
    assert_eq!(
        json["last_frame_context"]["frame_residency"]["decode_residency"],
        "CpuDecodedRgba"
    );
    assert_eq!(
        json["last_frame_context"]["frame_residency"]["working_residency"],
        "GpuWorkingCompositeExecuted"
    );
    assert_eq!(
        json["last_frame_context"]["frame_residency"]["execution_observed"],
        true
    );
    assert_eq!(
        json["last_frame_context"]["frame_residency"]["input_transform_path"],
        "CpuOcio"
    );
    assert_eq!(
        json["last_frame_context"]["frame_residency"]["zero_copy"],
        false
    );
    assert_eq!(
        json["last_frame_context"]["frame_residency"]["upload_count"],
        1
    );
    assert_eq!(
        json["last_color_rejection"]["diagnostic_issue_summary"]["missing_cicp_tags"],
        1
    );
    assert_eq!(
        json["last_color_rejection"]["missing_metadata_policy"],
        "RejectMedia"
    );
}

#[test]
fn display_output_contract_change_invalidates_gpu_preview_resources() {
    let first = test_display_output_contract();
    let mut second = first.clone();
    second.display_target.position = (3840, 0);

    assert!(display_output_contract_requires_gpu_preview_invalidation(
        &first, &second
    ));
    assert!(!display_output_contract_requires_renderer_rebuild(
        &first, &second
    ));
}

#[test]
fn display_output_contract_surface_format_change_rebuilds_renderer() {
    let first = test_display_output_contract();
    let mut second = first.clone();
    second.surface_color.format = wgpu::TextureFormat::Rgba8UnormSrgb;

    assert!(display_output_contract_requires_gpu_preview_invalidation(
        &first, &second
    ));
    assert!(display_output_contract_requires_renderer_rebuild(
        &first, &second
    ));
}

#[test]
fn icc_device_output_selects_direct_carrier_without_relabelling_p3() {
    use mondrian_core::color_models::DisplayCalibrationPolicy;
    for calibration in [
        DisplayCalibrationPolicy::OsDefault,
        DisplayCalibrationPolicy::IccProfilePath("display.icc".to_owned()),
    ] {
        let intent = app_ui_surface_presentation_intent(ColorSpace::DisplayP3, &calibration);
        assert_eq!(
            app_ui_surface_color_space_for_intent(intent),
            Some(wgpu::SurfaceColorSpace::Srgb)
        );
        assert_eq!(
            app_ui_surface_encoding_for_intent(intent),
            AppUiSurfaceEncoding::Srgb
        );
    }
    let contract = test_display_output_contract();
    let readiness = contract.presentation_readiness_for_intent(
        ColorSpace::DisplayP3,
        AppUiSurfacePresentationIntent::SdrSrgb,
    );
    assert_eq!(
        readiness.status,
        AppUiDisplayPresentationReadinessStatus::Current
    );
    assert_eq!(readiness.output_color_space, ColorSpace::DisplayP3);
    assert!(contract
        .boundary_blocker_for_intent(
            ColorSpace::DisplayP3,
            AppUiSurfacePresentationIntent::SdrSrgb,
        )
        .is_none());
    let uncalibrated = app_ui_surface_presentation_intent(
        ColorSpace::DisplayP3,
        &DisplayCalibrationPolicy::Disabled,
    );
    assert_eq!(
        app_ui_surface_color_space_for_intent(uncalibrated),
        Some(wgpu::SurfaceColorSpace::DisplayP3)
    );
}

#[test]
fn display_output_contract_surface_color_space_change_rebuilds_renderer() {
    let first = test_display_output_contract();
    let mut second = first.clone();
    second.surface_color.color_space = wgpu::SurfaceColorSpace::DisplayP3;

    assert!(display_output_contract_requires_gpu_preview_invalidation(
        &first, &second
    ));
    assert!(display_output_contract_requires_renderer_rebuild(
        &first, &second
    ));
}

struct CursorFocusWidget {
    id: WidgetId,
    accepts_text: bool,
    children: Vec<Box<dyn Widget>>,
}

impl CursorFocusWidget {
    fn new(accepts_text: bool) -> Self {
        Self {
            id: WidgetId::new(),
            accepts_text,
            children: Vec::new(),
        }
    }

    fn with_children(children: Vec<Box<dyn Widget>>) -> Self {
        Self { id: WidgetId::new(), accepts_text: false, children }
    }
}

impl Widget for CursorFocusWidget {
    fn id(&self) -> WidgetId {
        self.id
    }

    fn measure(&self, _constraint: LayoutConstraint) -> Size {
        Size::ZERO
    }

    fn layout(&mut self, _bounds: Rect) {}

    fn event(&mut self, _event: &UiEvent, _ctx: &mut EventContext) -> EventResult {
        EventResult::Ignored
    }

    fn paint(&self, _ctx: &mut PaintContext) {}

    fn child_count(&self) -> usize {
        self.children.len()
    }

    fn child(&self, index: usize) -> Option<&dyn Widget> {
        self.children.get(index).map(|child| child.as_ref())
    }

    fn child_mut(&mut self, index: usize) -> Option<&mut dyn Widget> {
        match self.children.get_mut(index) {
            Some(child) => Some(child.as_mut()),
            None => None,
        }
    }

    fn accepts_text_input(&self) -> bool {
        self.accepts_text
    }
}

#[test]
fn default_log_filter_keeps_noisy_gpu_crates_at_warning() {
    assert!(DEFAULT_APP_UI_LOG_FILTER.contains("wgpu_core=warn"));
    assert!(DEFAULT_APP_UI_LOG_FILTER.contains("wgpu_hal=warn"));
    assert!(DEFAULT_APP_UI_LOG_FILTER.contains("naga=warn"));
}

#[test]
fn focus_loss_is_deferred_while_desktop_eyedropper_is_active() {
    assert!(!should_route_focus_lost_to_ui(true));
    assert!(should_route_focus_lost_to_ui(false));
}

#[test]
fn window_focus_loss_resets_tracked_modifiers() {
    let mut modifiers = Modifiers { ctrl: true, alt: true, shift: true, meta: true };

    reset_modifiers_on_window_focus_loss(&mut modifiers);

    assert_eq!(modifiers, Modifiers::none());
}

#[test]
fn ignored_keyboard_input_never_exits_native_windows() {
    for role in [AppUiWindowRole::Startup, AppUiWindowRole::Workspace] {
        assert!(!should_exit_on_ignored_keyboard_input(
            role,
            &winit::keyboard::Key::Named(winit::keyboard::NamedKey::Escape),
        ));
        assert!(!should_exit_on_ignored_keyboard_input(
            role,
            &winit::keyboard::Key::Character("q".into()),
        ));
    }
}

#[test]
fn native_close_request_uses_app_shell_quit_action() {
    assert_eq!(native_close_request_action(), app_shell_quit_action());
}

#[test]
fn quit_shell_command_skips_window_role_sync_and_redraw() {
    assert!(!shell_commands_should_sync_window_session(
        AppUiShellCommands { quit: true, ..AppUiShellCommands::default() }
    ));
    assert!(shell_commands_should_sync_window_session(
        AppUiShellCommands {
            toggle_fullscreen: true,
            ..AppUiShellCommands::default()
        }
    ));
}

#[test]
fn native_file_hover_diagnostics_only_report_unhandled_routes() {
    assert_eq!(
        native_file_hover_diagnostic(EventResult::Ignored),
        Some(NativeFileDndDiagnostic::HoverUnhandled)
    );
    assert_eq!(native_file_hover_diagnostic(EventResult::Handled), None);
    assert_eq!(
        native_file_hover_cancelled_diagnostic(EventResult::Ignored),
        Some(NativeFileDndDiagnostic::HoverCancelUnhandled)
    );
    assert_eq!(
        native_file_hover_cancelled_diagnostic(EventResult::Handled),
        None
    );
}

#[test]
fn native_file_drop_ignored_by_widgets_does_not_import() {
    let paths = vec![
        PathBuf::from("E:/media/a.mov"),
        PathBuf::from("E:/media/b.wav"),
    ];

    assert_eq!(
        native_file_drop_handling(EventResult::Ignored, paths),
        NativeFileDropHandling {
            action: None,
            diagnostic: Some(NativeFileDndDiagnostic::DropIgnoredOutsideTarget { file_count: 2 }),
        }
    );
}

#[test]
fn native_file_drop_handled_by_widgets_does_not_fallback_import() {
    assert_eq!(
        native_file_drop_handling(EventResult::Handled, vec![PathBuf::from("E:/media/a.mov")]),
        NativeFileDropHandling { action: None, diagnostic: None }
    );
}

#[test]
fn native_file_drop_empty_ignored_route_does_not_import() {
    assert_eq!(
        native_file_drop_handling(EventResult::Ignored, Vec::new()),
        NativeFileDropHandling {
            action: None,
            diagnostic: Some(NativeFileDndDiagnostic::DropIgnoredEmpty),
        }
    );
}

#[test]
fn surface_lifecycle_ignores_zero_sized_windows() {
    for reason in [
        SurfaceLifecycleReason::Resize,
        SurfaceLifecycleReason::ScaleFactorChanged,
        SurfaceLifecycleReason::RoleChanged,
    ] {
        assert_eq!(
            surface_lifecycle_update(reason, (1280, 720), (0, 720), UiWindowCoordinates::new(1.0),),
            SurfaceLifecycleUpdate {
                reconfigure_surface: false,
                relayout_root: false,
                request_redraw: false,
                bounds: None,
            }
        );
        assert_eq!(
            surface_lifecycle_update(
                reason,
                (1280, 720),
                (1280, 0),
                UiWindowCoordinates::new(1.0),
            ),
            SurfaceLifecycleUpdate {
                reconfigure_surface: false,
                relayout_root: false,
                request_redraw: false,
                bounds: None,
            }
        );
    }
}

#[test]
fn surface_lifecycle_reconfigures_and_relayouts_on_real_resize() {
    assert_eq!(
        surface_lifecycle_update(
            SurfaceLifecycleReason::Resize,
            (1280, 720),
            (1600, 900),
            UiWindowCoordinates::new(1.0),
        ),
        SurfaceLifecycleUpdate {
            reconfigure_surface: true,
            relayout_root: true,
            request_redraw: true,
            bounds: Some(Rect::new(0.0, 0.0, 1600.0, 900.0)),
        }
    );
}

#[test]
fn surface_lifecycle_skips_redundant_same_size_resize() {
    assert_eq!(
        surface_lifecycle_update(
            SurfaceLifecycleReason::Resize,
            (1280, 720),
            (1280, 720),
            UiWindowCoordinates::new(1.0),
        ),
        SurfaceLifecycleUpdate {
            reconfigure_surface: false,
            relayout_root: false,
            request_redraw: false,
            bounds: None,
        }
    );
}

#[test]
fn surface_lifecycle_relayouts_same_size_dpi_change() {
    assert_eq!(
        surface_lifecycle_update(
            SurfaceLifecycleReason::ScaleFactorChanged,
            (1280, 720),
            (1280, 720),
            UiWindowCoordinates::new(1.0),
        ),
        SurfaceLifecycleUpdate {
            reconfigure_surface: false,
            relayout_root: true,
            request_redraw: true,
            bounds: Some(Rect::new(0.0, 0.0, 1280.0, 720.0)),
        }
    );
}

#[test]
fn surface_lifecycle_reconfigures_dpi_size_changes() {
    assert_eq!(
        surface_lifecycle_update(
            SurfaceLifecycleReason::ScaleFactorChanged,
            (1280, 720),
            (1920, 1080),
            UiWindowCoordinates::new(1.0),
        ),
        SurfaceLifecycleUpdate {
            reconfigure_surface: true,
            relayout_root: true,
            request_redraw: true,
            bounds: Some(Rect::new(0.0, 0.0, 1920.0, 1080.0)),
        }
    );
}

#[test]
fn surface_lifecycle_keeps_physical_surface_and_logical_ui_bounds_distinct() {
    assert_eq!(
        surface_lifecycle_update(
            SurfaceLifecycleReason::ScaleFactorChanged,
            (2880, 1720),
            (2880, 1720),
            UiWindowCoordinates::new(2.0),
        ),
        SurfaceLifecycleUpdate {
            reconfigure_surface: false,
            relayout_root: true,
            request_redraw: true,
            bounds: Some(Rect::new(0.0, 0.0, 1440.0, 860.0)),
        }
    );
}

#[test]
fn focused_widget_accepts_text_input_finds_nested_text_owner() {
    let text_child = CursorFocusWidget::new(true);
    let text_id = text_child.id;
    let button_child = CursorFocusWidget::new(false);
    let button_id = button_child.id;
    let root = CursorFocusWidget::with_children(vec![
        Box::new(button_child),
        Box::new(CursorFocusWidget::with_children(vec![Box::new(text_child)])),
    ]);

    assert!(focused_widget_accepts_text_input(&root, Some(text_id)));
    assert!(!focused_widget_accepts_text_input(&root, Some(button_id)));
    assert!(!focused_widget_accepts_text_input(&root, None));
    assert!(!focused_widget_accepts_text_input(
        &root,
        Some(WidgetId::new())
    ));
}

#[test]
fn rebuilding_global_shortcuts_applies_overrides_immediately() {
    use crate::app_ui::shortcuts::{AppUiShortcutBinding, AppUiShortcutKey};
    use mondrian_editor_state::Action;
    use mondrian_ui_core::shortcut::{ShortcutContext, ShortcutManager};

    let mut router = build_event_router(WidgetId::new(), &[]);
    assert_eq!(
        router.shortcut_manager().resolve(
            KeyCode::S,
            Modifiers::ctrl(),
            ShortcutContext::default(),
        ),
        Some(Action::SaveProject)
    );

    let overrides = vec![AppUiShortcutOverride {
        id: "file.save_project".to_owned(),
        binding: Some(AppUiShortcutBinding {
            key: AppUiShortcutKey::I,
            ctrl: true,
            alt: true,
            shift: false,
            meta: false,
        }),
    }];

    rebuild_global_shortcuts(&mut router, &overrides);

    assert_eq!(
        router.shortcut_manager().resolve(
            KeyCode::S,
            Modifiers::ctrl(),
            ShortcutContext::default(),
        ),
        None
    );
    assert_eq!(
        router.shortcut_manager().resolve(
            KeyCode::I,
            Modifiers { ctrl: true, alt: true, shift: false, meta: false },
            ShortcutContext::default(),
        ),
        Some(Action::SaveProject)
    );
}

#[test]
fn startup_window_chrome_is_fixed_and_undecorated() {
    let chrome = window_chrome_for_role(AppUiWindowRole::Startup);

    assert_eq!(chrome.title, "Mondrian");
    assert_eq!(chrome.width, STARTUP_WINDOW_WIDTH);
    assert_eq!(chrome.height, STARTUP_WINDOW_HEIGHT);
    assert!(chrome.transparent);
    assert!(!chrome.decorations);
    assert!(chrome.rounded_corners);
    assert!(!chrome.resizable);
    assert_eq!(
        chrome.min_size,
        Some((STARTUP_WINDOW_WIDTH, STARTUP_WINDOW_HEIGHT))
    );
    assert_eq!(
        chrome.max_size,
        Some((STARTUP_WINDOW_WIDTH, STARTUP_WINDOW_HEIGHT))
    );
}

#[test]
#[cfg(target_os = "macos")]
fn startup_surface_requires_explicit_transparency_without_opaque_fallback() {
    use wgpu::CompositeAlphaMode::{Auto, Opaque, PostMultiplied, PreMultiplied};
    assert_eq!(
        window_surface_alpha_mode(AppUiWindowRole::Startup, &[Opaque, PostMultiplied]),
        Ok(PostMultiplied)
    );
    assert_eq!(
        window_surface_alpha_mode(AppUiWindowRole::Startup, &[Opaque, PreMultiplied]),
        Ok(PreMultiplied)
    );
    assert!(window_surface_alpha_mode(AppUiWindowRole::Startup, &[Auto, Opaque]).is_err());
    assert_eq!(
        window_surface_alpha_mode(AppUiWindowRole::Workspace, &[Opaque]),
        Ok(Auto)
    );
}

#[test]
fn workspace_window_chrome_is_resizable_product_workspace() {
    let chrome = window_chrome_for_role(AppUiWindowRole::Workspace);

    assert_eq!(chrome.title, "Mondrian");
    assert_eq!(chrome.width, WORKSPACE_WINDOW_WIDTH);
    assert_eq!(chrome.height, WORKSPACE_WINDOW_HEIGHT);
    assert!(!chrome.transparent);
    assert!(!chrome.decorations);
    assert!(chrome.rounded_corners);
    assert!(chrome.resizable);
    assert_eq!(
        chrome.min_size,
        Some((WORKSPACE_MIN_WIDTH, WORKSPACE_MIN_HEIGHT))
    );
    assert_eq!(chrome.max_size, None);
}

#[test]
fn app_window_icon_decodes_embedded_favicon() {
    assert!(app_window_icon().is_some());
}

#[test]
fn window_role_bounds_match_requested_chrome_size() {
    for role in [AppUiWindowRole::Startup, AppUiWindowRole::Workspace] {
        let chrome = window_chrome_for_role(role);
        let bounds = window_bounds_for_role(role);

        assert_eq!(bounds.x, 0.0);
        assert_eq!(bounds.y, 0.0);
        assert_eq!(bounds.width, chrome.width);
        assert_eq!(bounds.height, chrome.height);
    }
}

#[test]
fn ui_modes_map_to_distinct_native_window_roles() {
    assert_eq!(
        window_role_for_mode(AppUiMode::Startup),
        AppUiWindowRole::Startup
    );
    assert_eq!(
        window_role_for_mode(AppUiMode::Workspace),
        AppUiWindowRole::Workspace
    );
}

#[test]
fn workspace_window_requests_platform_rounded_corners() {
    assert_eq!(
        window_corner_preference_for_role(AppUiWindowRole::Startup),
        WindowCornerPreference::Round
    );
    assert_eq!(
        window_corner_preference_for_role(AppUiWindowRole::Workspace),
        WindowCornerPreference::Round
    );
}

#[cfg(feature = "validation")]
#[test]
fn rejected_surface_validation_returns_its_unconsumed_app_owner() {
    let run = run_app_ui_surface_device_reopen_validation_returning_state(
        AppState::new(),
        0,
        "invalid-timeout".to_owned(),
        Duration::ZERO,
    );

    assert!(run.result.is_err());
    let shutdown = run.app_state.shutdown_for_endurance(
        Instant::now()
            .checked_add(Duration::from_secs(5))
            .expect("test shutdown deadline"),
    );
    assert!(shutdown.all_resources_released(), "{shutdown:#?}");
}

#[cfg(feature = "validation")]
#[test]
fn surface_reopen_window_does_not_advance_settled_playback() {
    assert!(!validation_window_advances_playback(true));
    assert!(validation_window_advances_playback(false));
}

#[cfg(feature = "validation")]
#[test]
fn surface_validation_batch_rejects_unbounded_work_before_event_loop_creation() {
    let requests = (0..=MAXIMUM_SURFACE_REOPEN_VALIDATION_BATCH_CYCLES)
        .map(|cycle| AppUiSurfaceDeviceReopenValidationRequest {
            cycle_index: u32::try_from(cycle).expect("bounded test cycle"),
            operation_id: format!("surface.c{cycle}"),
            timeout: Duration::from_secs(1),
        })
        .collect();
    let error = run_app_ui_surface_device_reopen_validation_batch(AppState::new(), requests)
        .expect_err("unbounded batch must fail");

    assert_eq!(
        error.kind(),
        AppUiSurfaceDeviceReopenValidationFailureKind::TooManyOperations
    );
    assert!(error.to_string().contains("exceeds 24 operations"));
    assert_eq!(
        error.submitted_request_count(),
        MAXIMUM_SURFACE_REOPEN_VALIDATION_BATCH_CYCLES + 1
    );
    assert!(error.completed_receipts().is_empty());
    assert!(error.window_shutdown().is_none());
    assert!(error.event_loop_shutdown().is_none());
    assert!(error.all_returned_authority_released(), "{error:#?}");
}

#[cfg(feature = "validation")]
#[test]
fn surface_validation_request_failures_do_not_construct_an_event_loop() {
    let cases = [
        (
            Vec::new(),
            AppUiSurfaceDeviceReopenValidationFailureKind::EmptyBatch,
        ),
        (
            vec![AppUiSurfaceDeviceReopenValidationRequest {
                cycle_index: 1,
                operation_id: "surface.c1".to_owned(),
                timeout: Duration::ZERO,
            }],
            AppUiSurfaceDeviceReopenValidationFailureKind::ZeroTimeout,
        ),
        (
            vec![
                AppUiSurfaceDeviceReopenValidationRequest {
                    cycle_index: 1,
                    operation_id: "surface.same".to_owned(),
                    timeout: Duration::from_secs(1),
                },
                AppUiSurfaceDeviceReopenValidationRequest {
                    cycle_index: 2,
                    operation_id: "surface.same".to_owned(),
                    timeout: Duration::from_secs(1),
                },
            ],
            AppUiSurfaceDeviceReopenValidationFailureKind::InvalidOrReplayedIdentity,
        ),
        (
            vec![AppUiSurfaceDeviceReopenValidationRequest {
                cycle_index: 1,
                operation_id: "surface.c1".to_owned(),
                timeout: Duration::MAX,
            }],
            AppUiSurfaceDeviceReopenValidationFailureKind::DeadlineOverflow,
        ),
    ];

    for (requests, expected_kind) in cases {
        let submitted_request_count = requests.len();
        let factory_called = std::cell::Cell::new(false);
        let error = run_app_ui_surface_device_reopen_validation_batch_with_factory(
            AppState::new(),
            requests,
            || {
                factory_called.set(true);
                unreachable!("invalid request must fail before EventLoop construction")
            },
        )
        .expect_err("invalid request must fail");

        assert_eq!(error.kind(), expected_kind);
        assert_eq!(error.submitted_request_count(), submitted_request_count);
        assert!(!factory_called.get());
        assert!(error.completed_receipts().is_empty());
        assert!(error.window_shutdown().is_none());
        assert!(error.event_loop_shutdown().is_none());
        assert!(error
            .window_shutdown_receipt()
            .expect("absent Window receipt should be valid")
            .is_none());
        assert!(error
            .event_loop_shutdown_receipt()
            .expect("absent EventLoop receipt should be valid")
            .is_none());
        assert!(error.all_returned_authority_released(), "{error:#?}");
    }
}

#[cfg(feature = "validation")]
#[test]
fn surface_validation_event_loop_construction_failure_returns_typed_app_ownership() {
    let request = AppUiSurfaceDeviceReopenValidationRequest {
        cycle_index: 7,
        operation_id: "surface.c7".to_owned(),
        timeout: Duration::from_secs(1),
    };
    let error = run_app_ui_surface_device_reopen_validation_batch_with_factory(
        AppState::new(),
        vec![request],
        || {
            Err(AppUiEventLoopConstructionFailure::synthetic(
                AppUiEventLoopConstructionFailureKind::OperatingSystem,
                "injected EventLoop construction failure",
            ))
        },
    )
    .expect_err("injected EventLoop construction must fail");

    assert_eq!(
        error.kind(),
        AppUiSurfaceDeviceReopenValidationFailureKind::EventLoopConstruction(
            AppUiEventLoopConstructionFailureKind::OperatingSystem
        )
    );
    assert!(error.to_string().contains("injected EventLoop construction failure"));
    assert_eq!(error.submitted_request_count(), 1);
    assert!(error.completed_receipts().is_empty());
    assert_eq!(error.failed_cycle_index(), None);
    assert_eq!(error.failed_operation_id(), None);
    assert!(error.window_shutdown().is_none());
    assert!(error.event_loop_shutdown().is_none());
    assert!(error
        .window_shutdown_receipt()
        .expect("construction failure has no Window receipt")
        .is_none());
    assert!(error
        .event_loop_shutdown_receipt()
        .expect("construction failure has no EventLoop shutdown receipt")
        .is_none());
    assert!(error.all_returned_authority_released(), "{error:#?}");
}

#[test]
fn delayed_viewer_callback_survives_native_window_replacement() {
    type CompletionCallback = Box<dyn FnOnce(u64) + Send + 'static>;

    let now = Instant::now();
    let callback = Arc::new(Mutex::new(None::<CompletionCallback>));
    let mut retiring_progress = "active-device-generation".to_owned();
    let mut replacement_progress = "unused-replacement-worker".to_owned();
    let mut retiring_execution = "retained-frame-resource-runtime".to_owned();
    let mut replacement_execution = "unused-replacement-runtime".to_owned();
    let mut retiring_profile = Some("in-flight-device-query-ring");
    let mut replacement_profile = None;
    let mut retiring_submissions = ViewerGpuSubmissionLifecycle::<String, u64>::new();
    let mut replacement_submissions = ViewerGpuSubmissionLifecycle::<String, u64>::new();
    let mut retiring_cleanup = WindowViewerGpuDeferredCleanup::Reset;
    let mut replacement_cleanup = WindowViewerGpuDeferredCleanup::None;

    let reservation = retiring_submissions.reserve().expect("reserve old Window submission");
    let submission_id = reservation.submission_id();
    let callback_slot = Arc::clone(&callback);
    reservation.commit(
        "retained-media-owner".to_owned(),
        now + Duration::from_secs(1),
        move |registered| {
            *callback_slot.lock().expect("callback slot") = Some(registered);
        },
        || {},
    );

    handoff_window_viewer_gpu_device_generation(
        &mut retiring_progress,
        &mut replacement_progress,
        &mut retiring_execution,
        &mut replacement_execution,
        &mut retiring_profile,
        &mut replacement_profile,
        &mut retiring_submissions,
        &mut replacement_submissions,
        &mut retiring_cleanup,
        &mut replacement_cleanup,
    );

    assert_eq!(replacement_progress, "active-device-generation");
    assert_eq!(replacement_execution, "retained-frame-resource-runtime");
    assert_eq!(replacement_profile, Some("in-flight-device-query-ring"));
    assert_eq!(retiring_profile, None);
    assert_eq!(replacement_cleanup, WindowViewerGpuDeferredCleanup::Reset);
    assert!(matches!(
        retiring_submissions.poll(now),
        ViewerGpuSubmissionPoll::Idle
    ));
    callback.lock().expect("callback slot").take().expect("registered callback")(73);
    let completed = match replacement_submissions.poll(now) {
        ViewerGpuSubmissionPoll::Completed(completed) => completed,
        _ => panic!("replacement must retain the exact in-flight lifecycle"),
    };
    assert_eq!(completed.submission_id, submission_id);
    assert_eq!(completed.owner, "retained-media-owner");
    assert_eq!(completed.completion, 73);
}
