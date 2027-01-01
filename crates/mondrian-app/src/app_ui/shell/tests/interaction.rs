//! Native shell interactions at physical display sizes. Does not change OS settings.
use super::*;
use crate::app::SelectedClipRef;
use crate::app_ui::runtime::UiWindowCoordinates;
use mondrian_core::TimelineTime;
use mondrian_timeline::clip::Clip;
use mondrian_ui_core::{TreeWalker, WidgetTree};
use mondrian_ui_events::EventRouter;
use mondrian_ui_renderer::command::DrawEncoder;
use std::time::Instant;

/// Inspect production layouts in both appearances, including scrollable overlays.
#[test]
#[ignore = "requires GPU and MONDRIAN_UI_CAPTURE_DIR"]
fn editor_appearance_matrix() {
    use crate::app_ui::panels::DetailPage;
    use crate::app_ui::rendering::TestUiFramebuffer;
    use crate::app_ui::startup::{AppUiStartupScreen, STARTUP_WINDOW_HEIGHT, STARTUP_WINDOW_WIDTH};
    use mondrian_ui_theme::{set_theme_preset, ThemePreset};
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let output =
        PathBuf::from(std::env::var_os("MONDRIAN_UI_CAPTURE_DIR").expect("capture directory"));
    std::fs::create_dir_all(&output).expect("create capture directory");
    let (width, height) = (1280, 800);
    let mut gpu = TestUiFramebuffer::new_with_viewer_gpu((width, height));
    let bounds = Rect::new(0.0, 0.0, width as f32, height as f32);
    for preset in [ThemePreset::Dark, ThemePreset::Light] {
        set_theme_preset(preset);
        let theme = mondrian_ui_theme::current_theme();
        let mut capture = |name: &str, view: &mut dyn Widget| {
            let area = if name == "Startup" {
                Rect::new(
                    (bounds.width - STARTUP_WINDOW_WIDTH) * 0.5,
                    (bounds.height - STARTUP_WINDOW_HEIGHT) * 0.5,
                    STARTUP_WINDOW_WIDTH,
                    STARTUP_WINDOW_HEIGHT,
                )
            } else {
                bounds
            };
            TreeWalker::layout(view, area);
            let mut encoder = DrawEncoder::new();
            encoder.draw_rect(bounds, theme.colors.background, 0.0);
            TreeWalker::paint_clipped(view, &mut encoder, &theme, bounds, 1.0);
            let pixels = gpu.render(encoder.finish_scaled(1.0));
            let file = output.join(format!("{preset:?}-{name}.png"));
            image::save_buffer(file, &pixels, width, height, image::ColorType::Rgba8)
                .expect("save UI capture");
        };
        capture("Startup", &mut AppUiStartupScreen::new());
        {
            let mut state = editing_state();
            for (command, name) in [
                (crate::app_ui::project_prompt::NEW, "CreateSequence"),
                (crate::app_ui::project_prompt::NEST, "Nest"),
            ] {
                let mut root = AppUiAppRoot::from_app_state(&state);
                root.project_prompt_action(command, &state);
                assert!(root.modal.is_some());
                capture(name, &mut root);
            }
            state.test_fail_next_save(std::io::ErrorKind::StorageFull);
            let request = state.request_project_save().expect("admit save");
            state
                .wait_for_persistence_request(request)
                .expect_err("simulated storage failure");
            let mut root = AppUiAppRoot::from_app_state(&state);
            assert_eq!(root.status_bar.child_count(), 2);
            capture("SaveFailed", &mut root);
        }
        let mut root = editing_root();
        for workspace in WORKSPACES {
            root.switch_workspace(workspace);
            capture(&format!("{workspace:?}"), &mut root);
            if workspace == WorkspacePreset::Color {
                fn options_position(widget: &dyn Widget) -> Option<Point> {
                    if widget
                        .as_any()
                        .is_some_and(|v| v.is::<mondrian_ui_widgets::VideoScopesSurface>())
                    {
                        return Some(widget.child(0)?.accessibility_bounds()?.center());
                    }
                    (0..widget.child_count())
                        .find_map(|index| options_position(widget.child(index)?))
                }
                let position = options_position(&root).expect("scopes options");
                let mut router = EventRouter::new(root.id());
                let button = MouseButton::Left;
                let modifiers = Modifiers::none();
                route(
                    &mut root,
                    &mut router,
                    UiEvent::MouseDown { position, button, modifiers },
                );
                route(
                    &mut root,
                    &mut router,
                    UiEvent::MouseUp { position, button, modifiers },
                );
                assert!(router.captured().is_some());
                capture("ScopeOptions", &mut root);
                route(
                    &mut root,
                    &mut router,
                    UiEvent::KeyDown { key: KeyCode::Escape, modifiers },
                );
            }
        }
        {
            use crate::app_ui::panels::ExportJobModel;
            use mondrian_export::queue::{ExportFailure, ExportFailureReason};
            let mut root = editing_root();
            let mut models = root.models.clone();
            let mut job = ExportJobModel {
                id: mondrian_core::JobId::new(),
                title: "Review.mp4".into(),
                output_path: "Exports/Review.mp4".into(),
                state: JobStatus::Running { phase: ExportProgressPhase::Rendering },
                status: "Rendering 3250/7500".into(),
                color_diagnostics: None,
                broadcast_qc: None,
                progress_percent: 49,
                can_cancel: true,
                can_retry: false,
            };
            models.export.jobs.push(job.clone());
            job.id = mondrian_core::JobId::new();
            job.title = "Master.mp4".into();
            job.output_path = "Exports/Master.mp4".into();
            job.state = JobStatus::Pending;
            job.status = root.localizer.text("export-job-pending");
            job.progress_percent = 0;
            models.export.jobs.push(job.clone());
            models.export.queue_count = 2;
            root.set_models(models.clone());
            root.handle_shell_action(DetailPage::Queue.action(), &FakePlatform::default(), None);
            capture("ExportQueue", &mut root);
            job.state = JobStatus::Failed(ExportFailure {
                reason: ExportFailureReason::ExecutionFailed,
                detail: "Disk full".into(),
            });
            job.can_cancel = false;
            job.can_retry = true;
            job.status = "Disk full".into();
            models.export.jobs[1] = job;
            let review = &mut models.export.jobs[0];
            review.state = JobStatus::Completed;
            review.status = root.localizer.text("export-job-completed");
            review.can_cancel = false;
            review.progress_percent = 100;
            models.export.can_clear_terminal_history = true;
            models.export.jobs.reverse();
            root.set_models(models);
            capture("ExportRetry", &mut root);
        }
        for (name, action) in [
            ("Export", DetailPage::Overview.action()),
            ("Format", DetailPage::Format.action()),
            ("Preferences", app_shell_preferences_action()),
            ("NewProject", app_shell_new_project_dialog_action()),
            ("ProjectSettings", app_shell_project_settings_action()),
            ("About", app_shell_about_action()),
        ] {
            let mut root = editing_root();
            root.layout(bounds);
            root.handle_shell_action(action, &FakePlatform::default(), None);
            assert!(root.modal.is_some(), "{name}");
            capture(name, &mut root);
            if name == "Preferences" {
                for (page, tab) in [
                    ("Media", PreferencesTabPayload::Media),
                    ("Cache", PreferencesTabPayload::Cache),
                    ("Display", PreferencesTabPayload::Display),
                    ("Shortcuts", PreferencesTabPayload::Shortcuts),
                    ("Developer", PreferencesTabPayload::Developer),
                ] {
                    root.handle_shell_action(
                        crate::app::ui_actions::app_shell_preferences_tab_changed_action(tab),
                        &FakePlatform::default(),
                        None,
                    );
                    if page == "Cache" {
                        let mut cache = root.cache_preferences_model();
                        cache.saved = Some(Ok(Default::default()));
                        root.set_cache_preferences_model(cache);
                    }
                    capture(page, &mut root);
                }
            }
        }
        for (name, file) in [("FileMenu", true), ("WorkspaceMenu", false)] {
            let mut root = editing_root();
            root.layout(bounds);
            let mut router = EventRouter::new(root.id());
            open_popup(&mut root, &mut router, file);
            capture(name, &mut root);
        }
        let dir = tempfile::tempdir().expect("extension sandbox");
        let mut root = editing_root();
        let manager = crate::app_ui::extensions::Manager::from_path(
            dir.path().join("inventory"),
            root.localizer.locale(),
        )
        .expect("manager");
        root.handle_shell_action(
            app_shell_preferences_action(),
            &FakePlatform::default(),
            None,
        );
        root.show_extension_preferences(Box::new(manager));
        capture("Extensions", &mut root);
        for name in ["Installed", "Package", "Library", "Runtime"] {
            root.extension_manager_mut().expect("embedded extensions").preview_section(name);
            capture(name, &mut root);
            if name == "Installed" {
                let position = root
                    .extension_manager_mut()
                    .unwrap()
                    .view
                    .child(0)
                    .unwrap()
                    .child(0)
                    .unwrap()
                    .child(2)
                    .and_then(Widget::accessibility_bounds)
                    .expect("extension options")
                    .center();
                let mut router = EventRouter::new(root.id());
                let button = MouseButton::Left;
                let modifiers = Modifiers::none();
                route(
                    &mut root,
                    &mut router,
                    UiEvent::MouseDown { position, button, modifiers },
                );
                route(
                    &mut root,
                    &mut router,
                    UiEvent::MouseUp { position, button, modifiers },
                );
                assert!(router.captured().is_some());
                capture("ExtensionOptions", &mut root);
                route(
                    &mut root,
                    &mut router,
                    UiEvent::KeyDown { key: KeyCode::Escape, modifiers },
                );
            }
        }
    }
}

#[test]
fn extension_preferences_keep_the_dialog_and_retire_hidden_controls() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let mut root = editing_root();
    let platform = FakePlatform::default();
    root.handle_shell_action(app_shell_preferences_action(), &platform, None);
    let id = root.modal.as_ref().unwrap().id();
    let dir = tempfile::tempdir().unwrap();
    let manager = crate::app_ui::extensions::Manager::from_path(
        dir.path().join("inventory"),
        crate::app_ui::localization::AppUiLocale::ZhCn,
    )
    .unwrap();
    let manager_id = manager.view.id();
    root.show_extension_preferences(Box::new(manager));
    root.layout(Rect::new(0.0, 0.0, 960.0, 540.0));
    assert_eq!(root.modal.as_ref().unwrap().id(), id);
    assert!(WidgetTreeView::new(&mut root).get(manager_id).is_some());
    root.handle_shell_action(
        crate::app::ui_actions::app_shell_preferences_tab_changed_action(
            PreferencesTabPayload::General,
        ),
        &platform,
        None,
    );
    assert_eq!(root.modal.as_ref().unwrap().id(), id);
    assert!(WidgetTreeView::new(&mut root).get(manager_id).is_none());
    assert!(root.extension_manager_mut().is_none());
}

fn open_popup(root: &mut AppUiAppRoot, router: &mut EventRouter, file: bool) -> Rect {
    let trigger = if file {
        root.title_bar.menu_bar().child(0)
    } else {
        root.title_bar.child(1)
    }
    .expect("trigger")
    .accessibility_bounds()
    .expect("bounds");
    let position = trigger.center();
    let button = MouseButton::Left;
    let modifiers = Modifiers::none();
    route(
        root,
        router,
        UiEvent::MouseDown { position, button, modifiers },
    );
    route(
        root,
        router,
        UiEvent::MouseUp { position, button, modifiers },
    );
    assert!(root.title_bar.overlay_hit_test(position));
    trigger
}

#[test]
fn title_popups_own_pointer_events_above_the_assets_panel() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    for file in [true, false] {
        let mut root = editing_root();
        root.layout(Rect::new(0.0, 0.0, 960.0, 540.0));
        let mut router = EventRouter::new(root.id());
        let trigger = open_popup(&mut root, &mut router, file);
        let owner = router.captured().expect("popup capture");
        let position = Point::new(trigger.x + 36.0, trigger.y + trigger.height + 21.0);
        let modifiers = Modifiers::none();
        for button in [MouseButton::Right, MouseButton::Middle] {
            route(
                &mut root,
                &mut router,
                UiEvent::MouseDown { position, button, modifiers },
            );
            route(
                &mut root,
                &mut router,
                UiEvent::MouseUp { position, button, modifiers },
            );
            assert_eq!(router.captured(), Some(owner));
            assert!(!root.dock.overlay_hit_test(position));
        }
        route(
            &mut root,
            &mut router,
            UiEvent::MouseWheel { position, delta: -50.0, modifiers },
        );
        assert_eq!(router.captured(), Some(owner));
        let button = MouseButton::Left;
        route(
            &mut root,
            &mut router,
            UiEvent::MouseDown { position, button, modifiers },
        );
        assert_eq!(router.captured(), Some(owner));
        route(
            &mut root,
            &mut router,
            UiEvent::MouseUp { position, button, modifiers },
        );
        assert!(!root.title_bar.overlay_hit_test(position));
        assert!(!root.dock.overlay_hit_test(position));
    }
}

#[test]
fn late_native_question_paints_without_a_workspace_rebuild() {
    let mut root = editing_root();
    let bounds = Rect::new(0.0, 0.0, 920.0, 620.0);
    TreeWalker::layout(&mut root, bounds);
    let fixture = crate::app::preview_native_gui::question_contract_tests::fixture();
    assert!(root.show_native_visual_question(fixture.presentation.clone()));
    assert!(root.painted_native_visual_question().is_none());
    let mut encoder = DrawEncoder::new();
    let theme = mondrian_ui_theme::current_theme();
    TreeWalker::paint_clipped(&root, &mut encoder, &theme, bounds, 1.0);
    assert!(root.painted_native_visual_question().is_some());
    assert!(root.painted_native_visual_question().is_none());
}

fn editing_root() -> AppUiAppRoot {
    AppUiAppRoot::from_app_state(&editing_state())
}

fn editing_state() -> AppState {
    let mut sequence = Sequence::new("UI");
    let track = &mut sequence.video_tracks[0];
    let clip = Clip::new_basic_title(
        "标题",
        mondrian_core::default_basic_title_font_family(),
        TimelineTime::ZERO,
        TimelineTime::ONE,
    )
    .expect("title");
    let selection = SelectedClipRef {
        track_id: track.id,
        clip_id: clip.id,
        is_video_track: true,
    };
    track.add_clip(clip).expect("add title");
    let mut state = AppState::new();
    state.test_set_sequence(Some(sequence));
    state.selection.selected_clips = vec![selection];
    state
}

#[test]
fn sequence_name_prompt_accepts_ime_and_escape_never_renames() {
    use crate::app_ui::project_prompt as prompt;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let mut state = editing_state();
    let mut root = AppUiAppRoot::from_app_state(&state);
    let mut router = EventRouter::new(root.id());
    for (name, key) in [("场景一", KeyCode::Enter), ("新名称", KeyCode::Escape)] {
        let actions = std::cell::RefCell::new(Vec::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        root.project_prompt_action(prompt::RENAME, &state);
        root.layout(Rect::new(0.0, 0.0, 640.0, 420.0));
        {
            let mut tree = WidgetTreeView::new(&mut root);
            router.route(UiEvent::ImeCommit(name.into()), &mut tree, &dispatch);
            router.route(
                UiEvent::KeyDown { key, modifiers: Modifiers::none() },
                &mut tree,
                &dispatch,
            );
        }
        let mut actions = actions.into_inner();
        assert_eq!(actions.len(), 1);
        if key == KeyCode::Enter {
            assert_eq!(actions.pop(), Some(prompt::action(prompt::CONFIRM)));
            let edit = root.project_prompt_action(prompt::CONFIRM, &state).expect("rename");
            state.dispatch_action(edit).expect("renamed");
        } else {
            root.handle_shell_action(actions.pop().unwrap(), &FakePlatform::default(), None);
        }
        assert!(root.modal.is_none());
        assert_eq!(state.active_sequence().unwrap().name, "场景一");
    }
    assert!(state.undo_timeline().unwrap());
    assert_eq!(state.active_sequence().unwrap().name, "UI");
}

#[test]
fn save_notice_retry_reopens_nested_edit_and_project_proxy_policy() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("编辑.mdp");
    let mut state = editing_state();
    state.test_set_project_path(path.clone());
    state.test_project_settings_mut().proxy_enabled = false;
    let mut root = AppUiAppRoot::from_app_state(&state);
    let platform = FakePlatform::default();
    root.handle_shell_action(app_shell_project_settings_action(), &platform, None);
    root.handle_shell_action(
        app_shell_project_settings_draft_changed_action(
            ProjectSettingsDraftUpdatePayload::ProxyEnabled(true),
        ),
        &platform,
        None,
    );
    let proxy = root
        .handle_shell_action(app_shell_confirm_project_settings_action(), &platform, None)
        .expect("apply project proxy");
    state.dispatch_action(proxy).expect("author proxy preference");
    use crate::app_ui::project_prompt as prompt;
    root.project_prompt_action(prompt::NEST, &state);
    state
        .dispatch_action(root.project_prompt_action(prompt::CONFIRM, &state).expect("nest"))
        .expect("precompose");
    let parent = state.active_sequence_id().unwrap();
    let child = state.sequences().iter().find(|s| s.id != parent).unwrap().id;
    state.test_fail_next_save(std::io::ErrorKind::StorageFull);
    let request = state.request_project_save().expect("admit");
    state.wait_for_persistence_request(request).expect_err("storage exhausted");
    assert!(state.has_unsaved_project_changes());
    root.refresh_from_app_state(&state);
    let window = Rect::new(0.0, 0.0, 640.0, 420.0);
    root.layout(window);
    assert_eq!(root.status_bar.child_count(), 2);
    let button = root.status_bar.child(0).unwrap().accessibility_bounds().unwrap();
    assert!(button.height >= 32.0 && root.status_bar.bounds.contains(button.center()));
    let position = button.center();
    let captured = std::cell::RefCell::new(Vec::new());
    let dispatch = |action| captured.borrow_mut().push(action);
    let mut focus = DummyFocus;
    let mut shortcut = DummyShortcut;
    let mut tooltip = DummyTooltip;
    let mut requests = EventRequests::default();
    let mut ctx = event_ctx(
        &mut focus,
        &mut shortcut,
        &mut tooltip,
        &mut requests,
        &dispatch,
    );
    let button = MouseButton::Left;
    let modifiers = Modifiers::none();
    for event in [
        UiEvent::MouseDown { position, button, modifiers },
        UiEvent::MouseUp { position, button, modifiers },
    ] {
        assert_eq!(root.event(&event, &mut ctx), EventResult::Handled);
    }
    assert_eq!(captured.borrow().as_slice(), &[Action::SaveProject]);
    state.dispatch_action(captured.borrow_mut().pop().unwrap()).unwrap();
    let deadline = Instant::now() + std::time::Duration::from_secs(12);
    while state.has_unsaved_project_changes() {
        state.poll_project_persistence();
        assert!(Instant::now() < deadline, "retry failed");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    root.refresh_from_app_state(&state);
    assert_eq!(root.status_bar.child_count(), 0);
    state.close_project().expect("close");
    state.open_project_file(path).expect("reopen saved project");
    assert!(state.project_settings().proxy_enabled);
    assert_eq!(state.active_sequence_id(), Some(parent));
    assert!(!state.can_delete_sequence(child));
    state.open_nested_sequence(child).expect("enter saved nest");
    assert_eq!(
        state.active_sequence().unwrap().video_tracks[0].clips.len(),
        1
    );
    state.close_project().expect("close");
}

fn inspector_grab(root: &AppUiAppRoot) -> Point {
    root.dock()
        .collect_grab_zones()
        .into_iter()
        .map(|(r, _)| r.center())
        .max_by(|a, b| a.x.total_cmp(&b.x))
        .expect("splitter")
}

fn route(root: &mut AppUiAppRoot, router: &mut EventRouter, event: UiEvent) {
    let mut tree = WidgetTreeView::new(root);
    assert_eq!(
        router.route(event, &mut tree, &|_| {}),
        EventResult::Handled
    );
}

const DISPLAYS: &[(u32, u32, f64)] = &[
    (960, 540, 1.0),
    (1024, 640, 1.0),
    (1280, 720, 1.0),
    (1366, 768, 1.25),
    (1920, 1080, 1.5),
    (2560, 1440, 1.75),
    (3840, 2160, 2.0),
    (1920, 1080, 2.0),
];

const WORKSPACES: [WorkspacePreset; 4] = [
    WorkspacePreset::Audio,
    WorkspacePreset::Color,
    WorkspacePreset::Compositing,
    WorkspacePreset::Editing,
];

#[test]
fn inspector_drag_at_native_pixel_scales() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let mut root = editing_root();
    let theme = mondrian_ui_theme::current_theme();
    for &(width, height, scale) in DISPLAYS {
        let coords = UiWindowCoordinates::new(scale);
        let bounds = coords.bounds(winit::dpi::PhysicalSize::new(width, height));
        for preset in WORKSPACES {
            root.switch_workspace(preset);
            TreeWalker::layout(&mut root, bounds);
            let mut encoder = DrawEncoder::new();
            TreeWalker::paint_clipped(
                &root,
                &mut encoder,
                &theme,
                bounds,
                coords.pixels_per_point(),
            );
            assert!(!encoder.finish_scaled(coords.pixels_per_point()).is_empty());
            for (zone, _) in root.dock().collect_grab_zones() {
                assert!(bounds.contains(zone.center()));
            }
        }
        let mut router = EventRouter::new(root.id());
        let grab = inspector_grab(&root);
        let physical = |point: Point| {
            coords.point(winit::dpi::PhysicalPosition::new(
                (point.x as f64 * scale).round(),
                (point.y as f64 * scale).round(),
            ))
        };
        let end = physical(Point::new(grab.x - 40.0, grab.y));
        let modifiers = Modifiers::none();
        let button = MouseButton::Left;
        route(
            &mut root,
            &mut router,
            UiEvent::MouseDown { position: physical(grab), button, modifiers },
        );
        route(
            &mut root,
            &mut router,
            UiEvent::MouseMove { position: end, modifiers },
        );
        route(
            &mut root,
            &mut router,
            UiEvent::MouseUp { position: end, button, modifiers },
        );
        assert!((inspector_grab(&root).x - end.x).abs() < 1.0);
        eprintln!(
            "{width}x{height} @{scale}: {:.1}x{:.1} inspector={:.1}",
            bounds.width,
            bounds.height,
            bounds.width - grab.x
        );
    }
}

#[test]
#[ignore = "requires GPU and MONDRIAN_UI_CAPTURE_DIR"]
fn workspace_pixel_matrix() {
    use crate::app_ui::rendering::TestUiFramebuffer;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let output =
        PathBuf::from(std::env::var_os("MONDRIAN_UI_CAPTURE_DIR").expect("capture directory"));
    std::fs::create_dir_all(&output).expect("create capture directory");
    let mut root = editing_root();
    let theme = mondrian_ui_theme::current_theme();
    for &(width, height, scale) in DISPLAYS {
        let coords = UiWindowCoordinates::new(scale);
        let bounds = coords.bounds(winit::dpi::PhysicalSize::new(width, height));
        // Pad only the readback target. The UI sees the exact window width.
        let padded = width.next_multiple_of(64);
        let mut gpu = TestUiFramebuffer::new_with_viewer_gpu((padded, height));
        for preset in WORKSPACES {
            root.switch_workspace(preset);
            TreeWalker::layout(&mut root, bounds);
            let mut encoder = DrawEncoder::new();
            encoder.draw_rect(bounds, theme.colors.background, 0.0);
            TreeWalker::paint_clipped(
                &root,
                &mut encoder,
                &theme,
                bounds,
                coords.pixels_per_point(),
            );
            let bytes = gpu.render(encoder.finish_scaled(coords.pixels_per_point()));
            let pixels: Vec<u8> = bytes
                .chunks_exact(padded as usize * 4)
                .flat_map(|row| row[..width as usize * 4].iter().copied())
                .collect();
            assert!(pixels.chunks_exact(4).any(|pixel| pixel != &pixels[..4]));
            let file = output.join(format!(
                "{preset:?}-{width}x{height}-{}.png",
                (scale * 100.0) as u32
            ));
            image::save_buffer(file, &pixels, width, height, image::ColorType::Rgba8)
                .expect("save UI capture");
            if preset == WorkspacePreset::Audio && width == 960 && scale == 1.0 {
                // Exercise actual hit testing in the narrowest workspace, with the
                // pointer over the track name rather than a gain control.
                let mut router = EventRouter::new(root.id());
                route(
                    &mut root,
                    &mut router,
                    UiEvent::MouseWheel {
                        position: Point::new(630.0, 337.0),
                        delta: 240.0,
                        modifiers: Modifiers::none(),
                    },
                );
                let mut encoder = DrawEncoder::new();
                encoder.draw_rect(bounds, theme.colors.background, 0.0);
                TreeWalker::paint_clipped(&root, &mut encoder, &theme, bounds, 1.0);
                let after = gpu.render(encoder.finish_scaled(1.0));
                let changed = |x: usize, end: usize| {
                    (330..500).any(|y| {
                        let row = y * width as usize;
                        let range = (row + x) * 4..(row + end) * 4;
                        pixels[range.clone()] != after[range]
                    })
                };
                assert!(changed(615, 830), "track bank should have moved");
                assert!(!changed(860, 950), "main output must remain pixel stable");
                image::save_buffer(
                    output.join("Audio-960x540-scrolled.png"),
                    &after,
                    width,
                    height,
                    image::ColorType::Rgba8,
                )
                .expect("save scrolled mixer");
            }
        }
    }
}

#[test]
#[ignore = "manual single-threaded UI CPU comparison"]
fn shell_interaction_costs() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let mut root = editing_root();
    let theme = mondrian_ui_theme::current_theme();
    let bounds = Rect::new(0.0, 0.0, 1600.0, 900.0);
    TreeWalker::layout(&mut root, bounds);
    let mut router = EventRouter::new(root.id());
    let mut text = mondrian_ui_text::TextRenderer::new();
    let modifiers = Modifiers::none();
    let button = MouseButton::Left;
    let grab = inspector_grab(&root);
    for phase in ["scroll", "drag", "switch"] {
        let mut samples = vec![];
        if phase == "drag" {
            route(
                &mut root,
                &mut router,
                UiEvent::MouseDown { position: grab, button, modifiers },
            );
        }
        for i in 0..108 {
            let start = Instant::now();
            match phase {
                "scroll" => route(
                    &mut root,
                    &mut router,
                    UiEvent::MouseWheel {
                        delta: if i % 18 < 9 { 36.0 } else { -36.0 },
                        position: Point::new(grab.x + 18.0, grab.y),
                        modifiers,
                    },
                ),
                "drag" => route(
                    &mut root,
                    &mut router,
                    UiEvent::MouseMove {
                        position: Point::new(grab.x + ((i % 36) as f32 - 18.0).abs() * 6.0, grab.y),
                        modifiers,
                    },
                ),
                _ => root.switch_workspace(
                    [
                        WorkspacePreset::Color,
                        WorkspacePreset::Audio,
                        WorkspacePreset::Editing,
                    ][i % 3],
                ),
            }
            let after_input = Instant::now();
            let mut encoder = DrawEncoder::new();
            TreeWalker::paint_clipped(&root, &mut encoder, &theme, bounds, 1.0);
            let commands = encoder.finish_scaled(1.0);
            let after_paint = Instant::now();
            let output = mondrian_ui_text::resolve_text_commands(commands, &mut text);
            let _uploads = text.take_pending_uploads();
            let end = Instant::now();
            if i >= 18 {
                samples.push([
                    (after_input - start).as_micros(),
                    (after_paint - after_input).as_micros(),
                    (end - after_paint).as_micros(),
                    (end - start).as_micros(),
                    output.commands.len() as u128,
                ]);
            }
        }
        if phase == "drag" {
            route(
                &mut root,
                &mut router,
                UiEvent::MouseUp { position: grab, button, modifiers },
            );
        }
        let stats = (0..5)
            .map(|index| {
                samples.sort_unstable_by_key(|s| s[index]);
                (samples[45][index], samples[85][index])
            })
            .collect::<Vec<_>>();
        eprintln!("{phase} (median,p95) input/paint/text/total us, commands: {stats:?}");
    }
}
