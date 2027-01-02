use super::*;
use crate::app::product_action::{AudioInstallClapLibraryPayload, AudioInstallVst3PluginPayload};
use mondrian_assets::AssetLibrary;
use mondrian_core::types::{AssetId, ClipId, Color, TrackId};
use mondrian_core::{FramePosition, TimelineTime};
use mondrian_editor_state::state::PanelKind;
use mondrian_editor_state::Action;
use mondrian_media::PreviewHardwareDecodeRequest;
use mondrian_platform::{
    ClipboardError, FileDialogError, FileDialogOutcome, FileFilter, FileRevealError,
    NoopPlatformService,
};
use mondrian_timeline::{Clip, Sequence};
use mondrian_ui_core::tree::TreeWalker;
use mondrian_ui_core::types::{Modifiers, MouseButton, Point, Rect, SplitDirection};
use mondrian_ui_core::widget::EventContext;
use mondrian_ui_core::{EventRequests, EventResult, RasterImageColorSpace, UiEvent, Widget};
use mondrian_ui_theme::{current_theme, ThemePreference, ThemePreset};
use mondrian_ui_widgets::{
    ViewerCanvasBackground, ViewerExternalTextureFrame, ViewerExternalTexturePresentation,
    ViewerFrameContent, ViewerFrameImage, WaveformDisplay,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::app_ui::preferences_store::{load_app_ui_preferences_from, AppUiPreferences};
use crate::app_ui::test_utils::{event_ctx, DummyFocus, DummyShortcut, DummyTooltip};
use crate::app_ui::workspace_layout::AppUiWorkspaceLayout;

#[test]
fn bounded_background_remainder_requests_poll_without_repaint() {
    for (retry, remainder) in [(false, true), (true, false), (true, true)] {
        let outcome = AppUiBackgroundTaskPollOutcome::from_changes(
            false,
            PlaybackPreviewPumpOutcome {
                candidate_retry_required: retry,
                needs_follow_up_poll: remainder,
                ..PlaybackPreviewPumpOutcome::default()
            },
        );
        assert!(!outcome.repaint_required);
        assert_eq!(outcome.needs_follow_up_poll, remainder);
    }
}

#[test]
fn visible_transport_and_full_model_changes_each_require_repaint() {
    for (full_model_changed, preview) in [
        (
            true,
            PlaybackPreviewPumpOutcome {
                needs_follow_up_poll: true,
                ..PlaybackPreviewPumpOutcome::default()
            },
        ),
        (
            false,
            PlaybackPreviewPumpOutcome {
                visible_change: true,
                ..PlaybackPreviewPumpOutcome::default()
            },
        ),
        (
            false,
            PlaybackPreviewPumpOutcome {
                transport_change: true,
                ..PlaybackPreviewPumpOutcome::default()
            },
        ),
    ] {
        assert!(
            AppUiBackgroundTaskPollOutcome::from_changes(full_model_changed, preview)
                .repaint_required
        );
    }
}

#[test]
fn host_reports_renderer_native_import_admission_to_preview() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let host = AppUiHost::new(AppState::new());

    host.set_native_decoded_frame_import_support(
        GpuNativeDecodedFrameImportSupport::unavailable(),
        None,
    );
    assert_eq!(
        host.preview_service.playback_hardware_decode_request_for_test(),
        PreviewHardwareDecodeRequest::PreferHardwareDecode
    );
    assert!(
        host.preview_service
            .diagnostics()
            .hardware_decode_admission
            .renderer_native_import_support_known
    );
    assert!(
        !host
            .preview_service
            .diagnostics()
            .hardware_decode_admission
            .renderer_native_import_ready
    );
    assert!(
        !host
            .preview_service
            .diagnostics()
            .hardware_decode_admission
            .native_import_admission_ready
    );
}

#[derive(Default)]
struct CountingPlatform {
    open_file_dialog_calls: AtomicUsize,
}

struct StartupProjectPlatform {
    project_file: PathBuf,
}

#[derive(Default)]
struct ProjectDialogPlatform {
    open_paths: Option<Vec<PathBuf>>,
    save_path: Option<PathBuf>,
}

#[derive(Default)]
struct RecordingPreviewViewerGpuResourceOwner {
    grant: Option<mondrian_renderer::ViewerGpuExecutionResourceGrant>,
    clear_idle_calls: Cell<usize>,
}

#[derive(Clone, Default)]
struct ManualPreviewSchedulerClock {
    now_nanos: Arc<AtomicU64>,
}

impl ManualPreviewSchedulerClock {
    fn advance(&self, duration: Duration) {
        let delta = duration.as_nanos().min(u64::MAX as u128) as u64;
        let current = self.now_nanos.load(Ordering::Acquire);
        self.now_nanos.store(current.saturating_add(delta), Ordering::Release);
    }
}

impl mondrian_playback::MonotonicRuntimeClock for ManualPreviewSchedulerClock {
    fn now(&self) -> mondrian_playback::MonotonicTimestamp {
        mondrian_playback::MonotonicTimestamp::from_duration(Duration::from_nanos(
            self.now_nanos.load(Ordering::Acquire),
        ))
    }
}

impl PreviewViewerGpuResourceOwner for RecordingPreviewViewerGpuResourceOwner {
    fn reconfigure_resource_grant(
        &mut self,
        grant: mondrian_renderer::ViewerGpuExecutionResourceGrant,
    ) {
        self.grant = Some(grant);
    }

    fn clear_idle_resources(&self) {
        self.clear_idle_calls.set(self.clear_idle_calls.get().saturating_add(1));
    }
}

impl PlatformService for CountingPlatform {
    fn clipboard_copy(&self, _text: &str) -> Result<(), ClipboardError> {
        Err(ClipboardError::Unavailable)
    }

    fn clipboard_paste(&self) -> Result<Option<String>, ClipboardError> {
        Err(ClipboardError::Unavailable)
    }

    fn open_file_dialog(
        &self,
        _title: &str,
        _filters: &[FileFilter],
    ) -> Result<FileDialogOutcome<Vec<PathBuf>>, FileDialogError> {
        self.open_file_dialog_calls.fetch_add(1, Ordering::Relaxed);
        Ok(FileDialogOutcome::Selected(vec![PathBuf::from(
            "E:/media/a.mov",
        )]))
    }

    fn save_file_dialog(
        &self,
        _title: &str,
        _default_name: &str,
        _filters: &[FileFilter],
    ) -> Result<FileDialogOutcome<PathBuf>, FileDialogError> {
        Ok(FileDialogOutcome::Cancelled)
    }

    fn reveal_in_file_manager(&self, _path: &Path) -> Result<(), FileRevealError> {
        Ok(())
    }
}

impl PlatformService for StartupProjectPlatform {
    fn clipboard_copy(&self, _text: &str) -> Result<(), ClipboardError> {
        Err(ClipboardError::Unavailable)
    }

    fn clipboard_paste(&self) -> Result<Option<String>, ClipboardError> {
        Err(ClipboardError::Unavailable)
    }

    fn open_file_dialog(
        &self,
        _title: &str,
        _filters: &[FileFilter],
    ) -> Result<FileDialogOutcome<Vec<PathBuf>>, FileDialogError> {
        Ok(FileDialogOutcome::Cancelled)
    }

    fn save_file_dialog(
        &self,
        _title: &str,
        _default_name: &str,
        _filters: &[FileFilter],
    ) -> Result<FileDialogOutcome<PathBuf>, FileDialogError> {
        Ok(FileDialogOutcome::Selected(self.project_file.clone()))
    }

    fn reveal_in_file_manager(&self, _path: &Path) -> Result<(), FileRevealError> {
        Ok(())
    }
}

impl PlatformService for ProjectDialogPlatform {
    fn clipboard_copy(&self, _text: &str) -> Result<(), ClipboardError> {
        Err(ClipboardError::Unavailable)
    }

    fn clipboard_paste(&self) -> Result<Option<String>, ClipboardError> {
        Err(ClipboardError::Unavailable)
    }

    fn open_file_dialog(
        &self,
        _title: &str,
        _filters: &[FileFilter],
    ) -> Result<FileDialogOutcome<Vec<PathBuf>>, FileDialogError> {
        Ok(match self.open_paths.clone() {
            Some(paths) => FileDialogOutcome::Selected(paths),
            None => FileDialogOutcome::Cancelled,
        })
    }

    fn save_file_dialog(
        &self,
        _title: &str,
        _default_name: &str,
        _filters: &[FileFilter],
    ) -> Result<FileDialogOutcome<PathBuf>, FileDialogError> {
        Ok(match self.save_path.clone() {
            Some(path) => FileDialogOutcome::Selected(path),
            None => FileDialogOutcome::Cancelled,
        })
    }

    fn reveal_in_file_manager(&self, _path: &Path) -> Result<(), FileRevealError> {
        Ok(())
    }
}

fn temp_preferences_path(name: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock should be after unix epoch")
        .as_nanos();
    std::env::temp_dir().join(format!("mondrian-host-{name}-{nanos}.json"))
}

#[test]
#[ignore = "requires MONDRIAN_CLAP_TEST_HELPER and MONDRIAN_CLAP_TEST_PLUGIN"]
fn installed_clap_library_is_saved_and_restored_after_host_restart() {
    let helper = std::env::var_os("MONDRIAN_CLAP_TEST_HELPER")
        .map(PathBuf::from)
        .expect("built app executable");
    let library = std::env::var_os("MONDRIAN_CLAP_TEST_PLUGIN")
        .map(PathBuf::from)
        .expect("Clack reference library");
    let preferences_path = temp_preferences_path("clap-restart");
    let make_state = || {
        let catalog = Arc::new(
            mondrian_audio::InstalledClapAudioProcessorSpecResolver::new(helper.clone())
                .expect("catalog"),
        );
        AppState::with_clap_catalog(catalog)
    };
    let mut first = AppUiHost::new_with_preferences_path(
        make_state(),
        AppUiPreferences::default(),
        preferences_path.clone(),
    );
    first
        .dispatch_editor_action(
            ProductAction::Audio(AudioProductAction::InstallClapLibrary(
                AudioInstallClapLibraryPayload { path: library.clone() },
            ))
            .into_external_action(),
        )
        .expect("install library");
    let saved = load_app_ui_preferences_from(&preferences_path);
    assert_eq!(
        saved.installed_audio_plugins,
        vec![NativeAudioPluginSelection {
            format: NativeAudioPluginFormat::Clap,
            path: library.canonicalize().expect("library path")
        }]
    );
    drop(first);

    let mut restarted =
        AppUiHost::new_with_preferences_path(make_state(), saved, preferences_path.clone());
    let deadline = Instant::now() + Duration::from_secs(10);
    while restarted.app_state().installed_clap_processors().expect("catalog").is_empty()
        && Instant::now() < deadline
    {
        restarted.poll_background_tasks(Rect::new(0.0, 0.0, 1280.0, 720.0));
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        restarted.app_state().installed_clap_processors().expect("catalog").len(),
        1
    );
    std::fs::remove_file(preferences_path).ok();
}

#[test]
#[ignore = "requires MONDRIAN_VST3_TEST_HELPER and MONDRIAN_VST3_TEST_PLUGIN"]
fn installed_vst3_bundle_is_saved_and_restored_after_host_restart() {
    let helper = std::env::var_os("MONDRIAN_VST3_TEST_HELPER")
        .map(PathBuf::from)
        .expect("built app executable");
    let bundle = std::env::var_os("MONDRIAN_VST3_TEST_PLUGIN")
        .map(PathBuf::from)
        .expect("VST3 reference bundle");
    assert!(
        bundle.is_dir(),
        "reference selection must exercise directory bundles"
    );
    let preferences_path = temp_preferences_path("vst3-bundle-restart");
    let make_state = || {
        let clap = Arc::new(
            mondrian_audio::InstalledClapAudioProcessorSpecResolver::new(helper.clone())
                .expect("CLAP catalog"),
        );
        let vst3 = Arc::new(
            mondrian_audio::InstalledVst3AudioProcessorSpecResolver::new(helper.clone())
                .expect("VST3 catalog"),
        );
        AppState::with_native_audio_catalogs(clap, vst3)
    };
    let mut first = AppUiHost::new_with_preferences_path(
        make_state(),
        AppUiPreferences::default(),
        preferences_path.clone(),
    );
    first
        .dispatch_editor_action(
            ProductAction::Audio(AudioProductAction::InstallVst3Plugin(
                AudioInstallVst3PluginPayload { path: bundle.clone() },
            ))
            .into_external_action(),
        )
        .expect("install VST3 bundle");
    let saved = load_app_ui_preferences_from(&preferences_path);
    assert_eq!(
        saved.installed_audio_plugins,
        vec![NativeAudioPluginSelection {
            format: NativeAudioPluginFormat::Vst3,
            path: bundle.canonicalize().expect("bundle path"),
        }]
    );
    drop(first);

    let mut restarted =
        AppUiHost::new_with_preferences_path(make_state(), saved, preferences_path.clone());
    let generation = restarted.app_state().project_author_generation();
    let deadline = Instant::now() + Duration::from_secs(10);
    while restarted.app_state().installed_vst3_processors().expect("catalog").is_empty()
        && Instant::now() < deadline
    {
        restarted.poll_background_tasks(Rect::new(0.0, 0.0, 1280.0, 720.0));
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        restarted.app_state().installed_vst3_processors().expect("catalog").len(),
        1
    );
    assert_eq!(
        restarted.app_state().project_author_generation(),
        generation
    );
    std::fs::remove_file(preferences_path).ok();
}

#[test]
fn rejected_vst3_folder_does_not_persist_an_installed_selection() {
    let preferences_path = temp_preferences_path("invalid-vst3-folder");
    let folder = preferences_path.with_extension("folder");
    std::fs::create_dir_all(&folder).expect("ordinary folder");
    let mut host = AppUiHost::new_with_preferences_path(
        AppState::new(),
        AppUiPreferences::default(),
        preferences_path.clone(),
    );
    let generation = host.app_state().project_author_generation();
    assert!(host
        .dispatch_editor_action(
            ProductAction::Audio(AudioProductAction::InstallVst3Plugin(
                AudioInstallVst3PluginPayload { path: folder.clone() },
            ))
            .into_external_action(),
        )
        .is_err());
    assert!(host.preferences.installed_audio_plugins.is_empty());
    assert_eq!(host.app_state().project_author_generation(), generation);
    assert!(load_app_ui_preferences_from(&preferences_path)
        .installed_audio_plugins
        .is_empty());
    drop(host);
    std::fs::remove_dir_all(folder).expect("remove fixture folder");
    std::fs::remove_file(preferences_path).ok();
}

#[test]
fn failed_background_openfx_install_never_persists_a_selection() {
    let preferences_path = temp_preferences_path("invalid-openfx-bundle");
    let missing = preferences_path.with_extension("ofx.bundle");
    let mut host = AppUiHost::new_with_preferences_path(
        AppState::new(),
        AppUiPreferences::default(),
        preferences_path.clone(),
    );
    let generation = host.app_state().project_author_generation();
    host.dispatch_editor_action(
        ProductAction::VisualEffect(
            crate::app::product_action::VisualEffectProductAction::InstallOpenFxBundle(
                crate::app::product_action::VisualEffectInstallOpenFxBundlePayload {
                    path: missing,
                    context: crate::openfx_host::OpenFxContext::Filter,
                },
            ),
        )
        .into_external_action(),
    )
    .expect("queue selected bundle");
    assert!(host.preferences.installed_openfx_bundles.is_empty());
    let deadline = Instant::now() + Duration::from_secs(30);
    while !host.app_state().status_hint().is_some_and(|(_, error)| *error)
        && Instant::now() < deadline
    {
        host.poll_background_tasks(Rect::new(0.0, 0.0, 1280.0, 720.0));
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        host.app_state().status_hint().is_some_and(|(_, error)| *error),
        "status hint: {:?}",
        host.app_state().status_hint()
    );
    assert!(host.preferences.installed_openfx_bundles.is_empty());
    assert!(load_app_ui_preferences_from(&preferences_path)
        .installed_openfx_bundles
        .is_empty());
    assert_eq!(host.app_state().project_author_generation(), generation);
    std::fs::remove_file(preferences_path).ok();
}

fn temp_asset_library_dir(name: &str) -> PathBuf {
    temp_preferences_path(name).with_extension("assets")
}

fn workspace_app_state() -> AppState {
    let mut state = AppState::new();
    state.test_set_sequence(Some(Sequence::new("Edit")));
    state.test_set_project_path(PathBuf::from("E:/projects/edit.mdp"));
    state.test_advance_project_generation();
    state
}

#[test]
fn cache_preferences_page_saves_next_start_policy_and_clears_only_active_owned_frames() {
    use crate::app::preview_cache_policy::{
        policy_path_in, read_policy, update_policy, PreviewCachePolicyChange,
    };
    use crate::app::preview_render_cache::PreviewCacheClearState;
    use crate::app::ui_actions::{
        app_shell_preferences_action, app_shell_preferences_tab_changed_action,
        app_shell_preview_cache_preferences_action, PreferencesTabPayload,
        PreviewCachePreferencesAction,
    };
    use mondrian_core::{WorkingColorSpace, WorkingRgbaF32Frame};
    use mondrian_render_cache::{
        TimelineRenderCacheFormat, TimelineRenderCacheFrame, TimelineRenderCacheIdentity,
        TimelineRenderCacheService, TimelineRenderCacheSubmission,
    };
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let temp = tempfile::tempdir().unwrap();
    let preferences = temp.path().join("ui.json");
    let policy_path = policy_path_in(temp.path()).unwrap();
    let active_root = temp.path().join("active-cache");
    let next_root = temp.path().join("next-cache");
    update_policy(
        &policy_path,
        PreviewCachePolicyChange::Directory(Some(active_root.clone())),
    )
    .unwrap();
    let saved = update_policy(&policy_path, PreviewCachePolicyChange::ReserveGiB(0)).unwrap();
    let active_config = saved.resolved_config().unwrap();
    std::fs::create_dir_all(&active_root).unwrap();
    let foreign = active_root.join("foreign-user-file.txt");
    std::fs::write(&foreign, b"retain").unwrap();

    // Populate one real owned artifact before acquiring the editor's worker.
    let service = TimelineRenderCacheService::start(active_config.clone()).unwrap();
    let materialization =
        mondrian_renderer::ResolvedVisualNodeMaterializationIdentity::from_canonical_bytes(
            b"cache-preferences-host",
        );
    let identity = TimelineRenderCacheIdentity::for_resolved_visual(
        mondrian_renderer::ResolvedVisualFrameIdentity::from_materialization(materialization),
        2,
        1,
        TimelineRenderCacheFormat::LosslessRgba32FloatZstd,
        mondrian_core::ColorFrameAlphaFormats::ALL,
        mondrian_core::ImageSampling::UNIT_SQUARE,
    );
    let frame = TimelineRenderCacheFrame::new(
        identity,
        WorkingRgbaF32Frame {
            sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
            alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
            width: 2,
            height: 1,
            data: vec![[0.25, 0.5, 1.0, 1.0]; 2],
            color_space: WorkingColorSpace::LinearRec709,
        },
    )
    .unwrap();
    assert_eq!(
        service.publish(frame),
        TimelineRenderCacheSubmission::Scheduled
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while service.diagnostics().publications == 0 {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert!(service.shutdown_and_wait().all_workers_terminated());

    let state = workspace_app_state();
    let generation = state.project_author_generation();
    let mut host = host_without_preview_workers(state, preferences);
    host.preview_service
        .install_timeline_render_cache_for_test(active_config.clone())
        .unwrap();
    let bounds = Rect::new(0.0, 0.0, 1400.0, 900.0);
    let pending = PendingUiActions::default();
    pending.push(app_shell_preferences_action());
    pending.push(app_shell_preferences_tab_changed_action(
        PreferencesTabPayload::Cache,
    ));
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert!(host.root.cache_preferences_open());
    assert_eq!(
        host.root.cache_preferences_model().saved,
        Some(Ok(saved.clone()))
    );

    let action = |change| {
        app_shell_preview_cache_preferences_action(PreviewCachePreferencesAction::Change(change))
    };
    pending.push(action(PreviewCachePolicyChange::Directory(Some(
        next_root.clone(),
    ))));
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert_eq!(
        read_policy(&policy_path).unwrap().directory,
        Some(next_root.clone())
    );
    assert!(!next_root.exists());
    assert_eq!(
        host.root.cache_preferences_model().runtime.active_config,
        Some(active_config.clone())
    );

    let next_capacity = saved.capacity_gib + 1;
    pending.push(action(PreviewCachePolicyChange::CapacityGiB(next_capacity)));
    pending.push(action(PreviewCachePolicyChange::ReserveGiB(u64::MAX)));
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    let observed = read_policy(&policy_path).unwrap();
    assert_eq!(observed.capacity_gib, next_capacity);
    assert_eq!(observed.reserve_gib, saved.reserve_gib);
    assert!(host.root.cache_preferences_model().error.is_some());

    pending.push(app_shell_preview_cache_preferences_action(
        PreviewCachePreferencesAction::Clear,
    ));
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert_eq!(
        host.root.cache_preferences_model().runtime.clear,
        PreviewCacheClearState::Pending
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        host.poll_background_tasks(bounds);
        let runtime = host.root.cache_preferences_model().runtime;
        match runtime.clear {
            PreviewCacheClearState::Completed(removed) => {
                assert_eq!(removed.entries, 1);
                assert!(removed.bytes > 0);
                assert_eq!(runtime.diagnostics.resident_entries, 0);
                assert_eq!(runtime.active_config, Some(active_config.clone()));
                break;
            }
            PreviewCacheClearState::Pending => {}
            other => panic!("unexpected clear terminal: {other:?}"),
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(std::fs::read(&foreign).unwrap(), b"retain");
    assert!(!next_root.exists());
    assert_eq!(host.app_state().project_author_generation(), generation);
    host.preview_service.shutdown();
}

fn workspace_app_state_with_timed_solid() -> AppState {
    let mut state = workspace_app_state();
    let sequence = state.active_sequence_mut_uncommitted().expect("active Sequence");
    let time_base = sequence.time_base();
    let duration = TimelineTime::from_frame_position(FramePosition::new(100, time_base))
        .expect("fixture duration");
    let mut clip = Clip::new_solid_color(
        AssetId::new(),
        Color::from_rgba8(24, 80, 160, 255),
        TimelineTime::ZERO,
        duration,
    )
    .expect("timed solid fixture");
    // Disabled author content still gives Playback a real Sequence range
    // while Viewer evaluation remains the deterministic transparent canvas.
    clip.is_disabled = true;
    sequence.video_tracks[0].add_clip(clip).expect("add timed solid fixture");
    state
}

fn workspace_host_without_preview_workers(name: &str) -> AppUiHost {
    host_without_preview_workers(workspace_app_state(), temp_preferences_path(name))
}

fn host_without_preview_workers(state: AppState, preferences_path: PathBuf) -> AppUiHost {
    let mut host =
        AppUiHost::new_with_preferences_path(state, AppUiPreferences::default(), preferences_path);
    host.preview_service.shutdown();
    host.preview_service = Box::new(WindowPreviewAdapter::new_without_workers_for_test());
    let transport_intent = host.app_state.borrow().preview_transport_intent();
    host.preview_service.synchronize_transport_intent(transport_intent);
    host
}

#[test]
fn mask_editor_queue_commits_only_the_live_shape_once() {
    use crate::app_ui::mask_editor::{MaskEditorAction, MaskEditorEdit, MaskEditorSetting};
    use crate::app_ui::panels::{mask_shape_from_viewer, viewer_power_window_model};
    use glam::Vec2;
    use mondrian_core::mask_data::MaskShape;

    let (state, target) = crate::app_ui::test_utils::mask_editor_test_state();
    let generation = state.project_author_generation();
    let current = |state: &AppState| {
        viewer_power_window_model(state, state.active_sequence().unwrap()).unwrap()
    };
    let window = current(&state);
    let original = mask_shape_from_viewer(window.overlay.shape);
    let shape = MaskShape::Ellipse { center: Vec2::splat(0.5), radii: Vec2::splat(0.3) };
    let write = |author_time| {
        MaskEditorAction::action(
            target,
            MaskEditorEdit::WriteShape {
                author_time,
                sequence_from_source: window.overlay.sequence_from_source,
                original: original.clone(),
                shape: shape.clone(),
            },
        )
    };
    let mut host = host_without_preview_workers(state, temp_preferences_path("mask-editor-queue"));
    let bounds = Rect::new(0.0, 0.0, 1400.0, 900.0);
    let pending = PendingUiActions::default();
    pending.push(MaskEditorAction::action(
        target,
        MaskEditorEdit::Presentation(MaskEditorSetting::FillOpacity(40)),
    ));
    pending.push(write(TimelineTime::new(1, 25).unwrap()));
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert_eq!(
        host.app_state.borrow().project_author_generation(),
        generation
    );
    assert_eq!(
        mask_shape_from_viewer(current(&host.app_state.borrow()).overlay.shape),
        original
    );

    pending.push(write(window.author_time));
    pending.push(write(window.author_time));
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    let state = host.app_state.borrow();
    assert_eq!(state.project_author_generation(), generation + 1);
    assert_eq!(mask_shape_from_viewer(current(&state).overlay.shape), shape);
}

fn test_window_raster(key: &str) -> ViewerPreviewState {
    ViewerPreviewState::Ready(ViewerFrameContent::Raster(
        ViewerFrameImage::new(key, 1, 1, RasterImageColorSpace::Srgb, vec![0, 0, 0, 255])
            .expect("valid test raster"),
    ))
}

fn seed_window_gpu_output(host: &AppUiHost) {
    let key = crate::app::preview_execution::PreviewOutputKey::new(
        mondrian_core::types::SequenceId::new(),
        1,
        1,
        crate::app::preview_execution::PreviewSemanticIdentity::from_test_fingerprint([7; 32]),
    );
    let output = ViewerExternalTextureFrame::new_spatial(
        "seeded-window-gpu",
        1,
        1,
        ViewerExternalTexturePresentation::full_frame(1, 1).expect("valid seeded presentation"),
    )
    .expect("valid seeded external frame");
    host.preview_service.register_gpu_output(key, output);
    assert!(host.preview_service.has_retained_gpu_output());
}

#[test]
fn promoted_gpu_current_replaces_the_retired_visible_artifact() {
    let host = workspace_host_without_preview_workers("promoted-gpu-widget-artifact");
    let ticket = {
        let mut state = host.app_state.borrow_mut();
        state.seek(0).expect("bind still demand");
        state
            .playback_frame_presentation_ticket(mondrian_playback::FramePresentationQuality::Ready)
            .expect("current demand")
    };
    let intent = host.app_state.borrow().preview_transport_intent();
    host.preview_service.synchronize_transport_intent(intent);
    let key = crate::app::preview_execution::PreviewOutputKey::new(
        mondrian_core::types::SequenceId::new(),
        1,
        1,
        crate::app::preview_execution::PreviewSemanticIdentity::from_test_fingerprint([19; 32]),
    );
    let output = |name| {
        ViewerExternalTextureFrame::new_spatial(
            name,
            1,
            1,
            ViewerExternalTexturePresentation::full_frame(1, 1).expect("presentation"),
        )
        .expect("external texture")
    };
    host.window_preview_state.replace(ViewerPreviewState::Ready(
        ViewerFrameContent::ExternalTexture(output("retired-frame-zero")),
    ));
    host.preview_service
        .register_gpu_output(key.clone(), output("promoted-frame-one"));
    assert_eq!(host.exact_current_viewer_gpu_output_key(), Some(key));
    let (_, changed, was_visible) = host
        .prepared_current_window_preview(PreviewPresentationCarrier::ExternalGpu)
        .expect("exact prepared artifact");
    assert!(changed);
    assert!(
        !was_visible,
        "a distinct buffer cannot inherit old visibility timing"
    );
    let disposition = host.present_current_viewer_output(
        PreviewPresentationCandidate::new((), Some(ticket)),
        PreviewPresentationCarrier::ExternalGpu,
    );
    assert!(matches!(
        disposition,
        FramePresentationDisposition::Presented(_)
    ));
    assert_eq!(
            window_preview_state_external_texture_key(&host.window_preview_state.borrow()),
            Some("promoted-frame-one"),
            "the exact prepared artifact replaced the old physical slot; Widget cannot retain its retired key",
        );
    let (_, changed, was_visible) = host
        .prepared_current_window_preview(PreviewPresentationCarrier::ExternalGpu)
        .expect("same exact visible artifact");
    assert!(!changed);
    assert!(was_visible);
    host.preview_dirty.set(false);
    assert_eq!(
        host.present_current_viewer_output(
            PreviewPresentationCandidate::new((), None),
            PreviewPresentationCarrier::ExternalGpu,
        ),
        FramePresentationDisposition::LostAuthority
    );
    assert_eq!(
        window_preview_state_external_texture_key(&host.window_preview_state.borrow()),
        Some("promoted-frame-one"),
        "rejection cannot replace the admitted artifact",
    );
}

#[test]
fn replacement_demand_does_not_reuse_an_earlier_frame_observation() {
    let host = workspace_host_without_preview_workers("replacement-demand-observation");
    let ticket = {
        let mut state = host.app_state.borrow_mut();
        state.seek(0).expect("previous still demand");
        let previous = state.pending_playback_frame_demand_identity().expect("demand");
        host.last_playback_frame_advance.set(Some((previous, Instant::now())));
        state.seek(0).expect("replacement still demand at the same frame");
        let ticket = state
            .playback_frame_presentation_ticket(mondrian_playback::FramePresentationQuality::Ready)
            .expect("replacement ticket");
        assert_ne!(ticket.identity(), previous);
        ticket
    };
    host.preview_service
        .synchronize_transport_intent(host.app_state.borrow().preview_transport_intent());
    seed_window_gpu_output(&host);
    let (_, output) = host
        .preview_service
        .registered_exact_current_gpu_output_artifact()
        .expect("exact retained output");
    host.window_preview_state.replace(ViewerPreviewState::Ready(
        ViewerFrameContent::ExternalTexture(output),
    ));

    assert!(matches!(
        host.present_current_viewer_output(
            PreviewPresentationCandidate::already_visible((), Some(ticket)),
            PreviewPresentationCarrier::ExternalGpu,
        ),
        FramePresentationDisposition::Presented(_)
    ));
    assert!(host.app_state.borrow().pending_playback_frame_demand_identity().is_none());
}

#[test]
fn completed_current_gpu_observation_keeps_the_visible_picture_without_a_new_delivery() {
    let host = workspace_host_without_preview_workers("completed-current-gpu-observation");
    let ticket = {
        let mut state = host.app_state.borrow_mut();
        state.seek(0).expect("bind still demand");
        state
            .playback_frame_presentation_ticket(mondrian_playback::FramePresentationQuality::Ready)
            .expect("current untimed demand")
    };
    host.preview_service
        .synchronize_transport_intent(host.app_state.borrow().preview_transport_intent());
    seed_window_gpu_output(&host);
    let (_, output) = host
        .preview_service
        .registered_exact_current_gpu_output_artifact()
        .expect("exact prepared output");
    host.window_preview_state.replace(ViewerPreviewState::Ready(
        ViewerFrameContent::ExternalTexture(output),
    ));
    // The physical slot already contains the exact artifact. Complete the
    // original demand once before observing that same current output again.
    host.last_playback_frame_advance.set(Some((ticket.identity(), Instant::now())));
    assert!(matches!(
        host.present_current_viewer_output(
            PreviewPresentationCandidate::already_visible((), Some(ticket)),
            PreviewPresentationCarrier::ExternalGpu,
        ),
        FramePresentationDisposition::Presented(_)
    ));
    assert!(host.app_state.borrow().pending_playback_frame_demand_identity().is_none());
    let evidence = host.app_state.borrow().playback_evidence_report();
    let ViewerPreviewState::Ready(ViewerFrameContent::ExternalTexture(visible)) =
        host.window_preview_state.borrow().clone()
    else {
        panic!("original publication must remain Ready");
    };
    host.preview_dirty.set(false);
    host.model_refresh.set(ModelRefresh::Clean);
    for _ in 0..2 {
        assert_eq!(
            host.present_current_viewer_output(
                PreviewPresentationCandidate::already_visible((), None),
                PreviewPresentationCarrier::ExternalGpu,
            ),
            FramePresentationDisposition::NoDemand,
            "observing the same admitted picture cannot invent a second publication",
        );
        assert!(matches!(
            &*host.window_preview_state.borrow(),
            ViewerPreviewState::Ready(ViewerFrameContent::ExternalTexture(frame))
                if frame == &visible
        ));
        assert!(
            !host.has_pending_ui_refresh(),
            "unchanged pixels cannot schedule another surface repaint"
        );
        assert_eq!(host.app_state.borrow().playback_evidence_report(), evidence);
    }
    host.app_state.borrow_mut().set_playback_frame_running(7);
    let replacement = host
        .app_state
        .borrow()
        .pending_playback_frame_demand_identity()
        .expect("replacement demand");
    assert_eq!(
        host.present_current_viewer_output(
            PreviewPresentationCandidate::already_visible((), None),
            PreviewPresentationCarrier::ExternalGpu,
        ),
        FramePresentationDisposition::LostAuthority,
        "a ticketless observation cannot consume the replacement demand",
    );
    assert_eq!(
        host.app_state.borrow().pending_playback_frame_demand_identity(),
        Some(replacement),
    );
    assert!(matches!(
        &*host.window_preview_state.borrow(),
        ViewerPreviewState::Stale(_)
    ));
}

#[test]
fn scopes_panel_requires_canonical_program_without_changing_playback_quality() {
    let mut state = workspace_app_state_with_timed_solid();
    let sequence = state.active_sequence_mut_uncommitted().expect("Sequence");
    sequence.video_tracks[0].clips[0].is_disabled = false;
    sequence.settings.resolution = mondrian_core::Resolution { width: 3840, height: 2160 };
    sequence.settings.preview.resolution_scale = 0.5;
    state.seek(4).expect("bind still");
    state.observe_execution_resource_pressure(
        crate::app::execution_resource_coordination::ExecutionResourcePressure::Critical,
    );
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        temp_preferences_path("scopes-canonical-program"),
    );
    let quality = host.app_state.borrow().playback_preview_resolution_scale();
    assert_eq!(quality, mondrian_playback::PreviewResolutionScale::Quarter);
    for (analysis_active, expected) in [
        (false, (480, 270)),
        (true, (3840, 2160)),
        (false, (480, 270)),
    ] {
        if host.is_panel_active(PanelKind::Scopes) != analysis_active {
            host.root
                .try_handle_shell_action(
                    Action::TogglePanel(PanelKind::Scopes),
                    &NoopPlatformService,
                    None,
                )
                .expect("toggle analysis panel");
        }
        assert_eq!(host.is_panel_active(PanelKind::Scopes), analysis_active);
        let PreviewGpuFrameState::Ready(frame) = host.gpu_preview_frame_for_current_state() else {
            panic!("solid panel frame must resolve");
        };
        assert_eq!((frame.width, frame.height), expected);
        assert_eq!(
            host.app_state.borrow().playback_preview_resolution_scale(),
            quality
        );
    }
}

mod openfx;
mod project_delivery;

#[test]
fn settled_gpu_model_projection_keeps_the_admitted_picture_without_republishing() {
    let mut state = workspace_app_state_with_timed_solid();
    state.active_sequence_mut_uncommitted().expect("Sequence").video_tracks[0].clips[0]
        .is_disabled = false;
    state.seek(4).expect("bind still picture");
    let host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        temp_preferences_path("settled-gpu-model-projection"),
    );
    let PreviewGpuFrameState::Ready(frame) = host.gpu_preview_frame_for_current_state() else {
        panic!("generated solid must have a ready GPU execution plan");
    };
    let presentation = ViewerExternalTexturePresentation::full_frame(frame.width, frame.height)
        .expect("valid presentation");
    assert!(matches!(
        host.set_external_viewer_frame(&frame, "settled-model-output", presentation),
        FramePresentationDisposition::Presented(_)
    ));
    assert!(host.app_state.borrow().pending_playback_frame_demand_identity().is_none());
    let evidence = host.app_state.borrow().playback_evidence_report();
    host.model_refresh.set(ModelRefresh::Clean);
    host.preview_dirty.set(false);

    for iteration in 0..10 {
        host.refresh_window_preview_state();
        assert!(
            matches!(
                &*host.window_preview_state.borrow(),
                ViewerPreviewState::Ready(ViewerFrameContent::ExternalTexture(frame))
                    if frame.key == "settled-model-output"
            ),
            "projection iteration {iteration}: state {:?}, demand {:?}",
            std::mem::discriminant(&*host.window_preview_state.borrow()),
            host.app_state.borrow().pending_playback_frame_demand_identity()
        );
        assert!(!host.has_pending_ui_refresh());
        assert_eq!(host.app_state.borrow().playback_evidence_report(), evidence);
    }
}

#[test]
fn reused_gpu_model_projection_preserves_the_window_presentation_ticket() {
    let mut state = workspace_app_state_with_timed_solid();
    state.active_sequence_mut_uncommitted().expect("Sequence").video_tracks[0].clips[0]
        .is_disabled = false;
    state.seek(4).expect("bind still picture");
    let logical_extent = state.active_sequence().expect("Sequence").settings.resolution;
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        temp_preferences_path("reused-gpu-model-projection"),
    );
    // Reuse requires the same raster contract. Realtime admission may
    // change Viewer scale on minimum-memory machines; the real Scopes
    // consumer retains the canonical full-resolution Program instead.
    if !host.is_panel_active(PanelKind::Scopes) {
        host.root
            .try_handle_shell_action(
                Action::TogglePanel(PanelKind::Scopes),
                &NoopPlatformService,
                None,
            )
            .expect("open canonical Program consumer");
    }
    let PreviewGpuFrameState::Ready(frame) = host.gpu_preview_frame_for_current_state() else {
        panic!("generated solid must have a ready GPU execution plan");
    };
    assert_eq!(
        (frame.width, frame.height),
        (logical_extent.width, logical_extent.height)
    );
    let presentation = ViewerExternalTexturePresentation::full_frame(frame.width, frame.height)
        .expect("valid presentation");
    assert!(matches!(
        host.set_external_viewer_frame(&frame, "reused-model-output", presentation),
        FramePresentationDisposition::Presented(_)
    ));
    host.app_state.borrow_mut().play().expect("prime playback of the same solid");
    host.app_state.borrow().observe_execution_resource_pressure(
        crate::app::execution_resource_coordination::ExecutionResourcePressure::Critical,
    );
    let demand = host
        .app_state
        .borrow()
        .pending_playback_frame_demand_identity()
        .expect("new playback demand");
    let projection = {
        let state = host.app_state.borrow();
        host.preview_service.presentation(
            state.preview_frame_execution_request(Instant::now()),
            PreviewPresentationCarrier::ExternalGpu,
        )
    };
    let PreviewPresentationState::Ready(candidate) = projection else {
        panic!("static solid must reuse its semantically identical GPU output");
    };
    assert_eq!(
        candidate.presentation_ticket().map(|ticket| ticket.identity()),
        Some(demand)
    );
    let evidence = host.app_state.borrow().playback_evidence_report();
    host.refresh_window_preview_state();
    assert_eq!(
        host.app_state.borrow().pending_playback_frame_demand_identity(),
        Some(demand),
        "model projection cannot complete GPU delivery before Window validates its physical slot",
    );
    assert_eq!(host.app_state.borrow().playback_evidence_report(), evidence);
    assert!(matches!(
        &*host.window_preview_state.borrow(),
        ViewerPreviewState::Stale(ViewerFrameContent::ExternalTexture(frame))
            if frame.key == "reused-model-output"
    ));
    let PreviewGpuFrameState::Current(candidate) = host.gpu_preview_frame_for_current_state()
    else {
        panic!("the GPU owner must receive the current reused output");
    };
    assert_eq!(
        candidate.presentation_ticket().map(|ticket| ticket.identity()),
        Some(demand)
    );
    assert!(candidate.was_already_visible());
    assert!(matches!(
        host.present_current_viewer_output(candidate, PreviewPresentationCarrier::ExternalGpu),
        FramePresentationDisposition::Presented(_)
    ));
    assert!(host.app_state.borrow().pending_playback_frame_demand_identity().is_none());
    let completed_evidence = host.app_state.borrow().playback_evidence_report();
    host.model_refresh.set(ModelRefresh::Clean);
    host.preview_dirty.set(false);
    host.refresh_window_preview_state();
    assert_eq!(
        host.app_state.borrow().playback_evidence_report(),
        completed_evidence
    );
    assert!(!host.has_pending_ui_refresh());
}

#[test]
fn changed_viewer_quality_cannot_reuse_the_old_gpu_output_or_complete_its_ticket() {
    let mut state = workspace_app_state_with_timed_solid();
    state.active_sequence_mut_uncommitted().expect("Sequence").video_tracks[0].clips[0]
        .is_disabled = false;
    state.seek(4).expect("bind still picture");
    let host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        temp_preferences_path("changed-quality-model-projection"),
    );
    let PreviewGpuFrameState::Ready(frame) = host.gpu_preview_frame_for_current_state() else {
        panic!("generated solid must have a ready GPU execution plan");
    };
    let presentation = ViewerExternalTexturePresentation::full_frame(frame.width, frame.height)
        .expect("valid presentation");
    assert!(matches!(
        host.set_external_viewer_frame(&frame, "previous-quality-output", presentation),
        FramePresentationDisposition::Presented(_)
    ));
    host.app_state.borrow_mut().play().expect("prime playback");
    host.app_state.borrow().observe_execution_resource_pressure(
        crate::app::execution_resource_coordination::ExecutionResourcePressure::Critical,
    );
    let demand = host
        .app_state
        .borrow()
        .pending_playback_frame_demand_identity()
        .expect("new playback demand");
    let projection = {
        let state = host.app_state.borrow();
        host.preview_service.presentation(
            state.preview_frame_execution_request(Instant::now()),
            PreviewPresentationCarrier::ExternalGpu,
        )
    };
    assert!(matches!(projection, PreviewPresentationState::Stale(_)));
    host.refresh_window_preview_state();
    assert_eq!(
        host.app_state.borrow().pending_playback_frame_demand_identity(),
        Some(demand)
    );
    let PreviewGpuFrameState::Ready(successor) = host.gpu_preview_frame_for_current_state() else {
        panic!("changed quality requires a new GPU execution plan");
    };
    assert_ne!(successor.output_key, frame.output_key);
    assert_ne!(
        (successor.width, successor.height),
        (frame.width, frame.height)
    );
    assert_eq!(
        host.app_state.borrow().pending_playback_frame_demand_identity(),
        Some(demand)
    );
}

#[test]
fn current_visible_gpu_output_reaches_its_owner_before_expiry_preflight() {
    for exact_visible in [true, false] {
        let mut state = workspace_app_state_with_timed_solid();
        state.active_sequence_mut_uncommitted().expect("Sequence").video_tracks[0].clips[0]
            .is_disabled = false;
        let host = AppUiHost::new_with_preferences_path(
            state,
            AppUiPreferences::default(),
            temp_preferences_path("current-visible-before-preflight"),
        );
        let mut submissions =
            crate::app::viewer_gpu_submission::ViewerGpuSubmissionLifecycle::<u32, ()>::new();
        let mut callbacks = Vec::new();
        while !submissions.is_at_capacity() {
            let index = submissions.active_count() as u32;
            submissions.reserve().expect("bounded slot").commit(
                index,
                Instant::now() + Duration::from_secs(60),
                |callback| callbacks.push(callback),
                || {},
            );
        }
        let active_count = submissions.active_count();
        let mut staged = crate::app::preview_execution::PreviewGpuFrameStaging::default();
        // Start the real first-frame deadline after UI and submission setup.
        // The expired successor below is driven explicitly by the test clock.
        host.app_state.borrow_mut().play().expect("prime playback");
        let PreviewGpuFrameState::Ready(frame) = host.gpu_preview_frame_for_current_state() else {
            panic!("generated solid has a real GPU plan");
        };
        let candidate_id = frame.candidate_id();
        let mut pending_candidate = Some(frame);
        for _ in 0..3 {
            assert!(crate::app_ui::window::take_window_viewer_gpu_candidate(
                &host,
                ViewerGpuPreparation::Current,
                &mut pending_candidate,
                &mut staged,
                submissions.is_at_capacity(),
            )
            .is_none());
            assert_eq!(
                pending_candidate.as_ref().expect("bounded pending owner").candidate_id(),
                candidate_id
            );
            assert_eq!(submissions.active_count(), active_count);
            assert_eq!(staged.len(), 0);
        }
        let frame = pending_candidate.take().expect("same pending frame");
        let presentation = ViewerExternalTexturePresentation::full_frame(frame.width, frame.height)
            .expect("valid presentation");
        assert!(matches!(
            host.set_external_viewer_frame(&frame, "continuous-output", presentation),
            FramePresentationDisposition::Presented(_)
        ));
        let boundary_at = {
            let mut state = host.app_state.borrow_mut();
            assert!(state.observe_video_preroll(0, 0));
            let boundary_at = state.playback_next_wake_deadline().expect("frame boundary");
            assert!(state.advance_playback_clock_at(boundary_at).requires_refresh());
            assert_eq!(state.current_frame(), 1);
            boundary_at
        };
        host.refresh_window_preview_state();
        let pending = host
            .app_state
            .borrow()
            .pending_playback_frame_demand_identity()
            .expect("new timed demand");
        host.last_playback_frame_advance.set(Some((pending, boundary_at)));
        let expired_at = boundary_at + Duration::from_secs(10);
        assert!(host
            .app_state
            .borrow()
            .playback_frame_deadline_at(expired_at)
            .is_some_and(|deadline| deadline < expired_at));
        if !exact_visible {
            host.window_preview_state.replace(ViewerPreviewState::Stale(
                ViewerFrameContent::ExternalTexture(
                    ViewerExternalTextureFrame::new_spatial(
                        "different-physical-output",
                        frame.width,
                        frame.height,
                        presentation,
                    )
                    .expect("different retained output"),
                ),
            ));
        }
        let before = host.app_state.borrow().playback_evidence_report();
        if exact_visible {
            assert_eq!(
                    host.viewer_gpu_preparation(expired_at),
                    Some(ViewerGpuPreparation::Current),
                    "expiry cannot consume a ticket before the Window can confirm continuous visibility",
                );
            assert_eq!(
                host.app_state.borrow().pending_playback_frame_demand_identity(),
                Some(pending)
            );
            assert_eq!(host.app_state.borrow().playback_evidence_report(), before);
            let Some(PreviewGpuFrameState::Current(candidate)) =
                crate::app_ui::window::take_window_viewer_gpu_candidate(
                    &host,
                    ViewerGpuPreparation::Current,
                    &mut pending_candidate,
                    &mut staged,
                    submissions.is_at_capacity(),
                )
            else {
                panic!("a full submission horizon cannot block the exact retained artifact");
            };
            assert!(candidate.was_already_visible());
            assert!(matches!(
                host.present_current_viewer_output(
                    candidate,
                    PreviewPresentationCarrier::ExternalGpu,
                ),
                FramePresentationDisposition::Presented(_)
            ));
            assert!(host.app_state.borrow().pending_playback_frame_demand_identity().is_none());
            assert_eq!(
                host.app_state.borrow().playback_evidence_report().deliveries.late,
                before.deliveries.late
            );
        } else {
            assert_eq!(
                host.viewer_gpu_preparation(expired_at),
                Some(ViewerGpuPreparation::Successor),
                "expiring the current ticket should admit the adjacent frame in the same turn"
            );
            assert!(host.app_state.borrow().pending_playback_frame_demand_identity().is_none());
            assert_eq!(
                host.app_state.borrow().playback_evidence_report().deliveries.late,
                before.deliveries.late + 1,
                "a different artifact keeps the ordinary expiry contract"
            );
            let app = host.app_state.borrow();
            let successor = app
                .preview_successor_execution_request(expired_at)
                .expect("ticketless adjacent preparation");
            assert!(successor.snapshot().transport().demand().is_none());
            assert_eq!(
                successor.snapshot().transport().current_frame(),
                app.current_frame() + 1
            );
        }
        assert_eq!(submissions.active_count(), active_count);
        assert!(matches!(
            submissions.reserve(),
            Err(
                crate::app::viewer_gpu_submission::ViewerGpuSubmissionAdmissionError::Backpressured
            )
        ));
        assert!(pending_candidate.is_none());
        assert_eq!(staged.len(), 0);
        assert_eq!(callbacks.len(), active_count);
    }
}

#[test]
fn settled_gpu_preparation_does_not_self_schedule_preview_refresh() {
    let host = workspace_host_without_preview_workers("settled-gpu-preparation");
    let ticket = {
        let mut state = host.app_state.borrow_mut();
        state.seek(0).expect("bind still demand");
        state
            .playback_frame_presentation_ticket(mondrian_playback::FramePresentationQuality::Ready)
            .expect("current ticket")
    };
    seed_window_gpu_output(&host);
    assert!(matches!(
        host.present_current_viewer_output(
            PreviewPresentationCandidate::new((), Some(ticket)),
            PreviewPresentationCarrier::ExternalGpu,
        ),
        FramePresentationDisposition::Presented(_)
    ));
    assert!(host.app_state.borrow().pending_playback_frame_demand_identity().is_none());
    let before = window_preview_state_external_texture_key(&host.window_preview_state.borrow())
        .expect("visible GPU output")
        .to_owned();
    host.model_refresh.set(ModelRefresh::Clean);
    host.preview_dirty.set(false);

    for _ in 0..1_000 {
        assert_eq!(host.viewer_gpu_preparation(Instant::now()), None);
        assert!(
            !host.has_pending_ui_refresh(),
            "no candidate can require another redraw"
        );
        assert!(matches!(
            &*host.window_preview_state.borrow(),
            ViewerPreviewState::Ready(ViewerFrameContent::ExternalTexture(frame))
                if frame.key == before
        ));
    }
    assert!(host.preview_service.has_retained_gpu_output());
}

#[test]
fn demand_free_current_gpu_output_does_not_self_schedule_preview_refresh() {
    let host = workspace_host_without_preview_workers("demand-free-gpu-idempotence");
    {
        let mut state = host.app_state.borrow_mut();
        if let Some(ticket) = state
            .playback_frame_presentation_ticket(mondrian_playback::FramePresentationQuality::Ready)
        {
            assert!(state.complete_frame_presentation(ticket, Instant::now()).is_some());
        }
    }
    host.preview_service
        .synchronize_transport_intent(host.app_state.borrow().preview_transport_intent());
    seed_window_gpu_output(&host);
    let (_, output) = host
        .preview_service
        .registered_exact_current_gpu_output_artifact()
        .expect("exact registered output");
    host.window_preview_state.replace(ViewerPreviewState::Ready(
        ViewerFrameContent::ExternalTexture(output),
    ));
    host.preview_dirty.set(false);
    for _ in 0..2 {
        assert_eq!(
            host.present_current_viewer_output(
                PreviewPresentationCandidate::new((), None),
                PreviewPresentationCarrier::ExternalGpu,
            ),
            FramePresentationDisposition::NoDemand
        );
        assert!(
            !host.preview_dirty.get(),
            "unchanged physical output must not self-schedule"
        );
    }
}

#[test]
fn gpu_current_without_exact_preview_artifact_cannot_publish_widget_history() {
    let host = workspace_host_without_preview_workers("gpu-current-missing-artifact");
    let ticket = {
        let mut state = host.app_state.borrow_mut();
        state.seek(0).expect("bind demand");
        state
            .playback_frame_presentation_ticket(mondrian_playback::FramePresentationQuality::Ready)
            .expect("ticket")
    };
    let old = ViewerExternalTextureFrame::new_spatial(
        "old-widget-only",
        1,
        1,
        ViewerExternalTexturePresentation::full_frame(1, 1).expect("presentation"),
    )
    .expect("frame");
    host.window_preview_state.replace(ViewerPreviewState::Ready(
        ViewerFrameContent::ExternalTexture(old),
    ));
    assert_eq!(
        host.present_current_viewer_output(
            PreviewPresentationCandidate::new((), Some(ticket)),
            PreviewPresentationCarrier::ExternalGpu,
        ),
        FramePresentationDisposition::OutputRejected
    );
}

#[test]
fn retiring_old_widget_artifact_preserves_same_semantic_replacement() {
    let host = workspace_host_without_preview_workers("gpu-promoted-artifact-retirement");
    let key = crate::app::preview_execution::PreviewOutputKey::new(
        mondrian_core::types::SequenceId::new(),
        1,
        1,
        crate::app::preview_execution::PreviewSemanticIdentity::from_test_fingerprint([20; 32]),
    );
    let output = |name| {
        ViewerExternalTextureFrame::new_spatial(
            name,
            1,
            1,
            ViewerExternalTexturePresentation::full_frame(1, 1).expect("presentation"),
        )
        .expect("frame")
    };
    host.preview_service.register_gpu_output(key.clone(), output("replacement"));
    host.window_preview_state.replace(ViewerPreviewState::Ready(
        ViewerFrameContent::ExternalTexture(output("retired")),
    ));
    assert!(host.clear_external_viewer_frame_for_artifact(&key, "retired"));
    assert!(host.has_external_viewer_frame_artifact(&key, "replacement"));
    assert!(matches!(
        &*host.window_preview_state.borrow(),
        ViewerPreviewState::Loading
    ));
    let (next, changed, was_visible) = host
        .prepared_current_window_preview(PreviewPresentationCarrier::ExternalGpu)
        .expect("the new exact artifact survives old physical retirement");
    assert_eq!(
        window_preview_state_external_texture_key(&next),
        Some("replacement")
    );
    assert!(changed);
    assert!(!was_visible);
}

#[test]
fn exact_gpu_artifact_revocation_clears_its_visible_widget_projection() {
    let host = workspace_host_without_preview_workers("exact-gpu-artifact-revocation");
    let key = crate::app::preview_execution::PreviewOutputKey::new(
        mondrian_core::types::SequenceId::new(),
        1,
        1,
        crate::app::preview_execution::PreviewSemanticIdentity::from_test_fingerprint([8; 32]),
    );
    let output = ViewerExternalTextureFrame::new_spatial(
        "window-gpu:submission:7",
        1,
        1,
        ViewerExternalTexturePresentation::full_frame(1, 1).expect("valid external presentation"),
    )
    .expect("valid external frame");
    host.preview_service.register_gpu_output(key.clone(), output.clone());
    host.window_preview_state.replace(ViewerPreviewState::Ready(
        ViewerFrameContent::ExternalTexture(output),
    ));

    host.model_refresh.set(ModelRefresh::Clean);
    host.preview_dirty.set(false);
    assert!(!host.has_pending_ui_refresh());
    assert!(
        !host.clear_external_viewer_frame_for_artifact(&key, "window-gpu:submission:older"),
        "a different physical submission must not revoke the current artifact"
    );
    assert!(matches!(
        &*host.window_preview_state.borrow(),
        ViewerPreviewState::Ready(ViewerFrameContent::ExternalTexture(frame))
            if frame.key == "window-gpu:submission:7"
    ));

    assert!(
        !host.has_pending_ui_refresh(),
        "retirement of another submission cannot repaint the retained picture"
    );
    assert!(host.clear_external_viewer_frame_for_artifact(&key, "window-gpu:submission:7"));
    assert!(
        host.has_pending_ui_refresh(),
        "exact revocation must repaint even without a new Ready frame"
    );
    assert!(!host.preview_service.has_retained_gpu_output());
    assert!(matches!(
        &*host.window_preview_state.borrow(),
        ViewerPreviewState::Loading
    ));
}

#[test]
fn presented_priming_frame_does_not_block_ticketless_successor_preparation() {
    let mut state = workspace_app_state_with_timed_solid();
    state.play().expect("prime playback");
    let ticket = state
        .playback_frame_presentation_ticket(mondrian_playback::FramePresentationQuality::Ready)
        .expect("priming current ticket");
    assert!(state.complete_frame_presentation(ticket, Instant::now()).is_some());
    assert!(state.pending_playback_frame_demand_identity().is_none());
    assert!(state.preview_successor_execution_request(Instant::now()).is_some());
    let host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        temp_preferences_path("priming-successor"),
    );
    assert_eq!(
        host.viewer_gpu_preparation(Instant::now()),
        Some(ViewerGpuPreparation::Successor)
    );
    assert!(
        !host.preflight_viewer_gpu_presentation(Some(ticket)),
        "consumed current ticket must remain invalid"
    );
}

#[test]
fn paused_window_projection_cannot_consume_the_gpu_presentation_ticket() {
    let mut state = workspace_app_state_with_timed_solid();
    state.active_sequence_mut_uncommitted().expect("Sequence").video_tracks[0].clips[0]
        .is_disabled = false;
    state.seek(4).expect("bind persistent picture");
    let ticket = state.pending_playback_frame_demand_identity().expect("pending picture");
    let host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        temp_preferences_path("paused-gpu-ticket"),
    );
    host.refresh_window_preview_state();
    assert_eq!(
        host.app_state.borrow().pending_playback_frame_demand_identity(),
        Some(ticket),
        "CPU model projection must not settle the picture before the Window GPU owner submits it",
    );
    assert!(host.preflight_pending_viewer_gpu_presentation(Instant::now()));
    assert!(!matches!(
        &*host.window_preview_state.borrow(),
        ViewerPreviewState::Ready(ViewerFrameContent::Raster(_)),
    ));
}

#[test]
fn author_edit_replaces_consumed_paused_picture_without_seeking() {
    use crate::app::product_action::{
        TrackAuthorControl, TrackProductAction, TrackSetAuthorControlPayload,
    };

    let mut state = workspace_app_state_with_timed_solid();
    state.seek(4).expect("bind still picture");
    let old = state
        .playback_frame_presentation_ticket(mondrian_playback::FramePresentationQuality::Ready)
        .expect("still ticket");
    let before = state.playback_diagnostic_snapshot();
    let track_id = state.active_sequence().expect("Sequence").video_tracks[0].id;
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        temp_preferences_path("paused-author-edit"),
    );
    assert!(matches!(
        host.present_transparent_viewer_output(PreviewPresentationCandidate::new((), Some(old))),
        FramePresentationDisposition::Presented(_)
    ));
    host.dispatch_editor_action(
        ProductAction::Track(TrackProductAction::SetAuthorControl(
            TrackSetAuthorControlPayload {
                track_id,
                control: TrackAuthorControl::Visibility,
                enabled: false,
            },
        ))
        .into_external_action(),
    )
    .expect("commit author edit");
    let state = host.app_state.borrow();
    let new = state
        .playback_frame_presentation_ticket(mondrian_playback::FramePresentationQuality::Ready)
        .expect("author edit must issue a new current picture");
    assert_ne!(new.identity(), old.identity());
    assert_eq!(state.playback_diagnostic_snapshot(), before);
    drop(state);
    assert_eq!(
        host.viewer_gpu_preparation(Instant::now()),
        Some(ViewerGpuPreparation::Current)
    );
    assert_eq!(
        host.present_transparent_viewer_output(PreviewPresentationCandidate::new((), Some(old))),
        FramePresentationDisposition::LostAuthority
    );
}

#[test]
fn settled_raster_observation_keeps_ready_without_reusing_the_still_ticket() {
    let mut state = workspace_app_state_with_timed_solid();
    state.seek(4).expect("bind still picture");
    let ticket = state
        .playback_frame_presentation_ticket(mondrian_playback::FramePresentationQuality::Ready)
        .expect("still ticket");
    let host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        temp_preferences_path("settled-raster-observation"),
    );
    assert!(matches!(
        host.admit_window_preview_state(Some(ticket), test_window_raster("accepted")),
        FramePresentationDisposition::Presented(_)
    ));
    assert!(host.app_state.borrow().pending_playback_frame_demand_identity().is_none());
    assert_eq!(
        host.admit_window_preview_state(None, test_window_raster("accepted")),
        FramePresentationDisposition::NoDemand
    );
    assert!(matches!(
        &*host.window_preview_state.borrow(),
        ViewerPreviewState::Ready(ViewerFrameContent::Raster(frame)) if frame.key == "accepted"
    ));
    assert_eq!(
        host.admit_window_preview_state(None, test_window_raster("unrelated")),
        FramePresentationDisposition::LostAuthority
    );
    assert!(matches!(
        &*host.window_preview_state.borrow(),
        ViewerPreviewState::Stale(ViewerFrameContent::Raster(frame)) if frame.key == "accepted"
    ));
}

#[test]
fn retired_paused_carrier_rebinds_without_reviving_its_consumed_ticket() {
    let mut state = workspace_app_state_with_timed_solid();
    state.seek(4).expect("seek still picture");
    let old = state
        .playback_frame_presentation_ticket(mondrian_playback::FramePresentationQuality::Ready)
        .expect("still ticket");
    let host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        temp_preferences_path("spatial-ticket-retirement"),
    );
    assert!(matches!(
        host.present_transparent_viewer_output(PreviewPresentationCandidate::new((), Some(old))),
        FramePresentationDisposition::Presented(_)
    ));
    assert!(host.app_state.borrow().pending_playback_frame_demand_identity().is_none());
    host.renew_still_frame_demand_after_output_retirement()
        .expect("retire old geometry");
    let new = host
        .app_state
        .borrow()
        .pending_playback_frame_demand_identity()
        .expect("replacement still ticket");
    assert_ne!(new, old.identity());
    assert_eq!(host.app_state.borrow().current_frame(), 4);
    assert!(!host.app_state.borrow().is_playing());
    assert_eq!(
        host.viewer_gpu_preparation(Instant::now()),
        Some(ViewerGpuPreparation::Current)
    );
    assert_eq!(
        host.present_transparent_viewer_output(PreviewPresentationCandidate::new((), Some(old))),
        FramePresentationDisposition::LostAuthority
    );
    assert_eq!(
        host.app_state.borrow().pending_playback_frame_demand_identity(),
        Some(new)
    );
}

#[test]
fn paused_untimed_current_output_completes_through_window_presentation_authority() {
    let host = workspace_host_without_preview_workers("paused-current-authority");
    let ticket = {
        let mut state = host.app_state.borrow_mut();
        state.set_playback_frame_running(4);
        state.pause().expect("pause");
        state
            .playback_frame_presentation_ticket(mondrian_playback::FramePresentationQuality::Ready)
            .expect("paused current demand")
    };
    assert_eq!(ticket.deadline(), None);
    seed_window_gpu_output(&host);
    host.window_preview_state.replace(test_window_raster("retained-current"));

    let disposition = host.present_current_viewer_output(
        PreviewPresentationCandidate::new((), Some(ticket)),
        PreviewPresentationCarrier::CpuRaster,
    );

    assert!(matches!(
        disposition,
        FramePresentationDisposition::Presented(completion)
            if completion.delivery().kind()
                == mondrian_playback::FrameDeliveryKind::Ready
    ));
    assert!(
        host.app_state.borrow().pending_playback_frame_demand_identity().is_none(),
        "the paused untimed demand must not remain permanently Loading"
    );
    assert!(matches!(
        &*host.window_preview_state.borrow(),
        ViewerPreviewState::Ready(_)
    ));
    assert!(!host.preview_service.has_retained_gpu_output());
}

#[test]
fn transparent_canvas_completes_its_bound_window_demand() {
    let host = workspace_host_without_preview_workers("transparent-authority");
    let ticket = {
        let mut state = host.app_state.borrow_mut();
        state.set_playback_frame_running(4);
        state.pause().expect("pause");
        state
            .playback_frame_presentation_ticket(mondrian_playback::FramePresentationQuality::Ready)
            .expect("transparent demand")
    };
    seed_window_gpu_output(&host);

    let disposition =
        host.present_transparent_viewer_output(PreviewPresentationCandidate::new((), Some(ticket)));

    assert!(matches!(
        disposition,
        FramePresentationDisposition::Presented(completion)
            if completion.delivery().kind()
                == mondrian_playback::FrameDeliveryKind::Ready
    ));
    assert!(matches!(
        &*host.window_preview_state.borrow(),
        ViewerPreviewState::Transparent
    ));
    assert!(host.app_state.borrow().pending_playback_frame_demand_identity().is_none());
    assert!(!host.preview_service.has_retained_gpu_output());

    host.preview_dirty.set(false);
    for _ in 0..3 {
        assert!(matches!(
            host.admit_window_preview_state(None, ViewerPreviewState::Transparent),
            FramePresentationDisposition::NoDemand
        ));
        assert!(matches!(
            &*host.window_preview_state.borrow(),
            ViewerPreviewState::Transparent
        ));
        assert!(
            !host.preview_dirty.get(),
            "a gap must settle without a redraw loop"
        );
    }
}

#[test]
fn superseded_window_candidate_cannot_complete_the_replacement_demand() {
    let host = workspace_host_without_preview_workers("superseded-candidate");
    let ticket_a = {
        let mut state = host.app_state.borrow_mut();
        state.set_playback_frame_running(4);
        state
            .playback_frame_presentation_ticket(mondrian_playback::FramePresentationQuality::Ready)
            .expect("candidate A demand")
    };
    let replacement_identity = {
        let mut state = host.app_state.borrow_mut();
        state.set_playback_frame_running(7);
        state.pending_playback_frame_demand_identity().expect("replacement demand B")
    };
    host.window_preview_state.replace(test_window_raster("candidate-a"));

    let disposition = host.present_current_viewer_output(
        PreviewPresentationCandidate::new((), Some(ticket_a)),
        PreviewPresentationCarrier::CpuRaster,
    );

    assert_eq!(disposition, FramePresentationDisposition::LostAuthority);
    assert_eq!(
        host.app_state.borrow().pending_playback_frame_demand_identity(),
        Some(replacement_identity)
    );
    assert!(matches!(
        &*host.window_preview_state.borrow(),
        ViewerPreviewState::Stale(_)
    ));
    assert_eq!(
        host.app_state.borrow().playback_evidence_report().deliveries.ready,
        0
    );
}

#[test]
fn late_window_raster_never_replaces_the_authorized_output() {
    let host = workspace_host_without_preview_workers("late-raster");
    let ticket = {
        let mut state = host.app_state.borrow_mut();
        state.set_playback_frame_running(4);
        state
            .playback_frame_presentation_ticket(mondrian_playback::FramePresentationQuality::Ready)
            .expect("timed raster demand")
    };
    host.window_preview_state.replace(test_window_raster("authorized-old"));
    let late = test_window_raster("late-new");

    let disposition = host.admit_window_preview_state_at(
        Some(ticket),
        late,
        Instant::now() + Duration::from_secs(10),
    );

    assert!(matches!(
        disposition,
        FramePresentationDisposition::DroppedLate(completion)
            if completion.delivery().kind()
                == mondrian_playback::FrameDeliveryKind::Late
    ));
    let ViewerPreviewState::Stale(ViewerFrameContent::Raster(frame)) =
        &*host.window_preview_state.borrow()
    else {
        panic!("the previously authorized raster must remain stale-visible");
    };
    assert_eq!(frame.key, "authorized-old");
    assert_eq!(
        host.app_state.borrow().playback_evidence_report().deliveries.late,
        1
    );
}

#[test]
fn repeated_demand_free_current_output_does_not_self_schedule_preview_refresh() {
    let host = workspace_host_without_preview_workers("demand-free-current-idempotence");
    {
        let mut state = host.app_state.borrow_mut();
        if let Some(ticket) = state
            .playback_frame_presentation_ticket(mondrian_playback::FramePresentationQuality::Ready)
        {
            assert!(
                state.complete_frame_presentation(ticket, Instant::now()).is_some(),
                "fixture demand must be settled before testing demand-free publication"
            );
        }
    }
    host.window_preview_state.replace(test_window_raster("already-current"));
    host.preview_dirty.set(false);

    for _ in 0..2 {
        let disposition = host.present_current_viewer_output(
            PreviewPresentationCandidate::new((), None),
            PreviewPresentationCarrier::CpuRaster,
        );
        assert_eq!(disposition, FramePresentationDisposition::NoDemand);
        assert!(
            !host.preview_dirty.get(),
            "an idempotent Current projection must not create a repaint loop"
        );
    }
}

#[test]
fn per_frame_viewer_projection_does_not_reapply_preview_runtime_policy() {
    let host = workspace_host_without_preview_workers("viewer-resource-owner-boundary");
    let before = host.preview_service.diagnostics().resource_decision_applications;
    let expected = host.app_state.borrow().execution_resource_decision().preview.viewer_gpu;
    let mut owner = RecordingPreviewViewerGpuResourceOwner::default();

    host.apply_preview_execution_resource_decision(&mut owner);

    assert_eq!(owner.grant, Some(expected.grant));
    assert_eq!(
        owner.clear_idle_calls.get(),
        usize::from(expected.clear_idle)
    );
    assert_eq!(
        host.preview_service.diagnostics().resource_decision_applications,
        before,
        "per-frame Viewer projection must not reconfigure Preview scheduling or caches"
    );
}

fn poll_host_background_tasks_until_imports_idle(host: &mut AppUiHost) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while host.app_state().pending_media_import_batches() > 0 {
        host.poll_background_tasks(Rect::new(0.0, 0.0, 1280.0, 720.0));
        if host.app_state().pending_media_import_batches() == 0 {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for host background media import"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn poll_host_background_tasks_until(
    host: &mut AppUiHost,
    description: &str,
    condition: impl Fn(&AppState) -> bool,
) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        if condition(&host.app_state()) {
            return;
        }
        host.poll_background_tasks(Rect::new(0.0, 0.0, 1280.0, 720.0));
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {description}"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn poll_host_until_project_close_finishes(host: &mut AppUiHost) -> bool {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut quit_requested = false;
    while host.quiescing_close_action.is_some() {
        let outcome = host.poll_background_tasks(Rect::new(0.0, 0.0, 1280.0, 720.0));
        quit_requested |= outcome.quit_requested;
        assert!(
            Instant::now() < deadline,
            "timed out waiting for Project close"
        );
        std::thread::yield_now();
    }
    quit_requested
}

#[test]
fn workspace_layout_exposes_viewer_gpu_presentation_geometry() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut host = AppUiHost::new_with_preferences_path(
        workspace_app_state(),
        AppUiPreferences::default(),
        temp_preferences_path("viewer-presentation-geometry"),
    );
    let bounds = Rect::new(0.0, 0.0, 1408.0, 736.0);
    host.refresh_if_dirty(bounds);
    TreeWalker::layout(host.active_root_mut(), bounds);

    let geometry = host
        .viewer_presentation_geometry(1.0)
        .expect("laid out workspace Viewer should expose GPU presentation geometry");

    assert!(geometry.presentation.output_width > 0);
    assert!(geometry.presentation.output_height > 0);
    assert!(geometry.visible_rect.width > 0.0);
    assert!(geometry.visible_rect.height > 0.0);
    let retina = host.viewer_presentation_geometry(2.0).expect("Retina Viewer geometry");
    assert_eq!(retina.visible_rect, geometry.visible_rect);
    assert_eq!(
        retina.presentation.output_width,
        geometry.presentation.output_width * 2
    );
    assert_eq!(
        retina.presentation.output_height,
        geometry.presentation.output_height * 2
    );
    assert_eq!(
        retina.presentation.normalized_source_rect(),
        geometry.presentation.normalized_source_rect()
    );
}

#[test]
fn editor_action_error_without_status_hint_surfaces_in_status_bar_state() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut host = AppUiHost::new_with_preferences_path(
        AppState::new(),
        AppUiPreferences::default(),
        temp_preferences_path("action-error-status"),
    );

    let err = host
        .dispatch_editor_action(Action::Custom {
            namespace: crate::app::ui_actions::TIMELINE_NAMESPACE.to_owned(),
            name: "unknown".to_owned(),
            payload: serde_json::Value::Null,
        })
        .expect_err("unknown registered UI action should fail");

    let state = host.app_state();
    let (message, is_error) = state.status_hint().expect("status hint");
    assert!(*is_error);
    assert!(crate::app_ui::localization::chinese_product_message(message).contains("操作失败"));
    assert!(
        crate::app_ui::localization::chinese_product_message(message)
            .contains("unknown app UI action")
    );
    assert!(err.to_string().contains("unknown app UI action"));
    let english =
        crate::app_ui::localization::Localizer::new(crate::app_ui::localization::AppUiLocale::EnUs)
            .expect("English");
    let text = english.message(message);
    assert!(text.contains("Action failed"));
    assert!(text.contains("Workflow step failed"));
    assert!(text.contains("unknown app UI action"));
    assert!(!text.contains("工作流步骤失败"));
}

#[test]
fn repeated_specific_error_keeps_its_context_and_deduplicates_history() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut host = AppUiHost::new_with_preferences_path(
        AppState::new(),
        AppUiPreferences::default(),
        temp_preferences_path("repeated-specific-error"),
    );
    let generation = host.app_state().project_author_generation();
    let mut first = None;
    for _ in 0..2 {
        host.dispatch_editor_action(Action::ImportMedia(vec![PathBuf::from("")]))
            .expect_err("empty import");
        let state = host.app_state();
        let hint = state.status_hint().cloned().expect("specific error");
        assert_eq!(hint.0.id, "status-import-failed");
        assert!(hint.1);
        let english = crate::app_ui::localization::Localizer::new(
            crate::app_ui::localization::AppUiLocale::EnUs,
        )
        .expect("English")
        .message(&hint.0);
        assert!(english.contains("Import failed"));
        assert!(english.contains("Choose a media file"));
        if let Some(first) = &first {
            assert_eq!(&hint, first);
        } else {
            first = Some(hint);
        }
        assert_eq!(state.status_log().len(), 1);
        assert_eq!(state.project_author_generation(), generation);
    }
    // A new action which publishes nothing must replace the stale prior error.
    host.dispatch_editor_action(Action::Custom {
        namespace: crate::app::ui_actions::TIMELINE_NAMESPACE.to_owned(),
        name: "unknown".to_owned(),
        payload: serde_json::Value::Null,
    })
    .expect_err("unknown action");
    let state = host.app_state();
    assert_eq!(
        state.status_hint().expect("fallback").0.id,
        "status-action-failed"
    );
    assert_eq!(state.status_log().len(), 2);
    assert_eq!(state.project_author_generation(), generation);
}

#[test]
fn error_fallback_requires_a_current_error_publication() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    for case in ["same-error", "stale-error", "cleared", "success"] {
        let mut state = AppState::new();
        let specific = AppMessage::new("status-import-failed")
            .with_message("reason", AppMessage::new("reason-empty-media-path"));
        state.set_status_hint(specific.clone(), true);
        let host = AppUiHost::new_with_preferences_path(
            state,
            AppUiPreferences::default(),
            temp_preferences_path(&format!("error-publication-{case}")),
        );
        let previous = host.app_state().status_publication_id();
        let generation = host.app_state().project_author_generation();
        match case {
            "same-error" => host.app_state.borrow_mut().set_status_hint(specific.clone(), true),
            "cleared" => host.app_state.borrow_mut().clear_status_hint(),
            "success" => host
                .app_state
                .borrow_mut()
                .set_status_hint(AppMessage::new("status-saved"), false),
            "stale-error" => {}
            _ => unreachable!("fixed test matrix"),
        }
        host.set_unreported_action_error_status(
            previous,
            &mondrian_core::MondrianError::Other(anyhow::anyhow!("unreported failure")),
        );
        let state = host.app_state();
        let (message, is_error) = state.status_hint().expect("error");
        assert!(*is_error);
        assert_eq!(
            message.id,
            if case == "same-error" {
                "status-import-failed"
            } else {
                "status-action-failed"
            }
        );
        if case == "same-error" {
            assert_eq!(message, &specific);
            assert_eq!(state.status_log().len(), 1);
        }
        assert_eq!(state.project_author_generation(), generation);
    }
}

#[test]
fn editor_action_error_keeps_specific_status_hint_from_app_state() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut state = AppState::new();
    state.set_status_hint(
        AppMessage::new("status-opaque-detail").with_text("detail", "Previous failure"),
        true,
    );
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        temp_preferences_path("action-specific-error-status"),
    );

    let _ = host
        .dispatch_editor_action(Action::ImportMedia(vec![PathBuf::from("")]))
        .expect_err("empty import should fail");

    let state = host.app_state();
    let (message, is_error) = state.status_hint().expect("status hint");
    assert!(*is_error);
    assert_ne!(
        message,
        &AppMessage::new("status-opaque-detail").with_text("detail", "Previous failure")
    );
    assert!(crate::app_ui::localization::chinese_product_message(message).contains("导入失败"));
}

fn saved_workspace_app_state(name: &str) -> AppState {
    let mut state = AppState::new();
    let project_file = temp_preferences_path(name).with_extension("mdp");
    state
        .create_new_project_at(
            project_file,
            "Edit",
            1920,
            1080,
            mondrian_core::Rational::FPS_2997,
        )
        .expect("project should be created");
    let sequence_id = state.active_sequence_id().expect("active Sequence");
    state
        .rename_sequence(sequence_id, "Changed")
        .expect("rename through author transaction");
    state
}

fn create_project_file(name: &str) -> PathBuf {
    let project_file = temp_preferences_path(name).with_extension("mdp");
    let mut state = AppState::new();
    state
        .create_new_project_at(
            project_file.clone(),
            name,
            1920,
            1080,
            mondrian_core::Rational::FPS_2997,
        )
        .expect("project should be created");
    project_file
}

fn cleanup_project_file(project_file: &Path) {
    let _ = std::fs::remove_file(project_file);
    let runtime_roots =
        crate::app::project_runtime::project_runtime_roots_for_path_for_test(project_file)
            .unwrap_or_default();
    for runtime_root in runtime_roots {
        let _ = std::fs::remove_dir_all(runtime_root);
    }
}

fn write_minimal_wav(path: &Path) {
    let sample_rate = 8_000u32;
    let channels = 1u16;
    let bits_per_sample = 16u16;
    let samples = [0i16; 16];
    let data_size = (samples.len() * std::mem::size_of::<i16>()) as u32;
    let byte_rate = sample_rate * channels as u32 * bits_per_sample as u32 / 8;
    let block_align = channels * bits_per_sample / 8;
    let mut bytes = Vec::with_capacity(44 + data_size as usize);

    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_size).to_le_bytes());
    bytes.extend_from_slice(b"WAVE");
    bytes.extend_from_slice(b"fmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&channels.to_le_bytes());
    bytes.extend_from_slice(&sample_rate.to_le_bytes());
    bytes.extend_from_slice(&byte_rate.to_le_bytes());
    bytes.extend_from_slice(&block_align.to_le_bytes());
    bytes.extend_from_slice(&bits_per_sample.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_size.to_le_bytes());
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }

    std::fs::write(path, bytes).expect("write wav fixture");
}

fn dispatch_ctx<'a>(
    focus: &'a mut DummyFocus,
    shortcut: &'a mut DummyShortcut,
    tooltip: &'a mut DummyTooltip,
    requests: &'a mut EventRequests,
) -> EventContext<'a> {
    event_ctx(focus, shortcut, tooltip, requests, &|_| {})
}

fn drag_first_splitter_to(root: &mut AppUiAppRoot, ratio: f32) {
    let (zone, direction) = root.dock().collect_grab_zones()[0];
    let bounds = Rect::new(0.0, 0.0, 1280.0, 720.0);
    let target = match direction {
        SplitDirection::Horizontal => Point::new(bounds.width * ratio, zone.center().y),
        SplitDirection::Vertical => Point::new(zone.center().x, bounds.height * ratio),
    };
    let mut focus = DummyFocus;
    let mut shortcut = DummyShortcut;
    let mut tooltip = DummyTooltip;
    let mut requests = EventRequests::default();
    let mut ctx = dispatch_ctx(&mut focus, &mut shortcut, &mut tooltip, &mut requests);

    assert_eq!(
        root.dock_mut().event(
            &UiEvent::MouseDown {
                position: zone.center(),
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        ),
        EventResult::Handled
    );
    assert_eq!(
        root.dock_mut().event(
            &UiEvent::MouseMove { position: target, modifiers: Modifiers::none() },
            &mut ctx,
        ),
        EventResult::Handled
    );
    assert_eq!(
        root.dock_mut().event(
            &UiEvent::MouseUp {
                position: target,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        ),
        EventResult::Handled
    );
}

fn click_root(root: &mut AppUiAppRoot, position: Point) {
    let mut focus = DummyFocus;
    let mut shortcut = DummyShortcut;
    let mut tooltip = DummyTooltip;
    let mut requests = EventRequests::default();
    let mut ctx = dispatch_ctx(&mut focus, &mut shortcut, &mut tooltip, &mut requests);
    assert_eq!(
        root.event(
            &UiEvent::MouseDown {
                position,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        ),
        EventResult::Handled
    );
    assert_eq!(
        root.event(
            &UiEvent::MouseUp {
                position,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        ),
        EventResult::Handled
    );
}

#[test]
fn host_builds_root_from_initial_app_state() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut host = AppUiHost::new(AppState::new());

    TreeWalker::layout(host.root_mut(), Rect::new(0.0, 0.0, 1280.0, 720.0));

    assert_eq!(host.mode(), AppUiMode::Startup);
    assert!(!host.root().dock().collect_grab_zones().is_empty());
    assert!(!host.app_state().has_open_project());
}

#[test]
fn startup_new_project_action_switches_to_workspace_mode() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let project_file = temp_preferences_path("startup-project").with_extension("mdp");
    let preferences_path = temp_preferences_path("startup-project-preferences");
    let platform = StartupProjectPlatform { project_file: project_file.clone() };
    let mut host = AppUiHost::new_with_preferences_path(
        AppState::new(),
        AppUiPreferences::default(),
        preferences_path.clone(),
    );
    let pending = PendingUiActions::default();

    pending.push(crate::app::ui_actions::app_shell_new_project_dialog_action());
    let commands =
        host.drain_pending_actions(&pending, Rect::new(0.0, 0.0, 1280.0, 720.0), &platform);

    assert_eq!(commands, AppUiShellCommands::default());
    assert_eq!(host.mode(), AppUiMode::Startup);
    assert!(host.startup.has_modal());
    assert!(!host.app_state().has_open_project());

    pending.push(crate::app::ui_actions::app_shell_confirm_new_project_dialog_action());
    let commands =
        host.drain_pending_actions(&pending, Rect::new(0.0, 0.0, 1280.0, 720.0), &platform);

    assert_eq!(commands, AppUiShellCommands::default());
    assert_eq!(host.mode(), AppUiMode::Workspace);
    assert!(host.viewer_presentation_geometry(1.0).is_none());
    let workspace_bounds = Rect::new(0.0, 0.0, 1408.0, 736.0);
    TreeWalker::layout(host.active_root_mut(), workspace_bounds);
    assert!(host.viewer_presentation_geometry(1.0).is_some());
    assert!(!host.startup.has_modal());
    assert!(host.app_state().has_open_project());
    assert_eq!(
        host.app_state().current_project_path(),
        Some(project_file.as_path())
    );
    assert_eq!(
        host.preferences().recent_projects,
        vec![project_file.clone()]
    );
    assert_eq!(host.startup.recent_project_count(), 1);
    assert_eq!(
        load_app_ui_preferences_from(&preferences_path).recent_projects,
        vec![project_file.clone()]
    );
    let runtime_root = host
        .app_state()
        .authoring
        .as_ref()
        .expect("created Project Session")
        .runtime_root()
        .to_path_buf();
    host.startup.set_recent_projects(Vec::new());
    host.app_state.borrow_mut().close_project().expect("close created Project");
    host.refresh_if_dirty(Rect::new(0.0, 0.0, 800.0, 480.0));
    assert_eq!(host.mode(), AppUiMode::Startup);
    assert_eq!(
        host.startup.recent_project_count(),
        1,
        "re-read recent file facts on return"
    );
    drop(host);

    let _ = std::fs::remove_file(project_file);
    let _ = std::fs::remove_file(preferences_path);
    let _ = std::fs::remove_dir_all(runtime_root);
}

#[test]
fn transport_action_drain_does_not_request_preview_refresh() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut host = AppUiHost::new_with_preferences_path(
        workspace_app_state(),
        AppUiPreferences::default(),
        temp_preferences_path("transport-preview-free-refresh"),
    );
    host.refresh_if_dirty(Rect::new(0.0, 0.0, 1280.0, 720.0));
    assert!(!host.preview_dirty.get());
    let pending = PendingUiActions::default();
    let before_render_requests = host.preview_service.diagnostics().render_requests;

    pending.push(Action::TogglePlay);
    let commands = host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );

    assert_eq!(commands, AppUiShellCommands::default());
    assert!(host.app_state().is_playing());
    assert_eq!(
        host.preview_service.diagnostics().render_requests,
        before_render_requests,
        "transport actions must update controls without synchronously requesting preview"
    );
    assert!(
        host.model_refresh.get() == ModelRefresh::Clean,
        "transport actions should not leave a full preview-backed refresh queued"
    );
}

#[test]
fn preview_presentation_refresh_keeps_shell_widget_identity_and_global_refresh_clean() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 720.0);
    let mut host = AppUiHost::new_with_preferences_path(
        workspace_app_state(),
        AppUiPreferences::default(),
        temp_preferences_path("preview-presentation-refresh-domain"),
    );
    TreeWalker::layout(host.root_mut(), bounds);
    let titlebar_id = host.root().title_bar_id_for_test();

    host.clear_external_viewer_frame();

    assert!(host.preview_dirty.get());
    assert!(
        host.model_refresh.get() == ModelRefresh::Clean,
        "Preview presentation changes must not request a global model rebuild"
    );
    host.refresh_if_dirty(bounds);

    assert!(!host.preview_dirty.get());
    assert!(host.model_refresh.get() == ModelRefresh::Clean);
    assert_eq!(
        host.root().title_bar_id_for_test(),
        titlebar_id,
        "Preview refresh must retain the persistent shell chrome tree"
    );
}

#[test]
fn transport_action_while_preview_pending_cancels_obsolete_work() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut host = workspace_host_without_preview_workers("transport-cancel-preview-work");
    host.refresh_if_dirty(Rect::new(0.0, 0.0, 1280.0, 720.0));
    assert!(!host.preview_dirty.get());
    host.preview_service.seed_pending_preview_work_for_test();
    let before_render_requests = host.preview_service.diagnostics().render_requests;
    assert_eq!(
        host.preview_service.diagnostics().scheduler.pending_requests,
        1
    );
    assert_eq!(
        host.preview_service.diagnostics().worker_queue.queued_jobs,
        1
    );

    let pending = PendingUiActions::default();
    pending.push(Action::Play);
    let commands = host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );

    assert_eq!(commands, AppUiShellCommands::default());
    assert!(host.app_state().is_playing());
    let diagnostics = host.preview_service.diagnostics();
    assert_eq!(diagnostics.interactive_cancel_requests, 1);
    assert_eq!(diagnostics.interactive_cancel_scheduler_requests, 1);
    assert_eq!(diagnostics.interactive_cancel_queued_jobs, 1);
    assert_eq!(diagnostics.queue_canceled_jobs, 1);
    assert_eq!(diagnostics.scheduler.pending_requests, 0);
    assert_eq!(diagnostics.worker_queue.queued_jobs, 0);
    assert_eq!(
            diagnostics.render_requests, before_render_requests,
            "transport synchronization must not synchronously request Preview while retiring stale work"
        );
}

#[test]
fn ordinary_action_does_not_request_transport_family_cancellation() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut host = workspace_host_without_preview_workers("ordinary-action-preview-work");
    host.preview_service.seed_pending_preview_work_for_test();

    let pending = PendingUiActions::default();
    pending.push(Action::DeselectAll);
    let commands = host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );

    assert_eq!(commands, AppUiShellCommands::default());
    assert_eq!(
        host.preview_service.diagnostics().interactive_cancel_requests,
        0,
        "Window action routing must not infer Preview cancellation from an ordinary Action"
    );
}

#[test]
fn loading_feedback_does_not_stop_transport_or_request_preview_refresh() {
    struct LoadingPreview;

    impl crate::app_ui::panels::ViewerPreviewSource for LoadingPreview {
        fn viewer_preview_for_state(
            &self,
            _state: &AppState,
        ) -> crate::app_ui::panels::ViewerPreviewState {
            crate::app_ui::panels::ViewerPreviewState::Loading
        }
    }

    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut host = AppUiHost::new_with_preferences_path(
        workspace_app_state(),
        AppUiPreferences::default(),
        temp_preferences_path("buffering-preview-free-refresh"),
    );
    host.app_state.borrow_mut().play().expect("play");
    {
        let state = host.app_state.borrow();
        host.root.refresh_playback_frame_from_app_state(&state, Some(&LoadingPreview));
    }
    let before_render_requests = host.preview_service.diagnostics().render_requests;

    let _ = host.sync_playback_feedback_from_viewer();

    assert!(host.app_state.borrow().is_playing());
    assert_eq!(host.playback_feedback, ViewerPlaybackFeedback::Loading);
    assert_eq!(
        host.preview_service.diagnostics().render_requests,
        before_render_requests,
        "buffering control sync must not synchronously request preview"
    );
    assert!(
        host.model_refresh.get() == ModelRefresh::Clean,
        "buffering control sync should not leave a full preview-backed refresh queued"
    );
}

#[test]
fn widget_loading_cannot_block_an_exact_ready_gpu_candidate() {
    let mut host = AppUiHost::new_with_preferences_path(
        workspace_app_state_with_timed_solid(),
        AppUiPreferences::default(),
        temp_preferences_path("loading-ready-candidate"),
    );
    host.app_state.borrow_mut().play().expect("start priming");
    host.playback_feedback = ViewerPlaybackFeedback::Loading;
    assert!(
        matches!(
            host.gpu_preview_frame_for_current_state(),
            PreviewGpuFrameState::Transparent(_)
        ),
        "production Preview has a ready transparent picture"
    );
    assert_eq!(
        host.viewer_gpu_preparation(Instant::now()),
        Some(ViewerGpuPreparation::Current),
        "payload-free Widget Loading must not veto an exact production candidate"
    );
}

#[test]
fn loading_feedback_preserves_transport_toggle_without_owning_gpu_admission() {
    struct LoadingPreview;

    impl crate::app_ui::panels::ViewerPreviewSource for LoadingPreview {
        fn viewer_preview_for_state(
            &self,
            _state: &AppState,
        ) -> crate::app_ui::panels::ViewerPreviewState {
            crate::app_ui::panels::ViewerPreviewState::Loading
        }
    }

    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut host = AppUiHost::new_with_preferences_path(
        workspace_app_state(),
        AppUiPreferences::default(),
        temp_preferences_path("buffering-defer-gpu-prepare"),
    );
    host.refresh_if_dirty(Rect::new(0.0, 0.0, 1280.0, 720.0));
    assert!(matches!(
        &*host.window_preview_state.borrow(),
        crate::app_ui::panels::ViewerPreviewState::Transparent
    ));
    assert_eq!(host.playback_feedback, ViewerPlaybackFeedback::Ready);
    host.app_state.borrow_mut().play().expect("play");
    {
        let state = host.app_state.borrow();
        assert!(host.root.refresh_playback_frame_from_app_state(&state, Some(&LoadingPreview)));
    }
    assert!(host.sync_playback_feedback_from_viewer());

    assert!(host.app_state.borrow().is_playing());
    assert_eq!(
        host.viewer_gpu_preparation(Instant::now()),
        Some(ViewerGpuPreparation::Current)
    );

    let pending = PendingUiActions::default();
    pending.push(Action::TogglePlay);
    let commands = host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );

    assert_eq!(commands, AppUiShellCommands::default());
    assert!(!host.app_state.borrow().is_playing());
}

#[test]
fn payload_free_ready_feedback_cannot_mint_presentation_authority() {
    struct TransparentPreview;

    impl crate::app_ui::panels::ViewerPreviewSource for TransparentPreview {
        fn viewer_preview_for_state(
            &self,
            _state: &AppState,
        ) -> crate::app_ui::panels::ViewerPreviewState {
            crate::app_ui::panels::ViewerPreviewState::Transparent
        }
    }

    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut host = AppUiHost::new_with_preferences_path(
        workspace_app_state(),
        AppUiPreferences::default(),
        temp_preferences_path("late-ready-feedback"),
    );
    host.app_state.borrow_mut().set_playback_frame_running(0);
    let pending_identity = host
        .app_state
        .borrow()
        .pending_playback_frame_demand_identity()
        .expect("pending presentation demand");
    {
        let state = host.app_state.borrow();
        host.root
            .refresh_playback_frame_from_app_state(&state, Some(&TransparentPreview));
    }
    assert_eq!(
        host.root.viewer_playback_feedback(),
        ViewerPlaybackFeedback::Ready
    );

    let _ = host.sync_playback_feedback_from_viewer();

    assert_eq!(host.playback_feedback, ViewerPlaybackFeedback::Ready);
    let state = host.app_state.borrow();
    assert_eq!(
        state.pending_playback_frame_demand_identity(),
        Some(pending_identity),
        "Widget Ready feedback must not attach itself to the current demand"
    );
    let evidence = state.playback_evidence_report();
    assert_eq!(evidence.deliveries.ready, 0);
    assert_eq!(evidence.deliveries.late, 0);
    assert_eq!(evidence.deliveries.rejected, 0);
}

#[test]
fn poll_background_tasks_expires_stalled_delivery_without_holding_transport() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let scheduler_clock = ManualPreviewSchedulerClock::default();
    let mut host = AppUiHost::new_with_preferences_path(
        workspace_app_state_with_timed_solid(),
        AppUiPreferences::default(),
        temp_preferences_path("buffering-stall-release"),
    );
    host.preview_service.shutdown();
    *host.preview_service = WindowPreviewAdapter::new_without_workers_with_scheduler_clock_for_test(
        scheduler_clock.clone(),
    );
    host.preview_service
        .synchronize_transport_intent(host.app_state.borrow().preview_transport_intent());
    let bounds = Rect::new(0.0, 0.0, 1280.0, 720.0);
    // Construction may leave unrelated startup services with one visible
    // completion. Drain that work before measuring the stall-release path.
    let _ = host.poll_background_tasks(bounds);
    {
        let mut state = host.app_state.borrow_mut();
        state.play().expect("play");
        // Establish a running demand rather than injecting against the
        // priming demand. A correct transparent/solid presentation may
        // consume priming before stalled media expiry, and the superseded
        // identity must not retain terminal-delivery authority.
        assert!(!state.observe_viewer_frame_delivery(mondrian_playback::FrameDeliveryKind::Ready));
        assert!(state.observe_video_preroll(0, 0));
        assert!(
            state.advance_playback_clock(Duration::from_millis(100)).requires_refresh(),
            "timed fixture must advance to a fresh running demand"
        );
    }
    // The normal Play path synchronizes Preview to the new Playback Epoch
    // before current-frame work is admitted. This test injects Scheduler
    // work directly, so establish that same boundary through the typed
    // transport-intent seam.
    host.preview_service
        .synchronize_transport_intent(host.app_state.borrow().preview_transport_intent());
    let demand_identity = host
        .app_state
        .borrow()
        .pending_playback_frame_demand_identity()
        .expect("playing state has pending demand");
    host.preview_service
        .seed_pending_playback_current_preview_work_for_test(demand_identity);
    let before_render_requests = host.preview_service.diagnostics().render_requests;
    assert_eq!(
        host.app_state.borrow().pending_playback_frame_demand_identity(),
        Some(demand_identity),
        "fixture must preserve terminal authority after Scheduler admission"
    );
    // Simulate a UI invalidation coinciding with expiration. Refresh work
    // must survive this turn without re-entering the preview service.
    host.mark_dirty();
    host.preview_dirty.set(true);
    scheduler_clock
        .advance(crate::app::preview_runtime::playback_buffering_stall_timeout_for_test());

    assert!(host.poll_background_tasks(bounds).repaint_required);
    assert!(host.app_state.borrow().is_playing());
    assert!(host.needs_ui_redraw(), "preserve the pending model refresh");
    let diagnostics = host.preview_service.diagnostics();
    assert_eq!(diagnostics.playback_current_stalled_expirations, 1);
    assert_eq!(diagnostics.scheduler.pending_requests, 0);
    assert_eq!(diagnostics.worker_queue.queued_jobs, 0);
    assert_eq!(
        diagnostics.render_requests, before_render_requests,
        "stalled buffering release must not synchronously request preview"
    );
}

#[test]
fn window_visual_terminal_consumes_the_exact_playback_demand_once() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let host = workspace_host_without_preview_workers("visual-terminal-exact-once");
    host.app_state.borrow_mut().play().expect("play");
    let identity = host
        .app_state
        .borrow()
        .pending_playback_frame_demand_identity()
        .expect("playing state has pending demand");
    let before = host.app_state.borrow().playback_evidence_report().deliveries.failed;
    let disposition = PreviewVisualGpuCompletionDisposition::TerminalCandidate(
        mondrian_playback::FrameDeliveryCandidate::for_demand(
            identity,
            mondrian_playback::FrameDeliveryKind::Failed,
        ),
    );

    host.observe_visual_gpu_disposition(disposition);
    assert_eq!(
        host.app_state.borrow().playback_evidence_report().deliveries.failed,
        before + 1
    );

    // A duplicate callback or queued copy no longer owns the pending
    // demand and therefore cannot increment terminal evidence twice.
    host.observe_visual_gpu_disposition(disposition);
    assert_eq!(
        host.app_state.borrow().playback_evidence_report().deliveries.failed,
        before + 1
    );
}

#[test]
fn host_open_project_dialog_switches_to_workspace_and_records_recent_project() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let project_file = create_project_file("open-dialog");
    let preferences_path = temp_preferences_path("open-dialog-preferences");
    let platform = ProjectDialogPlatform {
        open_paths: Some(vec![project_file.clone()]),
        save_path: None,
    };
    let mut host = AppUiHost::new_with_preferences_path(
        AppState::new(),
        AppUiPreferences::default(),
        preferences_path.clone(),
    );
    let pending = PendingUiActions::default();

    pending.push(crate::app::ui_actions::app_shell_open_project_dialog_action());
    let commands =
        host.drain_pending_actions(&pending, Rect::new(0.0, 0.0, 1280.0, 720.0), &platform);

    assert_eq!(commands, AppUiShellCommands::default());
    assert_eq!(host.mode(), AppUiMode::Startup);
    assert!(host.app_state().has_pending_project_open());
    poll_host_background_tasks_until(&mut host, "verified Project installation", |state| {
        !state.has_pending_project_open()
    });
    assert_eq!(host.mode(), AppUiMode::Workspace);
    assert!(
        !host.root().hit_test(Point::new(10.0, 10.0)),
        "Open must not lay out Workspace in the retired Welcome bounds"
    );
    let workspace_bounds = Rect::new(0.0, 0.0, 1408.0, 736.0);
    TreeWalker::layout(host.active_root_mut(), workspace_bounds);
    assert!(host.root().hit_test(Point::new(1400.0, 730.0)));
    assert!(host.viewer_presentation_geometry(1.0).is_some());
    assert_eq!(
        host.app_state().current_project_path(),
        Some(project_file.as_path())
    );
    assert_eq!(
        host.preferences().recent_projects,
        vec![project_file.clone()]
    );
    assert_eq!(
        load_app_ui_preferences_from(&preferences_path).recent_projects,
        vec![project_file.clone()]
    );

    cleanup_project_file(&project_file);
    let _ = std::fs::remove_file(preferences_path);
}

#[cfg(feature = "validation")]
#[test]
fn host_returning_to_welcome_discovers_recovery_created_during_workspace() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let project_file = create_project_file("recovery-return-workspace");
    let recovery_project = create_project_file("recovery-created-during-workspace");
    let preferences_path = temp_preferences_path("recovery-return-preferences");
    let mut host = AppUiHost::new_with_preferences_path(
        AppState::new(),
        AppUiPreferences::default(),
        preferences_path.clone(),
    );
    let pending = PendingUiActions::default();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 720.0);
    pending.push(
        crate::app::ui_actions::app_shell_open_recent_project_action(
            crate::app::ui_actions::AppShellOpenRecentProjectPayload {
                project_file: project_file.clone(),
            },
        ),
    );
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert_eq!(host.mode(), AppUiMode::Startup);
    assert!(host.app_state().has_pending_project_open());
    poll_host_background_tasks_until(&mut host, "verified Project installation", |state| {
        !state.has_pending_project_open()
    });
    assert_eq!(host.mode(), AppUiMode::Workspace);

    // Another Project can acquire recovery evidence while Welcome is hidden.
    let mut autosave_state = AppState::new();
    autosave_state
        .open_project_file(recovery_project.clone())
        .expect("recovery Project");
    let sequence_id = autosave_state.active_sequence_id().expect("active Sequence");
    autosave_state
        .rename_sequence(sequence_id, "New Recovery Edit")
        .expect("author edit");
    let autosave_file = autosave_state.write_autosave_snapshot(2, 7).expect("autosave");

    pending.push(Action::CloseProject);
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    if host.pending_close_action.is_some() {
        pending.push(crate::app::ui_actions::app_shell_pending_close_discard_action());
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    }
    assert!(!poll_host_until_project_close_finishes(&mut host));
    host.refresh_if_dirty(bounds);
    assert_eq!(host.mode(), AppUiMode::Startup);
    assert!(
        host.recovery_candidates
            .iter()
            .any(|candidate| candidate.autosave_file == autosave_file),
        "Welcome must discover the newly created recovery candidate"
    );

    let deadline = Instant::now() + Duration::from_secs(10);
    let (state, ui_shutdown) = host.into_app_state_until(deadline);
    assert!(ui_shutdown.all_resources_released(), "{ui_shutdown:#?}");
    let app_shutdown = state.shutdown_for_endurance(deadline);
    assert!(app_shutdown.all_resources_released(), "{app_shutdown:#?}");
    let autosave_shutdown = autosave_state.shutdown_for_endurance(deadline);
    assert!(
        autosave_shutdown.all_resources_released(),
        "{autosave_shutdown:#?}"
    );
    cleanup_project_file(&project_file);
    cleanup_project_file(&recovery_project);
    let _ = std::fs::remove_file(preferences_path);
}

#[test]
fn host_open_recent_project_uses_startup_shell_action_boundary() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let project_file = create_project_file("open-recent");
    let mut preferences = AppUiPreferences::default();
    preferences.record_recent_project(project_file.clone());
    let preferences_path = temp_preferences_path("open-recent-preferences");
    let mut host = AppUiHost::new_with_preferences_path(
        AppState::new(),
        preferences,
        preferences_path.clone(),
    );
    let pending = PendingUiActions::default();

    pending.push(
        crate::app::ui_actions::app_shell_open_recent_project_action(
            crate::app::ui_actions::AppShellOpenRecentProjectPayload {
                project_file: project_file.clone(),
            },
        ),
    );
    let commands = host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );

    assert_eq!(commands, AppUiShellCommands::default());
    assert_eq!(host.mode(), AppUiMode::Startup);
    assert!(host.app_state().has_pending_project_open());
    poll_host_background_tasks_until(&mut host, "verified Project installation", |state| {
        !state.has_pending_project_open()
    });
    assert_eq!(host.mode(), AppUiMode::Workspace);
    assert_eq!(
        host.app_state().current_project_path(),
        Some(project_file.as_path())
    );
    assert_eq!(
        host.preferences().recent_projects,
        vec![project_file.clone()]
    );

    cleanup_project_file(&project_file);
    let _ = std::fs::remove_file(preferences_path);
}

#[test]
fn host_save_project_action_clears_unsaved_fingerprint_delta() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut host = AppUiHost::new(saved_workspace_app_state("save-project-action"));
    let project_file = host
        .app_state()
        .current_project_path()
        .map(std::path::Path::to_path_buf)
        .expect("project path");
    assert!(host.app_state().has_unsaved_project_changes());
    let pending = PendingUiActions::default();

    pending.push(Action::SaveProject);
    let commands = host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );

    assert_eq!(commands, AppUiShellCommands::default());
    assert!(host.app_state().has_open_project());
    poll_host_background_tasks_until(&mut host, "manual project save", |state| {
        !state.has_unsaved_project_changes()
    });
    assert!(!host.app_state().has_unsaved_project_changes());

    cleanup_project_file(&project_file);
}

#[test]
fn host_save_as_dialog_updates_project_path_and_recent_project() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let preferences_path = temp_preferences_path("save-as-preferences");
    let mut host = AppUiHost::new_with_preferences_path(
        saved_workspace_app_state("save-as-source"),
        AppUiPreferences::default(),
        preferences_path.clone(),
    );
    let source_file = host
        .app_state()
        .current_project_path()
        .map(std::path::Path::to_path_buf)
        .expect("source project path");
    let target_file = temp_preferences_path("save-as-target").with_extension("mdp");
    let platform = ProjectDialogPlatform {
        open_paths: None,
        save_path: Some(target_file.clone()),
    };
    let pending = PendingUiActions::default();

    pending.push(crate::app::ui_actions::app_shell_save_project_as_dialog_action());
    let commands =
        host.drain_pending_actions(&pending, Rect::new(0.0, 0.0, 1280.0, 720.0), &platform);

    assert_eq!(commands, AppUiShellCommands::default());
    poll_host_background_tasks_until(&mut host, "Save As publication", |state| {
        state.current_project_path() == Some(target_file.as_path())
    });
    assert_eq!(
        host.app_state().current_project_path(),
        Some(target_file.as_path())
    );
    assert!(target_file.exists());
    assert_eq!(
        host.preferences().recent_projects,
        vec![target_file.clone()]
    );

    cleanup_project_file(&source_file);
    cleanup_project_file(&target_file);
    let _ = std::fs::remove_file(preferences_path);
}

#[test]
fn host_recovers_autosave_candidate_and_records_recent_project() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let project_file = create_project_file("recover-host");
    let mut autosave_state = AppState::new();
    autosave_state
        .open_project_file(project_file.clone())
        .expect("project should open for autosave");
    let sequence_id = autosave_state.active_sequence().expect("active sequence").id;
    autosave_state
        .rename_sequence(sequence_id, "Recovered Edit")
        .expect("rename through author transaction");
    let autosave_file = autosave_state
        .write_autosave_snapshot(2, 7)
        .expect("autosave snapshot should write");
    let candidate = discover_crash_recovery_candidates()
        .into_iter()
        .find(|candidate| candidate.autosave_file == autosave_file)
        .expect("exact recovery candidate");
    drop(autosave_state);
    let preferences_path = temp_preferences_path("recover-host-preferences");
    let mut host = AppUiHost::new_with_preferences_path(
        AppState::new(),
        AppUiPreferences::default(),
        preferences_path.clone(),
    );
    let pending = PendingUiActions::default();

    pending.push(crate::app::ui_actions::app_shell_recovery_dialog_action(
        crate::app::ui_actions::ProjectRecoverFromAutosavePayload { candidate },
    ));
    let bounds = Rect::new(0.0, 0.0, 1280.0, 720.0);
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert!(host.startup.has_modal());
    assert_eq!(host.mode(), AppUiMode::Startup);

    pending.push(crate::app::ui_actions::app_shell_confirm_recovery_dialog_action());
    let commands = host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );

    assert_eq!(commands, AppUiShellCommands::default());
    assert_eq!(
        host.mode(),
        AppUiMode::Workspace,
        "recovery status: {:?}",
        host.app_state().status_hint()
    );
    assert_eq!(
        host.app_state().current_project_path(),
        Some(project_file.as_path())
    );
    assert_eq!(
        host.app_state().active_sequence().map(|sequence| sequence.name.as_str()),
        Some("Recovered Edit")
    );
    assert_eq!(
        host.preferences().recent_projects,
        vec![project_file.clone()]
    );

    cleanup_project_file(&project_file);
    let _ = std::fs::remove_file(preferences_path);
}

#[test]
fn host_recovery_confirmation_refreshes_invalidated_candidate() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let project_file = create_project_file("recover-host-stale");
    let mut autosave_state = AppState::new();
    autosave_state.open_project_file(project_file.clone()).expect("open project");
    let sequence_id = autosave_state.active_sequence().expect("active sequence").id;
    autosave_state
        .rename_sequence(sequence_id, "Unsaved Edit")
        .expect("rename sequence");
    let autosave_file = autosave_state.write_autosave_snapshot(2, 7).expect("write autosave");
    let candidate = discover_crash_recovery_candidates()
        .into_iter()
        .find(|candidate| candidate.autosave_file == autosave_file)
        .expect("exact recovery candidate");
    drop(autosave_state);

    let preferences_path = temp_preferences_path("recover-stale-preferences");
    let mut host = AppUiHost::new_with_preferences_path(
        AppState::new(),
        AppUiPreferences::default(),
        preferences_path.clone(),
    );
    assert!(host.recovery_candidates.iter().any(|item| item == &candidate));
    let pending = PendingUiActions::default();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 720.0);
    pending.push(crate::app::ui_actions::app_shell_recovery_dialog_action(
        crate::app::ui_actions::ProjectRecoverFromAutosavePayload { candidate },
    ));
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert!(host.startup.has_modal());

    std::fs::remove_file(&autosave_file).expect("invalidate inspected snapshot");
    pending.push(crate::app::ui_actions::app_shell_confirm_recovery_dialog_action());
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);

    assert_eq!(host.mode(), AppUiMode::Startup);
    assert!(host.app_state().current_project_path().is_none());
    assert!(host.app_state().status_hint().is_some_and(|(_, is_error)| *is_error));
    assert!(!host.recovery_candidates.iter().any(|item| item.autosave_file == autosave_file));

    cleanup_project_file(&project_file);
    let _ = std::fs::remove_file(preferences_path);
}

#[test]
fn host_loads_startup_recent_projects_from_preferences() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let project_file = temp_preferences_path("startup-recent").with_extension("mdp");
    let mut preferences = AppUiPreferences::default();
    preferences.record_recent_project(project_file.clone());

    let host = AppUiHost::new_with_preferences_path(
        AppState::new(),
        preferences,
        temp_preferences_path("startup-recent-preferences"),
    );

    assert_eq!(host.mode(), AppUiMode::Startup);
    assert_eq!(host.startup.recent_project_count(), 1);
}

#[test]
fn recent_projects_capture_file_facts_and_keep_missing_paths() {
    let directory = tempfile::tempdir().expect("temporary recent-project directory");
    let project_file = directory.path().join("recent.mdp");
    std::fs::write(&project_file, b"mdp").expect("write recent-project fixture");
    let mut preferences = AppUiPreferences::default();
    preferences.record_recent_project(project_file.clone());

    let present = startup_recent_projects_from_preferences(&preferences);
    assert_eq!(present[0].project_file, project_file);
    assert_eq!(present[0].size_bytes, Some(3));
    assert!(present[0].modified_at_unix_ms.is_some());

    std::fs::remove_file(&project_file).expect("remove recent-project fixture");
    let missing = startup_recent_projects_from_preferences(&preferences);
    assert_eq!(missing[0].project_file, project_file);
    assert_eq!(missing[0].size_bytes, None);
    assert_eq!(missing[0].modified_at_unix_ms, None);
}

#[test]
fn recovery_candidates_map_to_startup_rows() {
    let project_file = PathBuf::from("E:/projects/recover.mdp");
    let autosave_file = PathBuf::from("E:/runtime/autosave/project.autosave.mdp");
    let candidates = vec![CrashRecoveryCandidate {
        project_id: ProjectId::new(),
        runtime_root: PathBuf::from("E:/runtime"),
        project_file: project_file.clone(),
        canonical_target: crate::app::RecoveryCanonicalTargetEvidence::Missing,
        autosave_file: autosave_file.clone(),
        author_generation: 7,
        asset_library_revision: 3,
        document_revision: 11,
        archive_sha256: "0".repeat(64),
        saved_at_unix_ms: 0,
        total_snapshots: 2,
    }];

    let rows = startup_recovery_projects_from_candidates(&candidates);

    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].candidate.project_file, project_file);
    assert_eq!(rows[0].candidate.autosave_file, autosave_file);
    assert_eq!(rows[0].title, "recover");
    assert!(rows[0].location.contains("E:/projects"));
}

#[test]
fn host_builds_root_from_persisted_workspace_preference() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut host = AppUiHost::new_with_preferences_path(
        AppState::new(),
        AppUiPreferences {
            version: AppUiPreferences::default().version,
            theme_preference: ThemePreference::Dark,
            locale_preference: Default::default(),
            workspace_preset: WorkspacePreset::Compositing,
            recent_projects: Vec::new(),
            installed_audio_plugins: Vec::new(),
            installed_openfx_bundles: Vec::new(),
            shortcut_overrides: Vec::new(),
            floating_tools: Vec::new(),
            named_workspaces: Default::default(),
            custom_workspace_layout: None,
            waveform_display: WaveformDisplay::BottomAligned,
            inspector_scale_linked: true,
            viewer_canvas_background: ViewerCanvasBackground::Checkerboard,
            video_scopes: Default::default(),
            audio_output_device: Default::default(),
            audio_output_layout: super::super::preferences_store::default_audio_output_layout(),
            reference_output: Default::default(),
            display_management: Default::default(),
        },
        temp_preferences_path("initial-workspace"),
    );

    TreeWalker::layout(host.root_mut(), Rect::new(0.0, 0.0, 1280.0, 720.0));

    assert_eq!(host.root().workspace_preset(), WorkspacePreset::Compositing);
    assert!((host.root().dock().ratio() - 0.42).abs() < f32::EPSILON);
}

#[test]
fn host_persists_and_applies_viewer_canvas_background_preference() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let path = temp_preferences_path("viewer-canvas-background");
    let mut host = AppUiHost::new_with_preferences_path(
        workspace_app_state(),
        AppUiPreferences::default(),
        path.clone(),
    );
    let pending = PendingUiActions::default();
    pending.push(
        crate::app::ui_actions::app_shell_preferences_viewer_background_changed_action(
            ViewerCanvasBackground::Black,
        ),
    );

    host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );

    assert_eq!(
        host.preferences().viewer_canvas_background,
        ViewerCanvasBackground::Black
    );
    assert_eq!(
        load_app_ui_preferences_from(&path).viewer_canvas_background,
        ViewerCanvasBackground::Black
    );
    std::fs::remove_file(path).ok();
}

#[test]
fn host_persists_professional_scopes_controls_without_authoring_state() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let path = temp_preferences_path("professional-scopes-controls");
    let mut host = AppUiHost::new_with_preferences_path(
        workspace_app_state(),
        AppUiPreferences::default(),
        path.clone(),
    );
    let settings = mondrian_ui_widgets::VideoScopesSettings {
        waveform_mode: mondrian_core::WaveformMode::RgbParade,
        scale: mondrian_core::ProgramScopeScale::Nits4000,
        tap: mondrian_core::ProgramScopesTap::MonitorOutput,
        layout: mondrian_ui_widgets::VideoScopesLayout::Vectorscope,
        show_skin_tone_line: false,
        show_color_targets: true,
        monitoring: mondrian_core::SignalMonitoringSettings {
            false_color: true,
            zebra: true,
            gamut_alarm: true,
            ..Default::default()
        },
    };
    let pending = PendingUiActions::default();
    pending.push(crate::app::ui_actions::app_shell_scopes_settings_changed_action(settings));

    let commands = host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );

    assert_eq!(commands, AppUiShellCommands::default());
    assert_eq!(host.preferences().video_scopes, settings);
    assert_eq!(load_app_ui_preferences_from(&path).video_scopes, settings);
    std::fs::remove_file(path).ok();
}

#[test]
fn host_builds_root_from_persisted_custom_workspace_layout() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let layout = AppUiWorkspaceLayout::Split {
        direction: SplitDirection::Horizontal,
        ratio: 0.37,
        first: Box::new(AppUiWorkspaceLayout::Panel {
            kind: PanelKind::Assets,
            active_index: 1,
            hidden_tabs: Vec::new(),
            tabs: vec![PanelKind::Assets, PanelKind::Effects],
        }),
        second: Box::new(AppUiWorkspaceLayout::Panel {
            kind: PanelKind::Viewer,
            active_index: 0,
            hidden_tabs: Vec::new(),
            tabs: vec![PanelKind::Viewer],
        }),
    };
    let mut host = AppUiHost::new_with_preferences_path(
        workspace_app_state(),
        AppUiPreferences {
            version: AppUiPreferences::default().version,
            theme_preference: ThemePreference::Dark,
            locale_preference: Default::default(),
            workspace_preset: WorkspacePreset::Custom,
            recent_projects: Vec::new(),
            installed_audio_plugins: Vec::new(),
            installed_openfx_bundles: Vec::new(),
            shortcut_overrides: Vec::new(),
            floating_tools: Vec::new(),
            custom_workspace_layout: Some(layout.clone()),
            named_workspaces: Default::default(),
            waveform_display: WaveformDisplay::BottomAligned,
            inspector_scale_linked: true,
            viewer_canvas_background: ViewerCanvasBackground::Checkerboard,
            video_scopes: Default::default(),
            audio_output_device: Default::default(),
            audio_output_layout: super::super::preferences_store::default_audio_output_layout(),
            reference_output: Default::default(),
            display_management: Default::default(),
        },
        temp_preferences_path("initial-custom-workspace"),
    );

    TreeWalker::layout(host.root_mut(), Rect::new(0.0, 0.0, 1280.0, 720.0));

    assert_eq!(host.mode(), AppUiMode::Workspace);
    assert_eq!(host.root().workspace_preset(), WorkspacePreset::Custom);
    assert!((host.root().dock().ratio() - 0.37).abs() < f32::EPSILON);
    assert_eq!(host.root().workspace_layout(), Some(layout));
}

#[test]
fn host_drains_actions_and_refreshes_root() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut host = AppUiHost::new(AppState::new());
    let pending = PendingUiActions::default();

    pending.push(Action::DeselectAll);
    let commands = host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );

    assert_eq!(commands, AppUiShellCommands::default());
    assert!(host.root().dock().ratio() > 0.0);
}

#[test]
fn resource_modal_cancels_invalid_owner_even_during_ime() {
    use crate::app::ui_actions::{
        track_set_author_control_action, visual_effect_remove_action, TrackAuthorControl,
        TrackSetAuthorControlPayload, VisualEffectTargetPayload,
    };
    use crate::app_ui::resource_dialog::{InspectorPropertyTarget, ResourceEditorAction};
    use mondrian_effects::EffectType;
    use mondrian_ui_core::FocusManager;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    for (composing, change) in [(false, 0), (true, 0), (true, 1), (true, 2)] {
        let bounds = Rect::new(0.0, 0.0, 1280.0, 720.0);
        let mut state = workspace_app_state_with_timed_solid();
        let sequence = state.active_sequence_mut_uncommitted().expect("Sequence");
        let track_id = sequence.video_tracks[0].id;
        let clip = &mut sequence.video_tracks[0].clips[0];
        let clip_id = clip.id;
        let mut effect = mondrian_effects::instantiate_effect_node(EffectType::Lut3D).expect("LUT");
        effect
            .set_static_value_by_parameter(
                &EffectType::Lut3D.parameter_id("path").expect("path"),
                mondrian_core::PropertyValue::Resource(
                    mondrian_core::ParameterResourceReference::ExternalFile {
                        path: std::path::PathBuf::from("original.cube").into(),
                    },
                ),
            )
            .expect("fixture resource");
        let effect_id = effect.id;
        let target = InspectorPropertyTarget::Effect {
            clip_id,
            effect_id: effect.id,
            parameter: effect
                .properties
                .property(&EffectType::Lut3D.property_path("path"))
                .expect("resource")
                .address(),
        };
        clip.add_effect_node(effect);
        state.select_clip_by_id(clip_id).expect("select owner");
        let mut host = AppUiHost::new_with_preferences_path(
            state,
            AppUiPreferences::default(),
            temp_preferences_path("resource-owner-lock"),
        );
        TreeWalker::layout(host.active_root_mut(), bounds);
        let pending = PendingUiActions::default();
        let history_before = host.app_state().authoring_history().expect("history").diagnostics();
        pending.push(ResourceEditorAction::Open { target }.action());
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        assert!(
            host.root().keyboard_focus_scope().is_some(),
            "actual resource modal opened"
        );
        assert!(
            host.app_state()
                .authoring_history()
                .expect("history")
                .diagnostics()
                .undo_entries
                == history_before.undo_entries,
            "opening is not an author edit"
        );
        if composing {
            use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
            use mondrian_ui_events::EventRouter;
            let scope = host.root().keyboard_focus_scope().expect("modal");
            let (input_id, point) = {
                let tree = WidgetTreeView::new(host.active_root_mut());
                let input = tree.get(scope).expect("modal").child(2).expect("resource input");
                let point = (0..720)
                    .step_by(4)
                    .find_map(|y| {
                        (0..1280).step_by(4).find_map(|x| {
                            let point = Point::new(x as f32, y as f32);
                            input.hit_test(point).then_some(point)
                        })
                    })
                    .expect("visible input");
                (input.id(), point)
            };
            let mut router = EventRouter::new(host.active_root().id());
            let dispatch = |action| pending.push(action);
            let mut tree = WidgetTreeView::new(host.active_root_mut());
            for event in [
                UiEvent::MouseDown {
                    position: point,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                UiEvent::MouseUp {
                    position: point,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                UiEvent::ImePreedit("输入中".to_owned()),
            ] {
                router.route(event, &mut tree, &dispatch);
            }
            assert_eq!(router.focus_manager().focused_widget(), Some(input_id));
            assert!(
                widget_tree_has_transient_interaction(host.active_root()),
                "actual focused composition defers full refresh"
            );
        }
        let modal = host.root().keyboard_focus_scope();
        host.mark_dirty();
        host.refresh_if_dirty(bounds);
        assert_eq!(
            host.root().keyboard_focus_scope(),
            modal,
            "valid drafts survive refresh"
        );
        pending.push(match change {
            0 => track_set_author_control_action(TrackSetAuthorControlPayload {
                track_id,
                control: TrackAuthorControl::Lock,
                enabled: true,
            }),
            1 => visual_effect_remove_action(VisualEffectTargetPayload { clip_id, effect_id }),
            _ => Action::DeselectAll,
        });
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        if change == 0 {
            assert!(
                host.app_state().active_sequence().expect("Sequence").video_tracks[0].is_locked
            );
        } else if change == 1 {
            assert!(host
                .app_state()
                .active_sequence()
                .expect("Sequence")
                .find_clip(clip_id)
                .expect("clip")
                .effects
                .iter()
                .all(|effect| effect.id != effect_id));
        } else {
            assert!(host.app_state().primary_selected_clip().is_none());
        }
        assert!(
            host.root().keyboard_focus_scope().is_none(),
            "actual Host refresh must cancel a draft whose author owner is now locked"
        );
        if change != 2 {
            assert!(host.app_state.borrow_mut().undo_timeline().expect("undo owner mutation"));
        }
        assert!(
            host.app_state()
                .authoring_history()
                .expect("history")
                .diagnostics()
                .undo_entries
                == history_before.undo_entries,
            "resource draft added no history"
        );
    }
}

fn panel_curve_with_point_count(
    widget: &dyn Widget,
    panel: PanelKind,
    in_panel: bool,
    point_count: usize,
) -> Option<mondrian_ui_core::WidgetId> {
    let in_panel = in_panel || widget.panel_kind() == Some(panel);
    if in_panel
        && widget.can_focus()
        && widget
            .as_any()
            .and_then(|value| value.downcast_ref::<mondrian_ui_widgets::CurveEditor>())
            .is_some_and(|curve| curve.points().len() == point_count)
    {
        return Some(widget.id());
    }
    (0..widget.child_count()).find_map(|index| {
        widget
            .child(index)
            .and_then(|child| panel_curve_with_point_count(child, panel, in_panel, point_count))
    })
}

#[test]
fn full_transfer_curve_rejects_insertion_without_capture_or_history_changes() {
    use crate::app::product_action::{ClipCurveEditPayload, ClipEditNumericCurvePayload};
    use crate::app::ui_actions::clip_edit_numeric_curve_action;
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    use mondrian_ui_events::EventRouter;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 1600.0);
    let mut state = workspace_app_state_with_timed_solid();
    let sequence = state.active_sequence().expect("sequence");
    let track_id = sequence.video_tracks[0].id;
    let clip_id = sequence.video_tracks[0].clips[0].id;
    let opacity = sequence.video_tracks[0].clips[0]
        .intrinsic_parameter_bag()
        .address_for_path(mondrian_timeline::clip::Transform2D::OPACITY_PATH)
        .expect("opacity");
    state.selection.selected_clips =
        vec![crate::app::SelectedClipRef { track_id, clip_id, is_video_track: true }];
    let point_count = mondrian_core::automation::MAX_NORMALIZED_CURVE_POINTS;
    let points = (0..point_count)
        .map(|index| {
            let coordinate = index as f32 / (point_count - 1) as f32;
            mondrian_core::NormalizedCurvePoint::new(coordinate, coordinate)
        })
        .collect();
    let mut effect =
        mondrian_effects::instantiate_effect_node(mondrian_effects::EffectType::Curves)
            .expect("curves");
    effect
        .properties
        .set_static_value(
            &mondrian_effects::EffectType::Curves.property_path("master"),
            mondrian_core::PropertyValue::Curve(
                mondrian_core::NormalizedCurve::new(points).expect("full valid curve"),
            ),
        )
        .expect("fixture master curve");
    let mut sequence = state.active_sequence().expect("fixture sequence").clone();
    sequence.find_clip_mut(clip_id).expect("clip").add_effect_node(effect);
    state.test_set_sequence(Some(sequence));
    state
        .dispatch_action(clip_edit_numeric_curve_action(
            ClipEditNumericCurvePayload {
                channel_index: 0,
                clip_id,
                parameter: opacity.clone(),
                edit: ClipCurveEditPayload::Upsert {
                    keyframe_id: None,
                    point: crate::app::test_curve_authoring::curve_author_point(
                        &state, clip_id, &opacity, 0.25, 0.8,
                    ),
                },
            },
        ))
        .expect("create redo branch");
    assert!(state.undo_timeline().expect("retain original redo"));
    let original = state.active_sequence().expect("original sequence").clone();
    let history = state.authoring_history().expect("history").diagnostics();
    assert_eq!(history.redo_entries, 1);
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        temp_preferences_path("full-transfer-curve"),
    );
    TreeWalker::layout(host.active_root_mut(), bounds);
    let curve_id =
        panel_curve_with_point_count(host.active_root(), PanelKind::Inspector, false, point_count)
            .expect("full curve in actual inspector");
    let point = {
        let tree = WidgetTreeView::new(host.active_root_mut());
        let curve = tree.get(curve_id).expect("curve");
        let mut min = Point::new(f32::MAX, f32::MAX);
        let mut max = Point::new(0.0, 0.0);
        for y in (0..1600).step_by(2) {
            for x in (0..1280).step_by(2) {
                let point = Point::new(x as f32, y as f32);
                if curve.hit_test(point) {
                    min.x = min.x.min(point.x);
                    min.y = min.y.min(point.y);
                    max.x = max.x.max(point.x);
                    max.y = max.y.max(point.y);
                }
            }
        }
        assert!(min.x < max.x && min.y < max.y);
        Point::new(
            min.x + (max.x - min.x) * 0.49,
            min.y + (max.y - min.y) * 0.25,
        )
    };
    let pending = PendingUiActions::default();
    let dispatch = |action| pending.push(action);
    let mut router = EventRouter::new(host.active_root().id());
    for event in [
        UiEvent::MouseDown {
            position: point,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::MouseMove {
            position: Point::new(point.x + 4.0, point.y + 4.0),
            modifiers: Modifiers::none(),
        },
        UiEvent::MouseUp {
            position: point,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
    ] {
        router.route(
            event,
            &mut WidgetTreeView::new(host.active_root_mut()),
            &dispatch,
        );
        assert!(
            router.captured().is_none(),
            "a rejected full-curve insertion must not begin pointer capture"
        );
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        assert!(!host.app_state().parameter_gesture_is_current());
        assert_eq!(
            host.app_state().authoring_history().expect("history").diagnostics(),
            history
        );
        assert!(host
            .app_state()
            .active_sequence()
            .expect("sequence")
            .author_state_eq_ignoring_revision(&original));
        assert!(
            panel_curve_with_point_count(
                host.active_root(),
                PanelKind::Inspector,
                false,
                point_count
            )
            .is_some(),
            "rejection must not leave an uncommitted visible extra point"
        );
    }
}

#[test]
fn audio_curve_late_release_cannot_overwrite_an_intervening_author_edit() {
    audio_curve_router_lifecycle(0);
}

#[test]
fn audio_curve_escape_preserves_original_redo_through_real_router() {
    audio_curve_router_lifecycle(1);
}

#[test]
fn audio_curve_release_and_focus_loss_commit_one_reversible_command() {
    audio_curve_router_lifecycle(2);
    audio_curve_router_lifecycle(3);
}

#[test]
fn audio_curve_late_release_cannot_commit_after_track_lock() {
    audio_curve_router_lifecycle(4);
}

fn expand_first_mixer_strip(host: &mut AppUiHost, bounds: Rect) {
    fn disclosure(widget: &dyn Widget, in_mixer: bool) -> Option<Point> {
        let in_mixer = in_mixer || widget.panel_kind() == Some(PanelKind::Mixer);
        if in_mixer
            && widget.accessibility().is_some_and(|node| {
                node.role == mondrian_ui_core::AccessibilityRole::Button
                    && node.state.expanded == Some(false)
            })
        {
            return widget.accessibility_bounds().map(|rect| rect.center());
        }
        (0..widget.child_count()).find_map(|i| disclosure(widget.child(i)?, in_mixer))
    }

    TreeWalker::layout(host.active_root_mut(), bounds);
    let position = disclosure(host.active_root(), false).expect("first mixer strip disclosure");
    let mut router = mondrian_ui_events::EventRouter::new(host.active_root().id());
    let pending = PendingUiActions::default();
    let button = MouseButton::Left;
    let modifiers = Modifiers::none();
    for event in [
        UiEvent::MouseDown { position, button, modifiers },
        UiEvent::MouseUp { position, button, modifiers },
    ] {
        inspection_key_event(host, &mut router, &pending, bounds, event);
    }
    TreeWalker::layout(host.active_root_mut(), bounds);
}

fn audio_curve_router_lifecycle(boundary: usize) {
    use crate::app::ui_actions::audio_automation_edit_action;
    use mondrian_core::{ExactAutomationKeyframe, TimeScale};
    use mondrian_timeline::{
        AudioAutomationEdit, AudioAutomationEditRequest, AudioAutomationTarget,
        AudioChannelStripOwner,
    };
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    use mondrian_ui_events::EventRouter;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 1600.0);
    let mut state = workspace_app_state_with_timed_solid();
    let sequence = state.active_sequence().expect("sequence");
    let target = AudioAutomationTarget::ChannelFader {
        owner: AudioChannelStripOwner::Track { track_id: sequence.audio_tracks[0].id },
    };
    let time = sequence
        .total_duration()
        .expect("duration")
        .checked_scale(TimeScale::new(1, 2).expect("midpoint"))
        .expect("key time");
    let keyframe = ExactAutomationKeyframe::linear(time, -24.0);
    let keyframe_id = keyframe.id;
    state
        .dispatch_action(audio_automation_edit_action(AudioAutomationEditRequest {
            target: target.clone(),
            edit: AudioAutomationEdit::UpsertKeyframe { keyframe },
        }))
        .expect("initial audio key");
    if boundary == 1 {
        let sequence_id = state.active_sequence().expect("sequence").id;
        state
            .authoring
            .as_mut()
            .expect("Session")
            .edit_sequence(sequence_id, "original branch", |sequence| {
                sequence.name = "original branch".into();
                Ok(())
            })
            .expect("original branch");
        assert!(state.undo_timeline().expect("original Undo"));
    }
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences {
            workspace_preset: WorkspacePreset::Audio,
            ..Default::default()
        },
        temp_preferences_path("audio-curve-intervening-edit"),
    );
    expand_first_mixer_strip(&mut host, bounds);
    let curve_id = panel_curve_with_point_count(host.active_root(), PanelKind::Mixer, false, 3)
        .expect("actual Mixer automation curve");
    let point = {
        let tree = WidgetTreeView::new(host.active_root_mut());
        let curve = tree.get(curve_id).expect("curve");
        let editor = curve
            .as_any()
            .and_then(|any| any.downcast_ref::<mondrian_ui_widgets::CurveEditor>())
            .expect("actual curve geometry");
        let point = editor.point_position(editor.points()[1]);
        assert!(curve.hit_test(point), "the authored middle key is visible");
        point
    };
    let pending = PendingUiActions::default();
    let dispatch = |action| pending.push(action);
    let mut router = EventRouter::new(host.active_root().id());
    let before = host.app_state().active_sequence().expect("origin").clone();
    let original_history = host.app_state().authoring_history().expect("history").diagnostics();
    for event in [
        UiEvent::MouseDown {
            position: point,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::MouseMove {
            position: Point::new(point.x + 12.0, point.y - 12.0),
            modifiers: Modifiers::none(),
        },
    ] {
        router.route(
            event,
            &mut WidgetTreeView::new(host.active_root_mut()),
            &dispatch,
        );
    }
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert_eq!(router.captured(), Some(curve_id));
    assert!(
        !host
            .app_state()
            .active_sequence()
            .expect("live drag")
            .author_state_eq_ignoring_revision(&before),
        "audio drag must update authoritative preview before release"
    );

    assert!(host.app_state().parameter_gesture_is_current());
    if (1..=3).contains(&boundary) {
        let terminal = match boundary {
            1 => UiEvent::KeyDown {
                key: mondrian_ui_core::types::KeyCode::Escape,
                modifiers: Modifiers::none(),
            },
            3 => UiEvent::FocusLost,
            _ => UiEvent::MouseUp {
                position: point,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
        };
        router.route(
            terminal,
            &mut WidgetTreeView::new(host.active_root_mut()),
            &dispatch,
        );
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        assert!(router.captured().is_none());
        assert!(host.app_state().active_parameter_gesture.is_none());
        let accepted = host.app_state().active_sequence().expect("accepted").clone();
        let history = host.app_state().authoring_history().expect("history").diagnostics();
        if boundary == 1 {
            assert!(accepted.author_state_eq_ignoring_revision(&before));
            assert_eq!(history, original_history);
            assert!(history.redo_entries > 0);
            pending.push(Action::Redo);
            host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
            assert_eq!(
                host.app_state().active_sequence().expect("original Redo").name,
                "original branch"
            );
        } else {
            assert!(!accepted.author_state_eq_ignoring_revision(&before));
            assert_eq!(history.undo_entries, original_history.undo_entries + 1);
            pending.push(Action::Undo);
            host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
            assert!(host
                .app_state()
                .active_sequence()
                .expect("Undo")
                .author_state_eq_ignoring_revision(&before));
            pending.push(Action::Redo);
            host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
            assert!(host
                .app_state()
                .active_sequence()
                .expect("Redo")
                .author_state_eq_ignoring_revision(&accepted));
        }
        return;
    }

    if boundary == 4 {
        use crate::app::ui_actions::{
            track_set_author_control_action, TrackAuthorControl, TrackSetAuthorControlPayload,
        };
        let AudioAutomationTarget::ChannelFader {
            owner: AudioChannelStripOwner::Track { track_id },
        } = target
        else {
            panic!("track fader fixture");
        };
        pending.push(track_set_author_control_action(
            TrackSetAuthorControlPayload {
                track_id,
                control: TrackAuthorControl::Lock,
                enabled: true,
            },
        ));
    } else {
        let mut changed = ExactAutomationKeyframe::linear(time, -18.0);
        changed.id = keyframe_id;
        pending.push(audio_automation_edit_action(AudioAutomationEditRequest {
            target,
            edit: AudioAutomationEdit::UpsertKeyframe { keyframe: changed },
        }));
    }
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    let after = host.app_state().active_sequence().expect("intervening edit").clone();
    let history = host.app_state().authoring_history().expect("history").diagnostics();
    router.route(
        UiEvent::MouseUp {
            position: point,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        &mut WidgetTreeView::new(host.active_root_mut()),
        &dispatch,
    );
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert!(
        host.app_state()
            .active_sequence()
            .expect("late release")
            .author_state_eq_ignoring_revision(&after),
        "stale captured audio draft must not overwrite the intervening key edit"
    );
    assert_eq!(
        host.app_state().authoring_history().expect("history").diagnostics(),
        history
    );
    assert!(router.captured().is_none());
    if boundary == 4 {
        use mondrian_ui_core::types::KeyCode;
        let refreshed_id =
            panel_curve_with_point_count(host.active_root(), PanelKind::Mixer, false, 3)
                .expect("locked target remains inspectable");
        assert_eq!(router.focused(), Some(refreshed_id));
        let generation = host.app_state().project_author_generation();
        for key in [KeyCode::A, KeyCode::C, KeyCode::X, KeyCode::V] {
            router.route(
                UiEvent::KeyDown { key, modifiers: Modifiers::ctrl() },
                &mut WidgetTreeView::new(host.active_root_mut()),
                &dispatch,
            );
            host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        }
        assert_eq!(
            host.app_state().active_clipboard_kind(),
            Some(crate::app::AppClipboardKind::AudioAutomation),
            "late owner lock must retain focused Copy without admitting Cut or Paste"
        );
        assert!(host
            .app_state()
            .active_sequence()
            .expect("locked owner")
            .author_state_eq_ignoring_revision(&after));
        assert_eq!(host.app_state().project_author_generation(), generation);
        assert_eq!(
            host.app_state().authoring_history().expect("history").diagnostics(),
            history
        );
        let tree = WidgetTreeView::new(host.active_root_mut());
        let editor = tree
            .get(refreshed_id)
            .expect("readonly curve")
            .as_any()
            .expect("type")
            .downcast_ref::<mondrian_ui_widgets::CurveEditor>()
            .expect("editor");
        assert!(editor.can_focus() && !editor.is_editable());
        assert_eq!(editor.selected_keyframe_ids(), vec![keyframe_id]);
        assert!(!editor.has_active_pointer_interaction());
    }
}

#[test]
fn inspector_curve_capture_cannot_outlive_selection_lock_or_author_generation() {
    inspector_curve_capture_owner_matrix(false, 0..7);
}

#[test]
fn inspector_structured_curve_capture_cannot_outlive_its_author_owner() {
    inspector_curve_capture_owner_matrix(true, 0..7);
}

#[test]
fn inspector_curve_return_to_grab_point_preserves_author_state_and_history_through_real_router() {
    inspector_curve_capture_owner_matrix(false, 7..8);
    inspector_curve_capture_owner_matrix(true, 7..8);
}

#[test]
fn focused_audio_curve_copy_uses_stable_keys_without_authoring() {
    assert_focused_audio_curve_clipboard(false, false, false);
}

#[test]
fn focused_audio_curve_cut_retains_clips_and_commits_one_restoring_undo() {
    assert_focused_audio_curve_clipboard(true, false, false);
}

#[test]
fn focused_audio_curve_paste_selects_new_group_and_subsequent_cut_keeps_original() {
    assert_focused_audio_curve_clipboard(false, true, false);
}

#[test]
fn locked_audio_curve_copy_is_focusable_and_preserves_author_state() {
    assert_focused_audio_curve_clipboard(false, false, true);
}

fn assert_focused_audio_curve_clipboard(cut: bool, paste: bool, locked: bool) {
    use crate::app::ui_actions::audio_automation_edit_action;
    use mondrian_core::{ExactAutomationKeyframe, TimeScale};
    use mondrian_timeline::{
        inspect_audio_automation, AudioAutomationEdit, AudioAutomationEditRequest,
        AudioAutomationTarget, AudioChannelStripOwner,
    };
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    use mondrian_ui_core::types::KeyCode;
    use mondrian_ui_events::EventRouter;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 1600.0);
    let mut state = workspace_app_state_with_timed_solid();
    let sequence = state.active_sequence().expect("sequence");
    let target = AudioAutomationTarget::ChannelFader {
        owner: AudioChannelStripOwner::Track { track_id: sequence.audio_tracks[0].id },
    };
    let time = sequence
        .total_duration()
        .expect("duration")
        .checked_scale(TimeScale::new(1, 2).expect("half"))
        .expect("middle");
    let keyframe = ExactAutomationKeyframe::linear(time, -24.125);
    let key_id = keyframe.id;
    state
        .dispatch_action(audio_automation_edit_action(AudioAutomationEditRequest {
            target: target.clone(),
            edit: AudioAutomationEdit::UpsertKeyframe { keyframe },
        }))
        .expect("authored audio key");
    if locked {
        state.active_sequence_mut_uncommitted().expect("locked fixture").audio_tracks[0]
            .is_locked = true;
    }
    let original = state.active_sequence().expect("original").clone();
    let generation = state.project_author_generation();
    let history = state.authoring_history().expect("history").diagnostics();
    assert!(state.active_clipboard_kind().is_none());
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences {
            workspace_preset: WorkspacePreset::Audio,
            ..Default::default()
        },
        temp_preferences_path("focused-audio-clipboard"),
    );
    expand_first_mixer_strip(&mut host, bounds);
    fn find_audio_curve(widget: &dyn Widget, in_mixer: bool) -> Option<mondrian_ui_core::WidgetId> {
        let in_mixer = in_mixer || widget.panel_kind() == Some(PanelKind::Mixer);
        if in_mixer
            && widget
                .as_any()
                .and_then(|value| value.downcast_ref::<mondrian_ui_widgets::CurveEditor>())
                .is_some_and(|curve| curve.points().len() == 3)
        {
            return Some(widget.id());
        }
        (0..widget.child_count()).find_map(|index| {
            widget.child(index).and_then(|child| find_audio_curve(child, in_mixer))
        })
    }
    let curve_id = find_audio_curve(host.active_root(), false)
        .expect("actual audio curve with one authored key and two virtual boundaries");
    let point = {
        let tree = WidgetTreeView::new(host.active_root_mut());
        let editor = tree
            .get(curve_id)
            .expect("curve")
            .as_any()
            .expect("type")
            .downcast_ref::<mondrian_ui_widgets::CurveEditor>()
            .expect("editor");
        editor.point_position(editor.points()[1])
    };
    let pending = PendingUiActions::default();
    let dispatch = |action| pending.push(action);
    let mut router = EventRouter::new(host.active_root().id());
    for event in [
        UiEvent::MouseDown {
            position: point,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::MouseUp {
            position: point,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::KeyDown { key: KeyCode::A, modifiers: Modifiers::ctrl() },
        UiEvent::KeyDown {
            key: if cut { KeyCode::X } else { KeyCode::C },
            modifiers: Modifiers::ctrl(),
        },
    ] {
        router.route(
            event,
            &mut WidgetTreeView::new(host.active_root_mut()),
            &dispatch,
        );
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    }
    assert_eq!(
        host.app_state().active_clipboard_kind(),
        Some(crate::app::AppClipboardKind::AudioAutomation),
        "focused audio keys must be captured into the sole App clipboard"
    );
    let after = host.app_state().active_sequence().expect("after").clone();
    assert_eq!(
        after.video_tracks, original.video_tracks,
        "audio Cut cannot cut Clips"
    );
    let inspection = inspect_audio_automation(&after, &target).expect("same stable target");
    if cut {
        assert!(inspection.curve().is_none_or(|curve| curve.keyframes.is_empty()));
        assert_eq!(host.app_state().project_author_generation(), generation + 1);
        assert_eq!(
            host.app_state()
                .authoring_history()
                .expect("history")
                .diagnostics()
                .undo_entries,
            history.undo_entries + 1
        );
        pending.push(Action::Undo);
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        assert!(host
            .app_state()
            .active_sequence()
            .expect("one Undo")
            .author_state_eq_ignoring_revision(&original));
    } else {
        assert_eq!(inspection.curve().expect("curve").keyframes[0].id, key_id);
        assert!(after.author_state_eq_ignoring_revision(&original));
        assert_eq!(host.app_state().project_author_generation(), generation);
        assert_eq!(
            host.app_state().authoring_history().expect("history").diagnostics(),
            history
        );
        if locked {
            assert_eq!(router.focused(), Some(curve_id));
            let original_points = {
                let tree = WidgetTreeView::new(host.active_root_mut());
                let editor = tree
                    .get(curve_id)
                    .expect("read-only curve")
                    .as_any()
                    .expect("type")
                    .downcast_ref::<mondrian_ui_widgets::CurveEditor>()
                    .expect("editor");
                assert!(editor.can_focus() && !editor.is_editable());
                let node = editor.accessibility().expect("accessible read-only curve");
                assert!(node.state.read_only && !node.state.disabled);
                editor.points().to_vec()
            };
            for (key, modifiers) in [
                (KeyCode::X, Modifiers::ctrl()),
                (KeyCode::V, Modifiers::ctrl()),
                (KeyCode::Delete, Modifiers::none()),
                (KeyCode::Backspace, Modifiers::none()),
                (KeyCode::Up, Modifiers::none()),
                (KeyCode::Down, Modifiers::shift()),
                (KeyCode::Left, Modifiers::none()),
                (KeyCode::Right, Modifiers::shift()),
            ] {
                router.route(
                    UiEvent::KeyDown { key, modifiers },
                    &mut WidgetTreeView::new(host.active_root_mut()),
                    &dispatch,
                );
                host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
            }
            for event in [
                UiEvent::MouseDown {
                    position: point,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                UiEvent::MouseMove {
                    position: Point::new(point.x + 20.0, point.y - 10.0),
                    modifiers: Modifiers::none(),
                },
                UiEvent::MouseUp {
                    position: Point::new(point.x + 20.0, point.y - 10.0),
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
            ] {
                router.route(
                    event,
                    &mut WidgetTreeView::new(host.active_root_mut()),
                    &dispatch,
                );
                host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
            }
            let tree = WidgetTreeView::new(host.active_root_mut());
            let editor = tree
                .get(curve_id)
                .expect("read-only curve")
                .as_any()
                .expect("type")
                .downcast_ref::<mondrian_ui_widgets::CurveEditor>()
                .expect("editor");
            assert_eq!(editor.points(), original_points);
            assert!(!editor.has_active_pointer_interaction());
            assert!(host
                .app_state()
                .active_sequence()
                .expect("unchanged")
                .author_state_eq_ignoring_revision(&original));
            assert_eq!(host.app_state().project_author_generation(), generation);
            assert_eq!(
                host.app_state().authoring_history().expect("history").diagnostics(),
                history
            );
            assert_eq!(
                host.app_state().active_clipboard_kind(),
                Some(crate::app::AppClipboardKind::AudioAutomation)
            );
        }
        if paste {
            router.route(
                UiEvent::KeyDown { key: KeyCode::V, modifiers: Modifiers::ctrl() },
                &mut WidgetTreeView::new(host.active_root_mut()),
                &dispatch,
            );
            host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
            let pasted_state = host.app_state().active_sequence().expect("pasted").clone();
            let pasted_keys = inspect_audio_automation(&pasted_state, &target)
                .expect("target")
                .curve()
                .expect("curve")
                .keyframes
                .clone();
            assert_eq!(pasted_keys.len(), 2);
            let fresh = pasted_keys.iter().find(|key| key.id != key_id).expect("fresh key").id;
            assert_eq!(host.app_state().project_author_generation(), generation + 1);
            let refreshed_id =
                panel_curve_with_point_count(host.active_root(), PanelKind::Mixer, false, 3)
                    .expect("refreshed audio curve");
            assert_eq!(
                router.focused(),
                Some(refreshed_id),
                "Paste keeps the audio keyboard owner"
            );
            {
                let tree = WidgetTreeView::new(host.active_root_mut());
                let editor = tree
                    .get(refreshed_id)
                    .expect("curve")
                    .as_any()
                    .expect("type")
                    .downcast_ref::<mondrian_ui_widgets::CurveEditor>()
                    .expect("editor");
                assert_eq!(
                    editor.selected_keyframe_ids(),
                    vec![fresh],
                    "Paste must select the new group instead of leaving the original keys selected"
                );
            }
            router.route(
                UiEvent::KeyDown { key: KeyCode::X, modifiers: Modifiers::ctrl() },
                &mut WidgetTreeView::new(host.active_root_mut()),
                &dispatch,
            );
            host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
            let cut_state = host.app_state().active_sequence().expect("focused Cut").clone();
            let remaining = inspect_audio_automation(&cut_state, &target)
                .expect("target")
                .curve()
                .expect("original still present")
                .keyframes
                .clone();
            assert_eq!(remaining.len(), 1);
            assert_eq!(
                remaining[0].id, key_id,
                "Cut after Paste cannot remove the original group"
            );
            assert_eq!(host.app_state().project_author_generation(), generation + 2);
            pending.push(Action::Undo);
            host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
            assert!(host
                .app_state()
                .active_sequence()
                .expect("one Undo")
                .author_state_eq_ignoring_revision(&pasted_state));
        }
    }
}

#[test]
fn focused_curve_cut_keeps_clip_and_removes_only_the_complete_key_group() {
    use mondrian_core::automation::{Keyframe, PropertyMutation};
    use mondrian_core::{PropertyHost, TimeScale};
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    use mondrian_ui_core::types::KeyCode;
    use mondrian_ui_events::EventRouter;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 1600.0);
    let mut state = workspace_app_state_with_timed_solid();
    let sequence = state.active_sequence_mut_uncommitted().expect("fixture");
    let track_id = sequence.video_tracks[0].id;
    let clip = &mut sequence.video_tracks[0].clips[0];
    let clip_id = clip.id;
    let duration = clip.duration;
    for (time, value) in [
        (TimelineTime::ZERO, 0.25),
        (
            duration.checked_scale(TimeScale::new(1, 2).expect("half")).expect("middle"),
            0.5,
        ),
        (duration, 0.75),
    ] {
        clip.apply_property_mutation(PropertyMutation::SetKeyframe {
            path: mondrian_timeline::clip::Transform2D::OPACITY_PATH.into(),
            keyframe: Keyframe::linear(time, mondrian_core::PropertyValue::Float(value)),
        })
        .expect("seed key");
    }
    state.selection.selected_clips =
        vec![crate::app::SelectedClipRef { track_id, clip_id, is_video_track: true }];
    let original = state.active_sequence().expect("original").clone();
    let generation = state.project_author_generation();
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        temp_preferences_path("focused-cut-owner"),
    );
    TreeWalker::layout(host.active_root_mut(), bounds);
    let curve_id = panel_curve_with_point_count(host.active_root(), PanelKind::Inspector, false, 3)
        .expect("opacity curve");
    let point = {
        let tree = WidgetTreeView::new(host.active_root_mut());
        let editor = tree
            .get(curve_id)
            .expect("curve")
            .as_any()
            .expect("downcast")
            .downcast_ref::<mondrian_ui_widgets::CurveEditor>()
            .expect("editor");
        editor.point_position(editor.points()[1])
    };
    let pending = PendingUiActions::default();
    let dispatch = |action| pending.push(action);
    let mut router = EventRouter::new(host.active_root().id());
    for event in [
        UiEvent::MouseDown {
            position: point,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::MouseUp {
            position: point,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::KeyDown { key: KeyCode::A, modifiers: Modifiers::ctrl() },
        UiEvent::KeyDown { key: KeyCode::X, modifiers: Modifiers::ctrl() },
    ] {
        router.route(
            event,
            &mut WidgetTreeView::new(host.active_root_mut()),
            &dispatch,
        );
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    }
    let sequence = host.app_state().active_sequence().expect("after Cut").clone();
    let clip = sequence
        .find_clip(clip_id)
        .expect("focused curve Cut must retain its owning Clip");
    let bag = clip.intrinsic_parameter_bag();
    assert!(bag
        .property(mondrian_timeline::clip::Transform2D::OPACITY_PATH)
        .expect("opacity")
        .channels()
        .iter()
        .all(|channel| channel.keyframes().is_empty()));
    assert_eq!(
        host.app_state().active_clipboard_kind(),
        Some(crate::app::AppClipboardKind::AnimationKeyframes)
    );
    assert_eq!(host.app_state().project_author_generation(), generation + 1);
    pending.push(Action::Undo);
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert!(host
        .app_state()
        .active_sequence()
        .expect("one Undo")
        .author_state_eq_ignoring_revision(&original));
}

#[test]
fn command_menu_save_commits_the_preserved_text_draft_before_saving() {
    assert_command_menu_text_session(false);
}

#[test]
fn command_menu_cancel_preserves_text_draft_and_cancels_only_ime_preedit() {
    assert_command_menu_text_session(true);
}

#[test]
fn command_menu_multiline_failed_cut_keeps_text_and_never_cuts_clip() {
    assert_command_menu_multiline_cut(false);
}

#[test]
fn command_menu_multiline_read_only_refuses_cut_without_clip_fallback() {
    assert_command_menu_multiline_cut(true);
}

fn assert_command_menu_multiline_cut(read_only: bool) {
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    use mondrian_ui_core::types::KeyCode;
    use mondrian_ui_core::widget::EditCommand;
    use mondrian_ui_events::EventRouter;
    use mondrian_ui_widgets::menu::{Dropdown, DropdownTriggerStyle, MenuItem};
    use mondrian_ui_widgets::{FlexChild, FlexContainer, MultilineTextInput};
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let text = "第一行🙂\nsecond line";
    let input = MultilineTextInput::new("Title").with_text(text).read_only(read_only);
    let input_id = input.id();
    let menu = Dropdown::new("Edit", vec![MenuItem::focused("Cut", EditCommand::Cut)])
        .with_trigger_style(DropdownTriggerStyle::MenuBar);
    let menu_id = menu.id();
    let mut root = FlexContainer::row(vec![
        FlexChild::fixed(Box::new(input)),
        FlexChild::fixed(Box::new(menu)),
    ]);
    TreeWalker::layout(&mut root, Rect::new(0.0, 0.0, 600.0, 200.0));
    {
        let mut tree = WidgetTreeView::new(&mut root);
        tree.get_mut(input_id).expect("input").layout(Rect::new(0.0, 0.0, 200.0, 80.0));
        tree.get_mut(menu_id).expect("menu").layout(Rect::new(220.0, 0.0, 80.0, 24.0));
    }
    let mut router = EventRouter::new(root.id());
    let actions = std::cell::RefCell::new(Vec::new());
    let dispatch = |action| actions.borrow_mut().push(action);
    for event in [
        UiEvent::MouseDown {
            position: Point::new(20.0, 16.0),
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::MouseUp {
            position: Point::new(20.0, 16.0),
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::KeyDown {
            key: KeyCode::A,
            modifiers: crate::app_ui::test_utils::primary_text_modifiers(),
        },
        UiEvent::MouseDown {
            position: Point::new(230.0, 12.0),
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::MouseUp {
            position: Point::new(230.0, 12.0),
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
    ] {
        router.route(event, &mut WidgetTreeView::new(&mut root), &dispatch);
    }
    assert!(
        actions.borrow().is_empty(),
        "failed text clipboard write cannot fall through to Clip Cut"
    );
    if read_only {
        assert_eq!(
            router.focused(),
            Some(menu_id),
            "disabled Cut cannot activate"
        );
        router.route(
            UiEvent::KeyDown {
                key: KeyCode::X,
                modifiers: crate::app_ui::test_utils::primary_text_modifiers(),
            },
            &mut WidgetTreeView::new(&mut root),
            &dispatch,
        );
        assert!(
            actions.borrow().is_empty(),
            "read-only shortcut is an owned refusal"
        );
    }
    assert_eq!(router.focused(), Some(input_id));
    let tree = WidgetTreeView::new(&mut root);
    let input = tree
        .get(input_id)
        .expect("input")
        .as_any()
        .expect("downcast")
        .downcast_ref::<MultilineTextInput>()
        .expect("MultilineTextInput");
    assert_eq!(
        input.text(),
        text,
        "failed clipboard write preserves Unicode text"
    );
    assert_eq!(
        input.edit_command_available(EditCommand::Cut),
        Some(!read_only),
        "selection and read-only availability survive command chrome"
    );
}

fn assert_command_menu_text_session(cancel_ime: bool) {
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    use mondrian_ui_core::types::KeyCode;
    use mondrian_ui_events::EventRouter;
    use mondrian_ui_widgets::menu::{Dropdown, DropdownTriggerStyle, MenuItem};
    use mondrian_ui_widgets::{FlexChild, FlexContainer, TextInput};
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let committed = Action::Custom {
        namespace: "test.editor".into(),
        name: "commit-name".into(),
        payload: serde_json::json!({"text": "after🙂"}),
    };
    let input = TextInput::new("Name").with_text("before").on_commit(|text| {
        Some(Action::Custom {
            namespace: "test.editor".into(),
            name: "commit-name".into(),
            payload: serde_json::json!({"text": text}),
        })
    });
    let input_id = input.id();
    let menu = Dropdown::new("File", vec![MenuItem::new("Save", Action::SaveProject)])
        .with_trigger_style(DropdownTriggerStyle::MenuBar);
    let menu_id = menu.id();
    let mut root = FlexContainer::row(vec![
        FlexChild::fixed(Box::new(input)),
        FlexChild::fixed(Box::new(menu)),
    ]);
    TreeWalker::layout(&mut root, Rect::new(0.0, 0.0, 600.0, 200.0));
    {
        let mut tree = WidgetTreeView::new(&mut root);
        tree.get_mut(input_id).expect("input").layout(Rect::new(0.0, 0.0, 200.0, 32.0));
        tree.get_mut(menu_id).expect("menu").layout(Rect::new(220.0, 0.0, 80.0, 24.0));
    }
    let mut router = EventRouter::new(root.id());
    let actions = std::cell::RefCell::new(Vec::new());
    let dispatch = |action| actions.borrow_mut().push(action);
    let mut events = vec![
        UiEvent::MouseDown {
            position: Point::new(20.0, 16.0),
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::MouseUp {
            position: Point::new(20.0, 16.0),
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::KeyDown {
            key: KeyCode::A,
            modifiers: crate::app_ui::test_utils::primary_text_modifiers(),
        },
        UiEvent::TextInput("after🙂".into()),
        UiEvent::MouseDown {
            position: Point::new(230.0, 12.0),
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::MouseUp {
            position: Point::new(230.0, 12.0),
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
    ];
    if cancel_ime {
        events.insert(4, UiEvent::ImePreedit("未确认".into()));
    }
    for event in events {
        assert_eq!(
            router.route(event, &mut WidgetTreeView::new(&mut root), &dispatch),
            EventResult::Handled
        );
    }
    assert!(
        actions.borrow().is_empty(),
        "opening chrome preserves the pending text session"
    );
    assert_eq!(router.focused(), Some(menu_id));
    if cancel_ime {
        router.route(
            UiEvent::KeyDown { key: KeyCode::Escape, modifiers: Modifiers::none() },
            &mut WidgetTreeView::new(&mut root),
            &dispatch,
        );
        assert_eq!(router.focused(), Some(input_id));
        let tree = WidgetTreeView::new(&mut root);
        let input = tree
            .get(input_id)
            .expect("input")
            .as_any()
            .expect("downcast")
            .downcast_ref::<TextInput>()
            .expect("TextInput");
        assert_eq!(
            input.text(),
            "after🙂",
            "confirmed draft survives menu cancel"
        );
        assert!(
            !input.is_composing(),
            "IME was disabled for command chrome; provisional preedit cannot remain live"
        );
        assert!(
            actions.borrow().is_empty(),
            "menu cancellation does not confirm the draft"
        );
        for event in [
            UiEvent::MouseDown {
                position: Point::new(230.0, 12.0),
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            UiEvent::MouseUp {
                position: Point::new(230.0, 12.0),
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
        ] {
            router.route(event, &mut WidgetTreeView::new(&mut root), &dispatch);
        }
    }
    router.route(
        UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
        &mut WidgetTreeView::new(&mut root),
        &dispatch,
    );
    assert_eq!(
        actions.borrow().as_slice(),
        &[committed, Action::SaveProject],
        "Save must observe the confirmed text before taking its author snapshot"
    );
    assert_eq!(router.focused(), Some(input_id));
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RootCurveMenuOperation {
    CutClick,
    CutAfterFileHover,
    CancelAfterFileHover,
    CutShortcut,
    CutCustomShortcut,
    CopyPaste,
    ReadOnlyCopy,
    Cancel,
    EmptyCut,
}

#[test]
fn root_menu_router_switch_preserves_original_curve_cut_owner_and_one_undo() {
    assert_root_curve_menu_operation(RootCurveMenuOperation::CutAfterFileHover);
}

#[test]
fn root_menu_router_switch_cancel_preserves_original_curve_selection() {
    assert_root_curve_menu_operation(RootCurveMenuOperation::CancelAfterFileHover);
}

#[test]
fn root_edit_menu_cut_uses_original_focused_curve_owner() {
    assert_root_curve_menu_operation(RootCurveMenuOperation::CutClick);
}

#[test]
fn root_edit_menu_shortcut_cuts_only_original_curve_keys() {
    assert_root_curve_menu_operation(RootCurveMenuOperation::CutShortcut);
}

#[test]
fn root_edit_menu_custom_shortcut_keeps_the_original_curve_owner() {
    assert_root_curve_menu_operation(RootCurveMenuOperation::CutCustomShortcut);
}

#[test]
fn root_edit_menu_copy_paste_preserves_exact_curve_owner_and_one_undo() {
    assert_root_curve_menu_operation(RootCurveMenuOperation::CopyPaste);
}

#[test]
fn root_edit_menu_cancel_preserves_curve_selection_and_author_state() {
    assert_root_curve_menu_operation(RootCurveMenuOperation::Cancel);
}

#[test]
fn root_edit_menu_empty_curve_cut_cannot_fall_through_to_clip() {
    assert_root_curve_menu_operation(RootCurveMenuOperation::EmptyCut);
}

#[test]
fn root_edit_menu_locked_curve_copies_and_refuses_cut_paste_without_clip_fallback() {
    assert_root_curve_menu_operation(RootCurveMenuOperation::ReadOnlyCopy);
}

#[test]
fn inspector_group_pointer_grab_retains_the_complete_stable_selection() {
    assert_inspector_group_pointer_transform(mondrian_core::InterpolationType::Linear, false);
}

#[test]
fn inspector_auto_group_pointer_transform_preserves_history_and_reopen() {
    assert_inspector_group_pointer_transform(mondrian_core::InterpolationType::AutoBezier, false);
}

#[test]
fn inspector_continuous_group_pointer_transform_preserves_history_and_reopen() {
    assert_inspector_group_pointer_transform(
        mondrian_core::InterpolationType::ContinuousBezier,
        false,
    );
}

#[test]
fn inspector_auto_marquee_then_group_pointer_preserves_history_and_reopen() {
    assert_inspector_group_pointer_transform(mondrian_core::InterpolationType::AutoBezier, true);
}

#[test]
fn inspector_continuous_marquee_then_group_pointer_preserves_history_and_reopen() {
    assert_inspector_group_pointer_transform(
        mondrian_core::InterpolationType::ContinuousBezier,
        true,
    );
}

fn assert_inspector_group_pointer_transform(
    interpolation: mondrian_core::InterpolationType,
    marquee: bool,
) {
    use mondrian_core::automation::{Keyframe, PropertyMutation};
    use mondrian_core::{PropertyHost, TimeScale};
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    use mondrian_ui_events::EventRouter;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 1600.0);
    let mut state = workspace_app_state_with_timed_solid();
    let sequence = state.active_sequence_mut_uncommitted().expect("fixture");
    let track_id = sequence.video_tracks[0].id;
    let clip = &mut sequence.video_tracks[0].clips[0];
    let clip_id = clip.id;
    let duration = clip.duration;
    let mut ids = Vec::new();
    for (numerator, value) in [(1, 0.25), (2, 0.5), (4, 0.75)] {
        let key = Keyframe::from_preset(
            duration
                .checked_scale(TimeScale::new(numerator, 5).expect("ratio"))
                .expect("time"),
            mondrian_core::PropertyValue::Float(value),
            interpolation,
        );
        ids.push(key.id);
        clip.apply_property_mutation(PropertyMutation::SetKeyframe {
            path: mondrian_timeline::clip::Transform2D::OPACITY_PATH.into(),
            keyframe: key,
        })
        .expect("seed");
    }
    state.selection.selected_clips =
        vec![crate::app::SelectedClipRef { track_id, clip_id, is_video_track: true }];
    let original = state.active_sequence().expect("origin").clone();
    let generation = state.project_author_generation();
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        temp_preferences_path("group-pointer-owner"),
    );
    TreeWalker::layout(host.active_root_mut(), bounds);
    let curve_id = panel_curve_with_point_count(host.active_root(), PanelKind::Inspector, false, 5)
        .expect("three author keys with two virtual boundaries");
    let positions = {
        let tree = WidgetTreeView::new(host.active_root_mut());
        let editor = tree
            .get(curve_id)
            .expect("curve")
            .as_any()
            .expect("type")
            .downcast_ref::<mondrian_ui_widgets::CurveEditor>()
            .expect("editor");
        [
            editor.point_position(editor.points()[1]),
            editor.point_position(editor.points()[2]),
        ]
    };
    let history = host.app_state().authoring_history().expect("history").diagnostics();
    let pending = PendingUiActions::default();
    let dispatch = |action| pending.push(action);
    let mut router = EventRouter::new(host.active_root().id());
    if marquee {
        let origin = Point::new(
            positions[0].x - 12.0,
            positions[0].y.max(positions[1].y) + 12.0,
        );
        let end = Point::new(
            positions[1].x + 12.0,
            positions[0].y.min(positions[1].y) - 12.0,
        );
        for event in [
            UiEvent::MouseDown {
                position: origin,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            UiEvent::MouseMove { position: end, modifiers: Modifiers::none() },
            UiEvent::MouseMove { position: end, modifiers: Modifiers::none() },
            UiEvent::MouseUp {
                position: end,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
        ] {
            router.route(
                event,
                &mut WidgetTreeView::new(host.active_root_mut()),
                &dispatch,
            );
            host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
            assert!(host
                .app_state()
                .active_sequence()
                .expect("unchanged selection")
                .author_state_eq_ignoring_revision(&original));
            assert_eq!(host.app_state().project_author_generation(), generation);
            assert_eq!(
                host.app_state()
                    .authoring_history()
                    .expect("no selection history")
                    .diagnostics(),
                history
            );
        }
        assert!(router.captured().is_none());
    } else {
        for position in positions {
            for event in [
                UiEvent::MouseDown {
                    position,
                    button: MouseButton::Left,
                    modifiers: Modifiers::shift(),
                },
                UiEvent::MouseUp {
                    position,
                    button: MouseButton::Left,
                    modifiers: Modifiers::shift(),
                },
            ] {
                router.route(
                    event,
                    &mut WidgetTreeView::new(host.active_root_mut()),
                    &dispatch,
                );
                host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
            }
        }
    }
    {
        let tree = WidgetTreeView::new(host.active_root_mut());
        let editor = tree
            .get(curve_id)
            .expect("selected curve")
            .as_any()
            .expect("type")
            .downcast_ref::<mondrian_ui_widgets::CurveEditor>()
            .expect("editor");
        assert_eq!(editor.selected_keyframe_ids(), ids[..2]);
    }
    router.route(
        UiEvent::MouseDown {
            position: positions[0],
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        &mut WidgetTreeView::new(host.active_root_mut()),
        &dispatch,
    );
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    let tree = WidgetTreeView::new(host.active_root_mut());
    let editor = tree
        .get(curve_id)
        .expect("grabbed curve")
        .as_any()
        .expect("type")
        .downcast_ref::<mondrian_ui_widgets::CurveEditor>()
        .expect("editor");
    assert_eq!(
        editor.selected_keyframe_ids(),
        ids[..2],
        "grabbing an already-selected key must retain the complete movement group"
    );
    assert_eq!(router.focused(), Some(curve_id));
    assert_eq!(router.captured(), Some(curve_id));
    assert!(host
        .app_state()
        .active_sequence()
        .expect("grab only")
        .author_state_eq_ignoring_revision(&original));
    assert_eq!(host.app_state().project_author_generation(), generation);
    assert_eq!(
        host.app_state().authoring_history().expect("history").diagnostics(),
        history
    );
    fn keys(
        sequence: &mondrian_timeline::Sequence,
        clip_id: mondrian_core::ClipId,
    ) -> Vec<Keyframe<mondrian_core::automation::AnimationChannelValue>> {
        sequence
            .find_clip(clip_id)
            .expect("owning Clip")
            .intrinsic_parameter_bag()
            .property(mondrian_timeline::clip::Transform2D::OPACITY_PATH)
            .expect("opacity")
            .channel(0)
            .expect("channel")
            .keyframes()
            .to_vec()
    }
    let source = keys(&original, clip_id);
    let mut first_delta: Option<(f64, f64)> = None;
    let end_point = Point::new(positions[0].x + 24.0, positions[0].y - 24.0);
    for multiplier in [1.0, 2.0, 2.0] {
        router.route(
            UiEvent::MouseMove {
                position: Point::new(
                    positions[0].x + 12.0 * multiplier,
                    positions[0].y - 12.0 * multiplier,
                ),
                modifiers: Modifiers::none(),
            },
            &mut WidgetTreeView::new(host.active_root_mut()),
            &dispatch,
        );
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        let current = keys(
            host.app_state().active_sequence().expect("live group"),
            clip_id,
        );
        let time_delta = current[0].time.checked_sub(source[0].time).expect("translation");
        let value_delta = current[0].value.projection() - source[0].value.projection();
        assert!(time_delta > TimelineTime::ZERO && value_delta > 0.0);
        assert_eq!(
            current[1].time.checked_sub(source[1].time).expect("second translation"),
            time_delta
        );
        assert!(
            (current[1].value.projection() - source[1].value.projection() - value_delta).abs()
                < 1e-6
        );
        assert_eq!(current[2].id, source[2].id);
        assert_eq!(current[2].time, source[2].time);
        assert_eq!(current[2].value, source[2].value);
        assert_eq!(current[2].temporal_flags, source[2].temporal_flags);
        if interpolation == mondrian_core::InterpolationType::Linear {
            assert_eq!(
                current[2], source[2],
                "unselected linear key remains untouched"
            );
        }
        let draft_history =
            host.app_state().authoring_history().expect("draft history").diagnostics();
        assert_eq!(draft_history.pending_entries, 1);
        assert_eq!(draft_history.undo_entries, history.undo_entries + 1);
        assert_eq!(draft_history.retained_bytes, history.retained_bytes);
        assert!(draft_history.pending_retained_bytes <= draft_history.budget.max_pending_bytes);
        assert_eq!(
            draft_history.branch_discarded_entries,
            history.branch_discarded_entries
        );
        if let Some((first_time, first_value)) = first_delta {
            assert!(
                time_delta.to_f64() <= first_time * 2.2,
                "successive moves use the grab origin"
            );
            assert!((value_delta - first_value * 2.0).abs() < 1e-6);
        } else {
            first_delta = Some((time_delta.to_f64(), value_delta));
        }
        let tree = WidgetTreeView::new(host.active_root_mut());
        let editor = tree
            .get(curve_id)
            .expect("live curve")
            .as_any()
            .expect("type")
            .downcast_ref::<mondrian_ui_widgets::CurveEditor>()
            .expect("editor");
        assert_eq!(editor.selected_keyframe_ids(), ids[..2]);
    }
    router.route(
        UiEvent::MouseUp {
            position: end_point,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        &mut WidgetTreeView::new(host.active_root_mut()),
        &dispatch,
    );
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert!(router.captured().is_none());
    assert!(host.app_state().active_parameter_gesture.is_none());
    let accepted = host.app_state().active_sequence().expect("accepted").clone();
    assert_eq!(
        host.app_state()
            .animation_selection
            .selected_keyframes
            .iter()
            .map(|key| key.keyframe_id)
            .collect::<std::collections::HashSet<_>>(),
        ids[..2].iter().copied().collect::<std::collections::HashSet<_>>(),
        "committing the draft retains the complete group in the sole App selection"
    );
    assert_eq!(
        host.app_state()
            .authoring_history()
            .expect("one history entry")
            .diagnostics()
            .undo_entries,
        history.undo_entries + 1
    );
    pending.push(Action::Undo);
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert!(host
        .app_state()
        .active_sequence()
        .expect("Undo group")
        .author_state_eq_ignoring_revision(&original));
    let undo_history = host.app_state().authoring_history().expect("live Redo").diagnostics();
    assert_eq!(undo_history.redo_entries, history.redo_entries + 1);
    for event in [
        UiEvent::MouseDown {
            position: positions[0],
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::MouseMove { position: end_point, modifiers: Modifiers::none() },
        UiEvent::MouseMove {
            position: Point::new(positions[0].x + 10000.0, end_point.y),
            modifiers: Modifiers::none(),
        },
    ] {
        router.route(
            event,
            &mut WidgetTreeView::new(host.active_root_mut()),
            &dispatch,
        );
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    }
    assert!(
        host.app_state()
            .active_sequence()
            .expect("refused motion")
            .author_state_eq_ignoring_revision(&accepted),
        "after refusal: {:?}; prior accepted: {:?}; capture: {:?}",
        keys(
            host.app_state().active_sequence().expect("current"),
            clip_id
        ),
        keys(&accepted, clip_id),
        router.captured()
    );
    for event in [
        UiEvent::MouseMove {
            position: positions[0],
            modifiers: Modifiers::none(),
        },
        UiEvent::MouseUp {
            position: positions[0],
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
    ] {
        router.route(
            event,
            &mut WidgetTreeView::new(host.active_root_mut()),
            &dispatch,
        );
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    }
    assert!(router.captured().is_none());
    assert!(host.app_state().active_parameter_gesture.is_none());
    assert!(host
        .app_state()
        .active_sequence()
        .expect("returned group")
        .author_state_eq_ignoring_revision(&original));
    assert_eq!(
        host.app_state().authoring_history().expect("retained Redo").diagnostics(),
        undo_history
    );
    for termination in [
        UiEvent::KeyDown {
            key: mondrian_ui_core::types::KeyCode::Escape,
            modifiers: Modifiers::none(),
        },
        UiEvent::FocusLost,
    ] {
        for event in [
            UiEvent::MouseDown {
                position: positions[0],
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            UiEvent::MouseMove { position: end_point, modifiers: Modifiers::none() },
        ] {
            router.route(
                event,
                &mut WidgetTreeView::new(host.active_root_mut()),
                &dispatch,
            );
            host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        }
        assert!(router.captured().is_some());
        assert!(host.app_state().active_parameter_gesture.is_some());
        assert!(!host
            .app_state()
            .active_sequence()
            .expect("active group")
            .author_state_eq_ignoring_revision(&original));
        let finishing = matches!(&termination, UiEvent::FocusLost);
        router.route(
            termination,
            &mut WidgetTreeView::new(host.active_root_mut()),
            &dispatch,
        );
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        assert!(router.captured().is_none());
        assert!(host.app_state().active_parameter_gesture.is_none());
        if finishing {
            assert!(host
                .app_state()
                .active_sequence()
                .expect("focus-loss completion")
                .author_state_eq_ignoring_revision(&accepted));
            let finished_history =
                host.app_state().authoring_history().expect("finished history").diagnostics();
            assert_eq!(finished_history.pending_entries, 0);
            assert_eq!(finished_history.undo_entries, history.undo_entries + 1);
            assert_eq!(finished_history.redo_entries, 0);
            pending.push(Action::Undo);
            host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        }
        assert!(host
            .app_state()
            .active_sequence()
            .expect("cancelled group")
            .author_state_eq_ignoring_revision(&original));
        if !finishing {
            assert_eq!(
                host.app_state()
                    .authoring_history()
                    .expect("Escape preserved Redo")
                    .diagnostics(),
                undo_history
            );
        }
    }
    let save_history =
        host.app_state().authoring_history().expect("live terminal Redo").diagnostics();
    assert_eq!(save_history.undo_entries, undo_history.undo_entries);
    assert_eq!(save_history.redo_entries, undo_history.redo_entries);
    assert_eq!(save_history.pending_entries, 0);
    let directory = tempfile::tempdir().expect("archives");
    let undone_path = directory.path().join("组拖动撤销🙂.mdp");
    host.app_state
        .borrow_mut()
        .save_project_file_as(undone_path.clone())
        .expect("save Undo");
    assert_eq!(
        host.app_state().authoring_history().expect("saved live Redo").diagnostics(),
        save_history
    );
    pending.push(Action::Redo);
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert!(host
        .app_state()
        .active_sequence()
        .expect("Redo group")
        .author_state_eq_ignoring_revision(&accepted));
    let accepted_path = directory.path().join("组拖动重做🙂.mdp");
    host.app_state
        .borrow_mut()
        .save_project_file_as(accepted_path.clone())
        .expect("save Redo");
    drop(host);
    for (path, expected) in [(undone_path, original), (accepted_path, accepted)] {
        let mut reopened = AppState::new();
        reopened.open_project_file(path).expect("fresh Unicode reopen");
        assert!(reopened
            .active_sequence()
            .expect("reopened group")
            .author_state_eq_ignoring_revision(&expected));
        assert!(!reopened.can_undo_action() && !reopened.can_redo_action());
    }
}

fn edit_command_target(
    menu_bounds: Rect,
    trigger: Point,
    command: mondrian_ui_core::widget::EditCommand,
) -> (Point, String) {
    let rows = crate::app_ui::menu_bar::default_menu_items()
        .into_iter()
        .find(|(label, _)| *label == "编辑")
        .expect("semantic Edit model")
        .1;
    let theme = current_theme();
    let spacing = &theme.spacing;
    let mut y =
        menu_bounds.y + menu_bounds.height + spacing.menu_popup_gap + spacing.menu_popup_padding;
    for row in rows {
        if matches!(
            &row.command,
            mondrian_ui_widgets::menu::MenuItemCommand::Focused(actual) if *actual == command
        ) {
            return (
                Point::new(
                    trigger.x + spacing.menu_row_padding_x,
                    y + spacing.menu_item_height * 0.5,
                ),
                row.label,
            );
        }
        y += if row.is_separator() {
            spacing.md.min(spacing.menu_item_height)
        } else {
            spacing.menu_item_height
        };
    }
    panic!("missing focused edit command {command:?}");
}

fn assert_root_curve_menu_operation(operation: RootCurveMenuOperation) {
    use mondrian_core::automation::{Keyframe, PropertyMutation};
    use mondrian_core::{PropertyHost, TimeScale};
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    use mondrian_ui_core::types::KeyCode;
    use mondrian_ui_events::EventRouter;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 1600.0);
    let mut state = workspace_app_state_with_timed_solid();
    let sequence = state.active_sequence_mut_uncommitted().expect("fixture");
    let track_id = sequence.video_tracks[0].id;
    let clip = &mut sequence.video_tracks[0].clips[0];
    let clip_id = clip.id;
    let duration = clip.duration;
    for (time, value) in [
        (TimelineTime::ZERO, 0.25),
        (
            duration.checked_scale(TimeScale::new(1, 2).expect("half")).expect("middle"),
            0.5,
        ),
        (duration, 0.75),
    ] {
        clip.apply_property_mutation(PropertyMutation::SetKeyframe {
            path: mondrian_timeline::clip::Transform2D::OPACITY_PATH.into(),
            keyframe: Keyframe::linear(time, mondrian_core::PropertyValue::Float(value)),
        })
        .expect("seed key");
    }
    if operation == RootCurveMenuOperation::ReadOnlyCopy {
        sequence.video_tracks[0].is_locked = true;
    }
    state.selection.selected_clips =
        vec![crate::app::SelectedClipRef { track_id, clip_id, is_video_track: true }];
    let original = state.active_sequence().expect("original").clone();
    let generation = state.project_author_generation();
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        temp_preferences_path("root-menu-cut-owner"),
    );
    TreeWalker::layout(host.active_root_mut(), bounds);
    let curve_id = panel_curve_with_point_count(host.active_root(), PanelKind::Inspector, false, 3)
        .expect("opacity curve");
    let point = {
        let tree = WidgetTreeView::new(host.active_root_mut());
        let editor = tree
            .get(curve_id)
            .expect("curve")
            .as_any()
            .expect("downcast")
            .downcast_ref::<mondrian_ui_widgets::CurveEditor>()
            .expect("editor");
        editor.point_position(editor.points()[1])
    };
    let pending = PendingUiActions::default();
    let emitted = std::cell::RefCell::new(Vec::new());
    let dispatch = |action: Action| {
        emitted.borrow_mut().push(action.clone());
        pending.push(action);
    };
    let mut router = EventRouter::new(host.active_root().id());
    router.shortcut_manager_mut().register_global(
        mondrian_ui_core::shortcut::ShortcutBinding::ctrl(KeyCode::K),
        Action::Cut,
    );
    for event in [
        UiEvent::MouseDown {
            position: point,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::MouseUp {
            position: point,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::KeyDown { key: KeyCode::A, modifiers: Modifiers::ctrl() },
    ] {
        router.route(
            event,
            &mut WidgetTreeView::new(host.active_root_mut()),
            &dispatch,
        );
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    }
    if operation == RootCurveMenuOperation::EmptyCut {
        router.route(
            UiEvent::KeyDown { key: KeyCode::Escape, modifiers: Modifiers::none() },
            &mut WidgetTreeView::new(host.active_root_mut()),
            &dispatch,
        );
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    }
    let history_before = host
        .app_state()
        .authoring_history()
        .expect("history")
        .diagnostics()
        .undo_entries;
    fn command_menu_id(
        widget: &dyn Widget,
        names: [&str; 2],
    ) -> Option<mondrian_ui_core::WidgetId> {
        if widget.accessibility().is_some_and(|node| {
            node.role == mondrian_ui_core::widget::AccessibilityRole::Menu
                && node.name.as_deref().is_some_and(|name| names.contains(&name))
        }) {
            return Some(widget.id());
        }
        (0..widget.child_count())
            .find_map(|index| widget.child(index).and_then(|child| command_menu_id(child, names)))
    }
    TreeWalker::layout(host.active_root_mut(), bounds);
    let menu_id =
        command_menu_id(host.active_root(), ["编辑", "Edit"]).expect("real Edit menu trigger");
    let menu_bounds = host.root().menu_bar_bounds_for_test();
    let trigger_point = |id, host: &mut AppUiHost| {
        let tree = WidgetTreeView::new(host.active_root_mut());
        let menu = tree.get(id).expect("menu");
        (menu_bounds.x.floor() as i32..(menu_bounds.x + menu_bounds.width).ceil() as i32)
            .map(|x| Point::new(x as f32 + 0.5, menu_bounds.center().y))
            .find(|point| menu.hit_test(*point))
            .expect("laid out semantic trigger")
    };
    let menu_point = trigger_point(menu_id, &mut host);
    let file_point = if matches!(
        operation,
        RootCurveMenuOperation::CutAfterFileHover | RootCurveMenuOperation::CancelAfterFileHover
    ) {
        let file_id = command_menu_id(host.active_root(), ["文件", "File"]).expect("File trigger");
        Some(trigger_point(file_id, &mut host))
    } else {
        None
    };
    assert_eq!(router.focused(), Some(curve_id));
    use mondrian_ui_core::widget::EditCommand;
    let (cut_point, _) = edit_command_target(menu_bounds, menu_point, EditCommand::Cut);
    let (copy_point, _) = edit_command_target(menu_bounds, menu_point, EditCommand::Copy);
    let click = |position| {
        [
            UiEvent::MouseDown {
                position,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            UiEvent::MouseUp {
                position,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
        ]
    };
    let mut events = click(file_point.unwrap_or(menu_point)).to_vec();
    if file_point.is_some() {
        events.push(UiEvent::MouseMove { position: menu_point, modifiers: Modifiers::none() });
    }
    match operation {
        RootCurveMenuOperation::CutClick | RootCurveMenuOperation::CutAfterFileHover => {
            events.extend(click(cut_point))
        }
        RootCurveMenuOperation::CutShortcut | RootCurveMenuOperation::EmptyCut => {
            events.push(UiEvent::KeyDown { key: KeyCode::X, modifiers: Modifiers::ctrl() })
        }
        RootCurveMenuOperation::CutCustomShortcut => {
            events.push(UiEvent::KeyDown { key: KeyCode::K, modifiers: Modifiers::ctrl() })
        }
        RootCurveMenuOperation::Cancel | RootCurveMenuOperation::CancelAfterFileHover => {
            events.push(UiEvent::KeyDown { key: KeyCode::Escape, modifiers: Modifiers::none() })
        }
        RootCurveMenuOperation::ReadOnlyCopy => {
            events.extend(click(copy_point));
            events.extend(click(menu_point));
            events.push(UiEvent::KeyDown { key: KeyCode::X, modifiers: Modifiers::ctrl() });
            events.push(UiEvent::KeyDown { key: KeyCode::V, modifiers: Modifiers::ctrl() });
        }
        RootCurveMenuOperation::CopyPaste => {
            events.push(UiEvent::KeyDown { key: KeyCode::C, modifiers: Modifiers::ctrl() });
            events.extend(click(menu_point));
            events.push(UiEvent::KeyDown { key: KeyCode::V, modifiers: Modifiers::ctrl() });
        }
    }
    for event in events {
        assert_eq!(
            router.route(
                event,
                &mut WidgetTreeView::new(host.active_root_mut()),
                &dispatch
            ),
            EventResult::Handled,
            "actual menu opening and activation: {operation:?}"
        );
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        TreeWalker::layout(host.active_root_mut(), bounds);
    }
    assert_eq!(
        router.focused(),
        Some(curve_id),
        "menu restores editing focus"
    );
    assert!(
        !emitted
            .borrow()
            .iter()
            .any(|action| matches!(action, Action::Cut | Action::Copy | Action::Paste)),
        "a curve-owned command cannot fall through to generic Clip actions"
    );
    let sequence = host.app_state().active_sequence().expect("after Cut").clone();
    let clip = sequence
        .find_clip(clip_id)
        .expect("focused curve Cut must retain its owning Clip");
    let bag = clip.intrinsic_parameter_bag();
    let keys = bag
        .property(mondrian_timeline::clip::Transform2D::OPACITY_PATH)
        .expect("opacity")
        .channel(0)
        .expect("channel")
        .keyframes();
    if matches!(
        operation,
        RootCurveMenuOperation::Cancel
            | RootCurveMenuOperation::CancelAfterFileHover
            | RootCurveMenuOperation::EmptyCut
    ) {
        assert!(sequence.author_state_eq_ignoring_revision(&original));
        assert_eq!(host.app_state().project_author_generation(), generation);
        assert_eq!(host.app_state().active_clipboard_kind(), None);
        assert_eq!(
            host.app_state()
                .authoring_history()
                .expect("history")
                .diagnostics()
                .undo_entries,
            history_before
        );
        let tree = WidgetTreeView::new(host.active_root_mut());
        let curve = tree
            .get(curve_id)
            .expect("retained curve")
            .as_any()
            .expect("downcast")
            .downcast_ref::<mondrian_ui_widgets::CurveEditor>()
            .expect("curve");
        let expected = if matches!(
            operation,
            RootCurveMenuOperation::Cancel | RootCurveMenuOperation::CancelAfterFileHover
        ) {
            3
        } else {
            0
        };
        assert_eq!(
            curve.selected_keyframe_ids().len(),
            expected,
            "cancel retains the original local selection"
        );
        return;
    }
    if operation == RootCurveMenuOperation::ReadOnlyCopy {
        assert_eq!(keys.len(), 3);
        assert!(sequence.author_state_eq_ignoring_revision(&original));
        assert_eq!(host.app_state().project_author_generation(), generation);
        assert_eq!(
            host.app_state().active_clipboard_kind(),
            Some(crate::app::AppClipboardKind::AnimationKeyframes)
        );
        assert_eq!(
            host.app_state()
                .authoring_history()
                .expect("history")
                .diagnostics()
                .undo_entries,
            history_before
        );
        for event in [
            UiEvent::KeyDown { key: KeyCode::F10, modifiers: Modifiers::shift() },
            UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
        ] {
            assert_eq!(
                router.route(
                    event,
                    &mut WidgetTreeView::new(host.active_root_mut()),
                    &dispatch
                ),
                EventResult::Handled,
                "local menu has only Copy available"
            );
            host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        }
        assert_eq!(router.focused(), Some(curve_id));
        assert!(host
            .app_state()
            .active_sequence()
            .expect("local menu")
            .author_state_eq_ignoring_revision(&original));
        assert_eq!(host.app_state().project_author_generation(), generation);
        assert_eq!(
            host.app_state()
                .authoring_history()
                .expect("history")
                .diagnostics()
                .undo_entries,
            history_before
        );
        assert_eq!(
            host.app_state().active_clipboard_kind(),
            Some(crate::app::AppClipboardKind::AnimationKeyframes)
        );
        let tree = WidgetTreeView::new(host.active_root_mut());
        let editor = tree
            .get(curve_id)
            .expect("locked curve")
            .as_any()
            .expect("type")
            .downcast_ref::<mondrian_ui_widgets::CurveEditor>()
            .expect("editor");
        assert!(editor.can_focus() && !editor.is_editable());
        assert_eq!(editor.selected_keyframe_ids().len(), 3);
        return;
    }
    if operation == RootCurveMenuOperation::CopyPaste {
        assert_eq!(keys.len(), 3);
        let source = original.find_clip(clip_id).expect("original Clip").intrinsic_parameter_bag();
        let source_keys = source
            .property(mondrian_timeline::clip::Transform2D::OPACITY_PATH)
            .expect("source")
            .channel(0)
            .expect("channel")
            .keyframes();
        for (pasted, source) in keys.iter().zip(source_keys) {
            assert_ne!(pasted.id, source.id);
            assert_eq!(pasted.time, source.time);
            assert_eq!(pasted.value, source.value);
            assert_eq!(pasted.interp_in, source.interp_in);
            assert_eq!(pasted.interp_out, source.interp_out);
            assert_eq!(pasted.temporal_flags, source.temporal_flags);
        }
    } else {
        assert!(bag
            .property(mondrian_timeline::clip::Transform2D::OPACITY_PATH)
            .expect("opacity")
            .channels()
            .iter()
            .all(|channel| channel.keyframes().is_empty()));
    }
    assert_eq!(
        host.app_state().active_clipboard_kind(),
        Some(crate::app::AppClipboardKind::AnimationKeyframes)
    );
    assert_eq!(host.app_state().project_author_generation(), generation + 1);
    pending.push(Action::Undo);
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert!(host
        .app_state()
        .active_sequence()
        .expect("one Undo")
        .author_state_eq_ignoring_revision(&original));
}

#[test]
fn focused_curve_paste_refresh_selects_new_group_and_preserves_keyboard_owner() {
    use mondrian_core::automation::{Keyframe, PropertyMutation};
    use mondrian_core::{PropertyHost, TimeScale};
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    use mondrian_ui_core::types::KeyCode;
    use mondrian_ui_events::EventRouter;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 1600.0);
    let mut state = workspace_app_state_with_timed_solid();
    let sequence = state.active_sequence_mut_uncommitted().expect("fixture");
    let track_id = sequence.video_tracks[0].id;
    let clip = &mut sequence.video_tracks[0].clips[0];
    let clip_id = clip.id;
    let duration = clip.duration;
    for (time, value) in [
        (TimelineTime::ZERO, 0.25),
        (
            duration.checked_scale(TimeScale::new(1, 2).expect("half")).expect("middle"),
            0.5,
        ),
        (duration, 0.75),
    ] {
        clip.apply_property_mutation(PropertyMutation::SetKeyframe {
            path: mondrian_timeline::clip::Transform2D::OPACITY_PATH.into(),
            keyframe: Keyframe::linear(time, mondrian_core::PropertyValue::Float(value)),
        })
        .expect("seed key");
    }
    state.selection.selected_clips =
        vec![crate::app::SelectedClipRef { track_id, clip_id, is_video_track: true }];
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        temp_preferences_path("focused-paste-selection"),
    );
    TreeWalker::layout(host.active_root_mut(), bounds);
    let curve_id = panel_curve_with_point_count(host.active_root(), PanelKind::Inspector, false, 3)
        .expect("opacity curve");
    let point = {
        let tree = WidgetTreeView::new(host.active_root_mut());
        let editor = tree
            .get(curve_id)
            .expect("curve")
            .as_any()
            .expect("downcast")
            .downcast_ref::<mondrian_ui_widgets::CurveEditor>()
            .expect("editor");
        editor.point_position(editor.points()[1])
    };
    let pending = PendingUiActions::default();
    let dispatch = |action| pending.push(action);
    let mut router = EventRouter::new(host.active_root().id());
    for event in [
        UiEvent::MouseDown {
            position: point,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::MouseUp {
            position: point,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::KeyDown { key: KeyCode::A, modifiers: Modifiers::ctrl() },
        UiEvent::KeyDown { key: KeyCode::C, modifiers: Modifiers::ctrl() },
        UiEvent::KeyDown { key: KeyCode::V, modifiers: Modifiers::ctrl() },
    ] {
        router.route(
            event,
            &mut WidgetTreeView::new(host.active_root_mut()),
            &dispatch,
        );
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    }
    let selected = host
        .app_state()
        .selected_animation_keyframes_for_clip(clip_id)
        .into_iter()
        .map(|selection| selection.keyframe_id)
        .collect::<Vec<_>>();
    assert_eq!(
        selected.len(),
        3,
        "Paste publishes the complete fresh group"
    );
    let refreshed_id =
        panel_curve_with_point_count(host.active_root(), PanelKind::Inspector, false, 3)
            .expect("refreshed curve");
    {
        let tree = WidgetTreeView::new(host.active_root_mut());
        let editor = tree
            .get(refreshed_id)
            .expect("curve")
            .as_any()
            .expect("downcast")
            .downcast_ref::<mondrian_ui_widgets::CurveEditor>()
            .expect("editor");
        let mut actual = editor.selected_keyframe_ids();
        actual.sort();
        let mut expected = selected.clone();
        expected.sort();
        assert_eq!(
            actual, expected,
            "root rebuild must select the newly pasted keys"
        );
    }
    assert_eq!(router.focused(), Some(refreshed_id));
    let before = host.app_state().active_sequence().expect("pasted").clone();
    router.route(
        UiEvent::KeyDown { key: KeyCode::Up, modifiers: Modifiers::none() },
        &mut WidgetTreeView::new(host.active_root_mut()),
        &dispatch,
    );
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    let after = host.app_state().active_sequence().expect("edited").clone();
    assert_eq!(
        host.app_state().selected_animation_keyframes_for_clip(clip_id).len(),
        3,
        "batch value edit must retain complete App selection after commit"
    );
    let before_bag = before.find_clip(clip_id).expect("pasted clip").intrinsic_parameter_bag();
    let after_bag = after.find_clip(clip_id).expect("edited clip").intrinsic_parameter_bag();
    let before_curve = before_bag
        .property(mondrian_timeline::clip::Transform2D::OPACITY_PATH)
        .expect("pasted keys");
    let after_curve = after_bag
        .property(mondrian_timeline::clip::Transform2D::OPACITY_PATH)
        .expect("edited keys");
    for id in selected {
        assert_ne!(
            before_curve.keyframe_by_id(id).expect("before key").value,
            after_curve.keyframe_by_id(id).expect("after key").value,
            "keyboard value movement edits every newly pasted key"
        );
    }
    assert!(
        !after.author_state_eq_ignoring_revision(&before),
        "keyboard edit reaches pasted group"
    );
    assert!(host.app_state.borrow_mut().undo_timeline().expect("Undo keyboard"));
    assert!(host
        .app_state()
        .active_sequence()
        .expect("undone")
        .author_state_eq_ignoring_revision(&before));
    assert!(host.app_state.borrow_mut().redo_timeline().expect("Redo keyboard"));
    assert!(host
        .app_state()
        .active_sequence()
        .expect("redone")
        .author_state_eq_ignoring_revision(&after));
    for action in [Action::Undo, Action::Undo] {
        pending.push(action);
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    }
    assert_eq!(
        host.app_state().selected_animation_keyframes_for_clip(clip_id).len(),
        3,
        "App retains explicit owner selection while its keys are absent"
    );
    pending.push(Action::Redo);
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert!(host
        .app_state()
        .active_sequence()
        .expect("Paste Redo")
        .author_state_eq_ignoring_revision(&before));
    let redone_id =
        panel_curve_with_point_count(host.active_root(), PanelKind::Inspector, false, 3)
            .expect("redone curve");
    let tree = WidgetTreeView::new(host.active_root_mut());
    let editor = tree
        .get(redone_id)
        .expect("curve")
        .as_any()
        .expect("downcast")
        .downcast_ref::<mondrian_ui_widgets::CurveEditor>()
        .expect("editor");
    assert_eq!(
        editor.selected_keyframe_ids().len(),
        3,
        "Paste Redo must reproject the restored complete group"
    );
    assert_eq!(router.focused(), Some(redone_id));
}

#[test]
fn inspector_curve_release_refresh_preserves_selection_and_keyboard_editing() {
    curve_release_refresh_keyboard_matrix(false);
}

#[test]
fn transfer_curve_release_refresh_preserves_selection_and_keyboard_editing() {
    curve_release_refresh_keyboard_matrix(true);
}

fn curve_release_refresh_keyboard_matrix(shape: bool) {
    use crate::app::product_action::{ClipCurveEditPayload, ClipEditNumericCurvePayload};
    use crate::app::ui_actions::clip_edit_numeric_curve_action;
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    use mondrian_ui_events::EventRouter;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 1600.0);
    let mut state = workspace_app_state_with_timed_solid();
    let sequence = state.active_sequence().expect("sequence");
    let track_id = sequence.video_tracks[0].id;
    let clip_id = sequence.video_tracks[0].clips[0].id;
    let parameter = sequence.video_tracks[0].clips[0]
        .intrinsic_parameter_bag()
        .address_for_path(mondrian_timeline::clip::Transform2D::OPACITY_PATH)
        .expect("opacity address");
    state.selection.selected_clips =
        vec![crate::app::SelectedClipRef { track_id, clip_id, is_video_track: true }];
    if shape {
        let mut effect =
            mondrian_effects::instantiate_effect_node(mondrian_effects::EffectType::Curves)
                .expect("Curves");
        effect
            .properties
            .set_static_value(
                &mondrian_effects::EffectType::Curves.property_path("master"),
                mondrian_core::PropertyValue::Curve(
                    mondrian_core::NormalizedCurve::new(vec![
                        mondrian_core::NormalizedCurvePoint::new(0.0, 0.0),
                        mondrian_core::NormalizedCurvePoint::new(0.5, 0.5),
                        mondrian_core::NormalizedCurvePoint::new(1.0, 1.0),
                    ])
                    .expect("transfer curve"),
                ),
            )
            .expect("seed transfer curve");
        state
            .active_sequence_mut_uncommitted()
            .expect("fixture sequence")
            .find_clip_mut(clip_id)
            .expect("fixture clip")
            .add_effect_node(effect);
    }
    for ratio in [0.0, 0.5, 1.0].into_iter().filter(|_| !shape) {
        state
            .dispatch_action(clip_edit_numeric_curve_action(
                ClipEditNumericCurvePayload {
                    channel_index: 0,
                    clip_id,
                    parameter: parameter.clone(),
                    edit: ClipCurveEditPayload::Upsert {
                        keyframe_id: None,
                        point: crate::app::test_curve_authoring::curve_author_point(
                            &state, clip_id, &parameter, ratio, ratio,
                        ),
                    },
                },
            ))
            .expect("seed key");
    }
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        temp_preferences_path("curve-refresh-focus"),
    );
    TreeWalker::layout(host.active_root_mut(), bounds);
    let curve_id = panel_curve_with_point_count(host.active_root(), PanelKind::Inspector, false, 3)
        .expect("opacity curve");
    let point = {
        let tree = WidgetTreeView::new(host.active_root_mut());
        let curve = tree.get(curve_id).expect("curve");
        let editor = curve
            .as_any()
            .and_then(|any| any.downcast_ref::<mondrian_ui_widgets::CurveEditor>())
            .expect("actual curve geometry");
        let point = editor.point_position(editor.points()[1]);
        assert!(curve.hit_test(point), "the authored middle key is visible");
        point
    };
    let pending = PendingUiActions::default();
    let dispatch = |action| pending.push(action);
    let mut router = EventRouter::new(host.active_root().id());
    let original = host.app_state().active_sequence().expect("before pointer").clone();
    let moved = Point::new(point.x + 6.0, point.y - 6.0);
    for event in [
        UiEvent::MouseDown {
            position: point,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::MouseMove { position: moved, modifiers: Modifiers::none() },
        UiEvent::MouseUp {
            position: moved,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
    ] {
        router.route(
            event,
            &mut WidgetTreeView::new(host.active_root_mut()),
            &dispatch,
        );
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    }
    assert!(router.captured().is_none());
    let refreshed_id =
        panel_curve_with_point_count(host.active_root(), PanelKind::Inspector, false, 3)
            .expect("refreshed opacity curve");
    let tree = WidgetTreeView::new(host.active_root_mut());
    let curve = tree
        .get(refreshed_id)
        .expect("refreshed curve")
        .as_any()
        .expect("downcast")
        .downcast_ref::<mondrian_ui_widgets::CurveEditor>()
        .expect("curve editor");
    assert_eq!(
        curve.selected_index(),
        Some(1),
        "author refresh must retain the selected key"
    );
    let before = host.app_state().active_sequence().expect("before keyboard").clone();
    router.route(
        UiEvent::KeyDown {
            key: mondrian_ui_core::types::KeyCode::Up,
            modifiers: Modifiers::none(),
        },
        &mut WidgetTreeView::new(host.active_root_mut()),
        &dispatch,
    );
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert!(
        router.focused().is_some_and(|id| id == refreshed_id),
        "keyboard focus must follow the same curve owner"
    );
    assert!(
        !host
            .app_state()
            .active_sequence()
            .expect("after keyboard")
            .author_state_eq_ignoring_revision(&before),
        "keyboard edit must reach the selected canonical key after refresh"
    );
    let accepted = host.app_state().active_sequence().expect("accepted keyboard").clone();
    assert!(host.app_state.borrow_mut().undo_timeline().expect("Undo keyboard"));
    assert!(host
        .app_state()
        .active_sequence()
        .expect("keyboard Undo")
        .author_state_eq_ignoring_revision(&before));
    assert!(host.app_state.borrow_mut().undo_timeline().expect("Undo pointer"));
    assert!(host
        .app_state()
        .active_sequence()
        .expect("pointer Undo")
        .author_state_eq_ignoring_revision(&original));
    assert!(host.app_state.borrow_mut().redo_timeline().expect("Redo pointer"));
    assert!(host.app_state.borrow_mut().redo_timeline().expect("Redo keyboard"));
    assert!(host
        .app_state()
        .active_sequence()
        .expect("restored accepted")
        .author_state_eq_ignoring_revision(&accepted));

    // A fresh author session may contain exactly the same persistent entity IDs.
    let mut reopened = AppState::new();
    reopened.test_set_sequence(Some(accepted.clone()));
    reopened.test_set_project_path(PathBuf::from("E:/projects/edit.mdp"));
    reopened.selection.selected_clips =
        vec![crate::app::SelectedClipRef { track_id, clip_id, is_video_track: true }];
    assert_ne!(
        reopened.authoring_session_id(),
        host.app_state().authoring_session_id()
    );
    host.app_state.replace(reopened);
    host.mark_dirty();
    host.refresh_if_dirty(bounds);
    let reopened_id =
        panel_curve_with_point_count(host.active_root(), PanelKind::Inspector, false, 3)
            .expect("reopened curve");
    assert_ne!(
        reopened_id, refreshed_id,
        "new author sessions must retire old focus identity"
    );
    router.route(
        UiEvent::KeyDown {
            key: mondrian_ui_core::types::KeyCode::Up,
            modifiers: Modifiers::none(),
        },
        &mut WidgetTreeView::new(host.active_root_mut()),
        &dispatch,
    );
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert!(
        host.app_state()
            .active_sequence()
            .expect("fresh session")
            .author_state_eq_ignoring_revision(&accepted),
        "stale keyboard focus must not write into the reopened author session"
    );
}

fn inspector_curve_capture_owner_matrix(structured: bool, boundaries: std::ops::Range<usize>) {
    use crate::app::product_action::{ClipCurveEditPayload, ClipEditNumericCurvePayload};
    use crate::app::ui_actions::{
        clip_edit_numeric_curve_action, track_set_author_control_action, TrackAuthorControl,
        TrackSetAuthorControlPayload,
    };
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    use mondrian_ui_events::EventRouter;
    for invalidation in boundaries {
        let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
        let bounds = Rect::new(0.0, 0.0, 1280.0, 1600.0);
        let mut state = workspace_app_state_with_timed_solid();
        let sequence = state.active_sequence().expect("Sequence");
        let track_id = sequence.video_tracks[0].id;
        let clip = &sequence.video_tracks[0].clips[0];
        let clip_id = clip.id;
        let parameter = clip
            .intrinsic_parameter_bag()
            .address_for_path(mondrian_timeline::clip::Transform2D::OPACITY_PATH)
            .expect("opacity");
        state.selection.selected_clips =
            vec![crate::app::SelectedClipRef { track_id, clip_id, is_video_track: true }];
        if structured {
            let mut effect =
                mondrian_effects::instantiate_effect_node(mondrian_effects::EffectType::Curves)
                    .expect("built-in structured curves");
            effect
                .properties
                .set_static_value(
                    &mondrian_effects::EffectType::Curves.property_path("master"),
                    mondrian_core::PropertyValue::Curve(
                        mondrian_core::NormalizedCurve::new(vec![
                            mondrian_core::NormalizedCurvePoint::new(0.0, 0.0),
                            mondrian_core::NormalizedCurvePoint::new(0.5, 0.5),
                            mondrian_core::NormalizedCurvePoint::new(1.0, 1.0),
                        ])
                        .expect("three-point transfer curve"),
                    ),
                )
                .expect("fixture transfer curve");
            let mut sequence = state.active_sequence().expect("fixture Sequence").clone();
            sequence.find_clip_mut(clip_id).expect("fixture Clip").add_effect_node(effect);
            state.test_set_sequence(Some(sequence));
            state
                .dispatch_action(clip_edit_numeric_curve_action(
                    ClipEditNumericCurvePayload {
                        channel_index: 0,
                        clip_id,
                        parameter: parameter.clone(),
                        edit: ClipCurveEditPayload::Upsert {
                            keyframe_id: None,
                            point: crate::app::test_curve_authoring::curve_author_point(
                                &state, clip_id, &parameter, 0.25, 0.8,
                            ),
                        },
                    },
                ))
                .expect("fixture original Redo branch");
            assert!(state.undo_timeline().expect("retain original Redo"));
        } else {
            for ratio in [0.0, 0.5, 1.0] {
                state
                    .dispatch_action(clip_edit_numeric_curve_action(
                        ClipEditNumericCurvePayload {
                            channel_index: 0,
                            clip_id,
                            parameter: parameter.clone(),
                            edit: ClipCurveEditPayload::Upsert {
                                keyframe_id: None,
                                point: crate::app::test_curve_authoring::curve_author_point(
                                    &state, clip_id, &parameter, ratio, ratio,
                                ),
                            },
                        },
                    ))
                    .expect("fixture key");
            }
            if invalidation == 7 {
                use mondrian_core::automation::{
                    ExactBezierHandle, KeyframeInterpolation, PropertyMutation,
                };
                let clip =
                    state.active_sequence().expect("fixture").find_clip(clip_id).expect("Clip");
                let span = clip
                    .clip_time_out()
                    .expect("end")
                    .checked_sub(clip.clip_time_in)
                    .expect("span");
                let time = clip
                    .clip_time_in
                    .checked_add(
                        span.checked_scale(mondrian_core::TimeScale::new(1, 2).expect("half"))
                            .expect("half span"),
                    )
                    .expect("middle");
                let offset = span
                    .checked_scale(
                        mondrian_core::TimeScale::new(49, 100).expect("near segment extent"),
                    )
                    .expect("world handle");
                state
                    .mutate_clip_property(
                        crate::app::SelectedClipRef { track_id, clip_id, is_video_track: true },
                        PropertyMutation::UpdateChannelKeyframeHandles {
                            path: mondrian_timeline::clip::Transform2D::OPACITY_PATH.to_owned(),
                            time,
                            channel_index: 0,
                            interp_in: KeyframeInterpolation::Bezier(ExactBezierHandle {
                                time_offset: offset
                                    .checked_scale(mondrian_core::TimeScale::NEGATIVE_ONE)
                                    .expect("incoming"),
                                value_offset: -0.2,
                            }),
                            interp_out: KeyframeInterpolation::Bezier(ExactBezierHandle {
                                time_offset: offset,
                                value_offset: 0.2,
                            }),
                        },
                        "world control fixture",
                    )
                    .expect("legal near-span manual controls");
            }
        }
        let mut host = AppUiHost::new_with_preferences_path(
            state,
            AppUiPreferences::default(),
            temp_preferences_path("curve-owner"),
        );
        TreeWalker::layout(host.active_root_mut(), bounds);
        let curve_id =
            panel_curve_with_point_count(host.active_root(), PanelKind::Inspector, false, 3)
                .expect("numeric curve");
        let point = {
            let tree = WidgetTreeView::new(host.active_root_mut());
            let curve = tree.get(curve_id).expect("curve");
            let editor = curve
                .as_any()
                .and_then(|any| any.downcast_ref::<mondrian_ui_widgets::CurveEditor>())
                .expect("actual curve geometry");
            let point = editor.point_position(editor.points()[1]);
            assert!(curve.hit_test(point), "the authored middle key is visible");
            point
        };
        let pending = PendingUiActions::default();
        let dispatch = |action| pending.push(action);
        let mut router = EventRouter::new(host.active_root().id());
        let original = host.app_state().active_sequence().expect("origin").clone();
        let original_history = host.app_state().authoring_history().expect("history").diagnostics();
        if structured {
            assert_eq!(
                original_history.redo_entries, 1,
                "fixture must retain an original Redo branch"
            );
        }
        if invalidation == 6 {
            pending.push(Action::DeselectAll);
        }
        for event in [
            UiEvent::MouseDown {
                position: point,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            UiEvent::MouseMove {
                position: Point::new(point.x + 6.0, point.y - 6.0),
                modifiers: Modifiers::none(),
            },
            UiEvent::MouseMove {
                position: Point::new(point.x + 12.0, point.y - 12.0),
                modifiers: Modifiers::none(),
            },
        ] {
            router.route(
                event,
                &mut WidgetTreeView::new(host.active_root_mut()),
                &dispatch,
            );
        }
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        if invalidation == 6 {
            assert!(WidgetTreeView::new(host.active_root_mut()).get(curve_id).is_none(), "rejected Begin must discard captured stale input even without author generation changes");
            router.route(
                UiEvent::MouseUp {
                    position: point,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                &mut WidgetTreeView::new(host.active_root_mut()),
                &dispatch,
            );
            host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
            assert!(router.captured().is_none());
            assert!(host
                .app_state()
                .active_sequence()
                .expect("late")
                .author_state_eq_ignoring_revision(&original));
            assert_eq!(
                host.app_state().authoring_history().expect("history").diagnostics(),
                original_history
            );
            continue;
        }
        assert_eq!(router.captured(), Some(curve_id));
        assert!(
            !host
                .app_state()
                .active_sequence()
                .expect("pending")
                .author_state_eq_ignoring_revision(&original),
            "numeric and transfer curves update author output during capture"
        );
        assert!(
            host.app_state().parameter_gesture_is_current(),
            "captured curve must hold an authoritative owner lease"
        );
        assert!(
            WidgetTreeView::new(host.active_root_mut()).get(curve_id).is_some(),
            "valid captured curve survives refresh"
        );
        if invalidation == 7 {
            router.route(
                UiEvent::MouseMove { position: point, modifiers: Modifiers::none() },
                &mut WidgetTreeView::new(host.active_root_mut()),
                &dispatch,
            );
            host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
            assert!(host
                .app_state()
                .active_sequence()
                .expect("returned to grab point")
                .author_state_eq_ignoring_revision(&original));
            assert!(host.app_state().parameter_gesture_is_current());
        }
        if invalidation >= 3 {
            let terminal = match invalidation {
                4 => UiEvent::KeyDown {
                    key: mondrian_ui_core::types::KeyCode::Escape,
                    modifiers: Modifiers::none(),
                },
                5 => UiEvent::FocusLost,
                _ => UiEvent::MouseUp {
                    position: point,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
            };
            router.route(
                terminal,
                &mut WidgetTreeView::new(host.active_root_mut()),
                &dispatch,
            );
            host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
            assert!(router.captured().is_none());
            assert!(host.app_state().active_parameter_gesture.is_none());
            let accepted = host.app_state().active_sequence().expect("result").clone();
            let history = host.app_state().authoring_history().expect("history").diagnostics();
            if matches!(invalidation, 4 | 7) {
                assert!(accepted.author_state_eq_ignoring_revision(&original));
                assert_eq!(history, original_history);
            } else {
                assert!(!accepted.author_state_eq_ignoring_revision(&original));
                assert_eq!(history.undo_entries, original_history.undo_entries + 1);
                assert!(host.app_state.borrow_mut().undo_timeline().expect("Undo accepted curve"));
                assert!(host
                    .app_state()
                    .active_sequence()
                    .expect("Undo")
                    .author_state_eq_ignoring_revision(&original));
                assert!(host.app_state.borrow_mut().redo_timeline().expect("Redo accepted curve"));
                assert!(host
                    .app_state()
                    .active_sequence()
                    .expect("Redo")
                    .author_state_eq_ignoring_revision(&accepted));
            }
            continue;
        }
        pending.push(match invalidation {
            0 => Action::DeselectAll,
            1 => track_set_author_control_action(TrackSetAuthorControlPayload {
                track_id,
                control: TrackAuthorControl::Lock,
                enabled: true,
            }),
            _ => clip_edit_numeric_curve_action(ClipEditNumericCurvePayload {
                channel_index: 0,
                clip_id,
                parameter: parameter.clone(),
                edit: ClipCurveEditPayload::Upsert {
                    keyframe_id: None,
                    point: crate::app::test_curve_authoring::curve_author_point(
                        &host.app_state(),
                        clip_id,
                        &parameter,
                        0.25,
                        0.8,
                    ),
                },
            }),
        });
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        let after = host.app_state().active_sequence().expect("intervening").clone();
        let history = host.app_state().authoring_history().expect("history").diagnostics();
        {
            let tree = WidgetTreeView::new(host.active_root_mut());
            if invalidation == 0 {
                assert!(
                    tree.get(curve_id).is_none(),
                    "different inspection owner cannot retain focus"
                );
            } else {
                let editor = tree
                    .get(curve_id)
                    .expect("same inspection owner")
                    .as_any()
                    .expect("type")
                    .downcast_ref::<mondrian_ui_widgets::CurveEditor>()
                    .expect("curve");
                assert!(
                    !editor.has_active_pointer_interaction(),
                    "invalid author lease must discard the draft before transient deferral"
                );
                assert_eq!(router.focused(), Some(curve_id));
                if invalidation == 1 {
                    assert!(editor.can_focus() && !editor.is_editable());
                }
            }
        }
        for event in [
            UiEvent::MouseMove {
                position: Point::new(point.x + 22.0, point.y - 22.0),
                modifiers: Modifiers::none(),
            },
            UiEvent::MouseUp {
                position: point,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            UiEvent::FocusLost,
        ] {
            router.route(
                event,
                &mut WidgetTreeView::new(host.active_root_mut()),
                &dispatch,
            );
        }
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        assert!(host
            .app_state()
            .active_sequence()
            .expect("late")
            .author_state_eq_ignoring_revision(&after));
        assert_eq!(
            host.app_state().authoring_history().expect("history").diagnostics(),
            history
        );
        assert!(router.captured().is_none());
    }
}

// Select the actual stable opacity owner rather than whichever Slider happens
// to appear first in the current Inspector composition. The drag hit region is
// the same shared NumberInput affix contract used to route physical input.
fn inspector_opacity_drag(widget: &dyn Widget) -> Option<(mondrian_ui_core::WidgetId, Point)> {
    use mondrian_ui_widgets::NumberInput;
    if let Some(input) = widget.as_any().and_then(|any| any.downcast_ref::<NumberInput<f64>>())
        && input.control_inspection_key().is_some_and(|key| {
            key.starts_with("inspector.layer.")
                && key.ends_with(".mondrian.transform.opacity.value")
        })
        && let Some(bounds) = input.accessibility_bounds()
    {
        let y = bounds.center().y;
        let point = (0..bounds.width.ceil() as u32)
            .map(|offset| Point::new(bounds.x + offset as f32 + 0.5, y))
            .find(|point| input.drag_handle_contains(*point))?;
        return Some((input.id(), point));
    }
    (0..widget.child_count()).find_map(|index| inspector_opacity_drag(widget.child(index)?))
}

#[test]
fn inspector_number_drag_capture_survives_author_refresh_until_release() {
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    use mondrian_ui_events::EventRouter;

    for lose_focus in [false, true] {
        let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
        let bounds = Rect::new(0.0, 0.0, 1280.0, 720.0);
        let mut state = workspace_app_state_with_timed_solid();
        let sequence = state.active_sequence().expect("Sequence");
        let track = &sequence.video_tracks[0];
        state.selection.selected_clips = vec![crate::app::SelectedClipRef {
            track_id: track.id,
            is_video_track: true,
            clip_id: track.clips[0].id,
        }];
        let mut host = AppUiHost::new_with_preferences_path(
            state,
            AppUiPreferences::default(),
            temp_preferences_path("slider-refresh"),
        );
        TreeWalker::layout(host.active_root_mut(), bounds);
        let (input_id, point) =
            inspector_opacity_drag(host.active_root()).expect("visible opacity drag handle");
        let pending = PendingUiActions::default();
        let dispatch = |action| pending.push(action);
        let mut router = EventRouter::new(host.active_root().id());
        assert_eq!(
            router.route(
                UiEvent::MouseDown {
                    position: point,
                    button: MouseButton::Left,
                    modifiers: Modifiers::default()
                },
                &mut WidgetTreeView::new(host.active_root_mut()),
                &dispatch,
            ),
            EventResult::Handled
        );
        assert_eq!(router.captured(), Some(input_id));
        let before = host.app_state().active_sequence().expect("Sequence").clone();
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        assert!(host.app_state().parameter_gesture_is_current());
        assert!(host
            .app_state()
            .active_sequence()
            .unwrap()
            .author_state_eq_ignoring_revision(&before));
        router.route(
            UiEvent::MouseMove {
                position: Point::new(point.x - 1000.0, point.y),
                modifiers: Modifiers::default(),
            },
            &mut WidgetTreeView::new(host.active_root_mut()),
            &dispatch,
        );
        host.window_preview_state.replace(ViewerPreviewState::Loading);
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        assert!(
            matches!(
                &*host.window_preview_state.borrow(),
                ViewerPreviewState::Transparent
            ),
            "deferred panel rebuild must still evaluate the current Viewer output"
        );
        assert_ne!(
            host.app_state().active_sequence().expect("Sequence"),
            &before,
            "real author edit"
        );
        assert!(
            WidgetTreeView::new(host.active_root_mut()).get(input_id).is_some(),
            "author refresh must retain the captured Inspector control"
        );
        let before_move = host.app_state().active_sequence().expect("Sequence").clone();
        assert_eq!(
            router.route(
                UiEvent::MouseMove {
                    position: Point::new(point.x - 24.0, point.y),
                    modifiers: Modifiers::default()
                },
                &mut WidgetTreeView::new(host.active_root_mut()),
                &dispatch,
            ),
            EventResult::Handled
        );
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        assert_ne!(
            host.app_state().active_sequence().expect("Sequence"),
            &before_move,
            "continued live author edit"
        );
        assert_eq!(router.captured(), Some(input_id));
        router.route(
            if lose_focus {
                UiEvent::FocusLost
            } else {
                UiEvent::MouseUp {
                    position: Point::new(point.x - 24.0, point.y),
                    button: MouseButton::Left,
                    modifiers: Modifiers::default(),
                }
            },
            &mut WidgetTreeView::new(host.active_root_mut()),
            &dispatch,
        );
        assert_eq!(router.captured(), None);
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        assert!(
            WidgetTreeView::new(host.active_root_mut())
                .get(input_id)
                .is_none_or(|field| !field.has_active_pointer_interaction())
                && !host.app_state().parameter_gesture_is_current(),
            "deferred models must settle after release"
        );
        let completed_drag = host.app_state().active_sequence().expect("drag").clone();
        assert!(host.app_state.borrow_mut().undo_timeline().expect("undo numeric gesture"));
        assert!(
            host.app_state()
                .active_sequence()
                .expect("Sequence")
                .author_state_eq_ignoring_revision(&before),
            "one Undo must restore the complete drag, including all captured value edits"
        );
        assert!(host.app_state.borrow_mut().redo_timeline().expect("redo numeric gesture"));
        assert!(host
            .app_state()
            .active_sequence()
            .expect("redone")
            .author_state_eq_ignoring_revision(&completed_drag));
    }
}

#[test]
fn inspector_number_drag_escape_restores_author_history_and_original_redo_through_real_router() {
    use mondrian_ui_core::tree::WidgetTreeView;
    use mondrian_ui_events::EventRouter;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 720.0);
    let mut state = workspace_app_state_with_timed_solid();
    let clip_id = state.active_sequence().expect("Sequence").video_tracks[0].clips[0].id;
    state.select_clip_by_id(clip_id).expect("select");
    let original = state.active_sequence().expect("origin").clone();
    state
        .authoring
        .as_mut()
        .expect("Session")
        .edit_sequence(original.id, "original branch", |sequence| {
            sequence.name = "original branch".into();
            Ok(())
        })
        .expect("fixture branch");
    assert!(state.undo_timeline().expect("original Undo"));
    let before = state.authoring_history().expect("history").diagnostics();
    assert!(before.redo_entries > 0);
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        temp_preferences_path("slider-escape"),
    );
    TreeWalker::layout(host.active_root_mut(), bounds);
    let (input_id, point) =
        inspector_opacity_drag(host.active_root()).expect("visible opacity drag handle");
    let pending = PendingUiActions::default();
    let dispatch = |action| pending.push(action);
    let mut router = EventRouter::new(host.active_root().id());
    for event in [
        UiEvent::MouseDown {
            position: point,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::MouseMove {
            position: Point::new(point.x - 24.0, point.y),
            modifiers: Modifiers::none(),
        },
    ] {
        assert_eq!(
            router.route(
                event,
                &mut WidgetTreeView::new(host.active_root_mut()),
                &dispatch
            ),
            EventResult::Handled
        );
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    }
    assert_eq!(router.captured(), Some(input_id));
    assert_eq!(router.focused(), Some(input_id));
    assert!(!host
        .app_state()
        .active_sequence()
        .expect("live")
        .author_state_eq_ignoring_revision(&original));
    assert!(host.app_state().parameter_gesture_is_current());
    assert_eq!(
        router.route(
            UiEvent::KeyDown {
                key: mondrian_ui_core::types::KeyCode::Escape,
                modifiers: Modifiers::none()
            },
            &mut WidgetTreeView::new(host.active_root_mut()),
            &dispatch
        ),
        EventResult::Handled
    );
    assert_eq!(router.captured(), None);
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert!(host.app_state().active_parameter_gesture.is_none());
    assert!(host
        .app_state()
        .active_sequence()
        .expect("restored")
        .author_state_eq_ignoring_revision(&original));
    assert_eq!(
        host.app_state().authoring_history().expect("history").diagnostics(),
        before
    );
    for event in [
        UiEvent::MouseMove { position: point, modifiers: Modifiers::none() },
        UiEvent::MouseUp {
            position: point,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::FocusLost,
    ] {
        router.route(
            event,
            &mut WidgetTreeView::new(host.active_root_mut()),
            &dispatch,
        );
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    }
    assert!(host
        .app_state()
        .active_sequence()
        .expect("no late write")
        .author_state_eq_ignoring_revision(&original));
    assert_eq!(
        host.app_state().authoring_history().expect("history").diagnostics(),
        before
    );
    pending.push(Action::Redo);
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert_eq!(
        host.app_state().active_sequence().expect("original Redo").name,
        "original branch"
    );
}

#[test]
fn undo_during_a_net_zero_number_drag_restores_previous_command_and_retires_capture() {
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    use mondrian_ui_events::EventRouter;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 720.0);
    let mut state = workspace_app_state_with_timed_solid();
    let clip_id = state.active_sequence().expect("Sequence").video_tracks[0].clips[0].id;
    state.select_clip_by_id(clip_id).expect("select");
    let original = state.active_sequence().expect("original").clone();
    state
        .authoring
        .as_mut()
        .expect("Session")
        .edit_sequence(original.id, "baseline", |sequence| {
            sequence.name = "baseline".into();
            Ok(())
        })
        .expect("fixture baseline author command");
    let baseline = state.active_sequence().expect("baseline").clone();
    let history_at_baseline = state.authoring_history().expect("history").diagnostics();
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        temp_preferences_path("net-zero-slider-undo"),
    );
    TreeWalker::layout(host.active_root_mut(), bounds);
    let (input_id, point) =
        inspector_opacity_drag(host.active_root()).expect("visible opacity drag handle");
    let pending = PendingUiActions::default();
    let dispatch = |action| pending.push(action);
    let mut router = EventRouter::new(host.active_root().id());
    router.route(
        UiEvent::MouseDown {
            position: point,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        &mut WidgetTreeView::new(host.active_root_mut()),
        &dispatch,
    );
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    router.route(
        UiEvent::MouseMove {
            position: Point::new(point.x - 24.0, point.y),
            modifiers: Modifiers::none(),
        },
        &mut WidgetTreeView::new(host.active_root_mut()),
        &dispatch,
    );
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert!(!host
        .app_state()
        .active_sequence()
        .expect("changed")
        .author_state_eq_ignoring_revision(&baseline));
    router.route(
        UiEvent::MouseMove { position: point, modifiers: Modifiers::none() },
        &mut WidgetTreeView::new(host.active_root_mut()),
        &dispatch,
    );
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert!(host
        .app_state()
        .active_sequence()
        .expect("net zero")
        .author_state_eq_ignoring_revision(&baseline));
    assert_eq!(router.captured(), Some(input_id));
    assert!(host.app_state().parameter_gesture_is_current());
    assert_eq!(
        host.app_state().authoring_history().expect("history").undo_description(),
        Some("baseline")
    );
    pending.push(Action::Undo);
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert!(host
        .app_state()
        .active_sequence()
        .expect("Undo baseline")
        .author_state_eq_ignoring_revision(&original));
    assert!(host.app_state().active_parameter_gesture.is_none());
    assert!(WidgetTreeView::new(host.active_root_mut()).get(input_id).is_none());
    for event in [
        UiEvent::MouseMove { position: point, modifiers: Modifiers::none() },
        UiEvent::MouseUp {
            position: point,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
    ] {
        router.route(
            event,
            &mut WidgetTreeView::new(host.active_root_mut()),
            &dispatch,
        );
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    }
    assert_eq!(router.captured(), None);
    assert!(host
        .app_state()
        .active_sequence()
        .expect("no stale update")
        .author_state_eq_ignoring_revision(&original));
    pending.push(Action::Redo);
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert!(host
        .app_state()
        .active_sequence()
        .expect("Redo baseline")
        .author_state_eq_ignoring_revision(&baseline));
    let diagnostics = host.app_state().authoring_history().expect("history").diagnostics();
    assert_eq!(
        diagnostics, history_at_baseline,
        "net-zero drag and Undo/Redo leave no extra entry, charge or discard"
    );
}

#[test]
fn invalid_parameter_gesture_discards_captured_number_drag_and_refuses_late_writes() {
    use crate::app::ui_actions::{
        track_set_author_control_action, TrackAuthorControl, TrackSetAuthorControlPayload,
    };
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    use mondrian_ui_events::EventRouter;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 720.0);
    for change in 0..4 {
        let lock = change == 1;
        let mut state = workspace_app_state_with_timed_solid();
        let clip_id = state.active_sequence().expect("Sequence").video_tracks[0].clips[0].id;
        let track_id = state.active_sequence().expect("Sequence").video_tracks[0].id;
        state.select_clip_by_id(clip_id).expect("select");
        let original = state.active_sequence().expect("original").clone();
        let mut host = AppUiHost::new_with_preferences_path(
            state,
            AppUiPreferences::default(),
            temp_preferences_path("stale-parameter-gesture"),
        );
        TreeWalker::layout(host.active_root_mut(), bounds);
        let (input_id, point) =
            inspector_opacity_drag(host.active_root()).expect("visible opacity drag handle");
        let pending = PendingUiActions::default();
        let dispatch = |action| pending.push(action);
        let mut router = EventRouter::new(host.active_root().id());
        for event in [
            UiEvent::MouseDown {
                position: point,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            UiEvent::MouseMove {
                position: Point::new(point.x - 24.0, point.y),
                modifiers: Modifiers::none(),
            },
        ] {
            router.route(
                event,
                &mut WidgetTreeView::new(host.active_root_mut()),
                &dispatch,
            );
            host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        }
        assert_eq!(router.captured(), Some(input_id));
        assert!(host.app_state().parameter_gesture_is_current());
        pending.push(if lock {
            track_set_author_control_action(TrackSetAuthorControlPayload {
                track_id,
                control: TrackAuthorControl::Lock,
                enabled: true,
            })
        } else if change == 0 {
            Action::DeselectAll
        } else if change == 2 {
            crate::app::ui_actions::app_shell_preferences_locale_changed_action(
                crate::app_ui::localization::AppUiLocalePreference::EnUs,
            )
        } else {
            crate::app::ui_actions::assets_open_folder_action(
                crate::app::ui_actions::AssetsOpenFolderPayload { folder_id: None },
            )
        });
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        assert!(host.app_state().active_parameter_gesture.is_none());
        assert!(
            WidgetTreeView::new(host.active_root_mut()).get(input_id).is_none(),
            "invalid author owner must not preserve captured stale controls"
        );
        let after_invalidation =
            host.app_state().active_sequence().expect("after invalidation").clone();
        for event in [
            UiEvent::MouseMove {
                position: Point::new(point.x + 80.0, point.y),
                modifiers: Modifiers::none(),
            },
            UiEvent::MouseUp {
                position: point,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
        ] {
            router.route(
                event,
                &mut WidgetTreeView::new(host.active_root_mut()),
                &dispatch,
            );
            host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        }
        assert_eq!(router.captured(), None);
        assert_eq!(
            host.app_state().active_sequence().expect("no stale writes"),
            &after_invalidation
        );
        if lock {
            assert!(host.app_state.borrow_mut().undo_timeline().expect("Undo lock"));
        }
        assert!(host.app_state.borrow_mut().undo_timeline().expect("Undo whole drag"));
        assert!(host
            .app_state()
            .active_sequence()
            .expect("restored")
            .author_state_eq_ignoring_revision(&original));
    }
}

#[test]
fn root_menu_router_hover_switches_to_help_and_activates_only_about() {
    assert_root_menu_router_switch(RootMenuSwitch::Hover);
}

#[test]
fn root_menu_router_click_switches_to_help_and_activates_only_about() {
    assert_root_menu_router_switch(RootMenuSwitch::Click);
}

#[test]
fn root_menu_router_keyboard_wraps_to_help_and_activates_only_about() {
    assert_root_menu_router_switch(RootMenuSwitch::Keyboard);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RootMenuSwitch {
    Hover,
    Click,
    Keyboard,
}

fn assert_root_menu_router_switch(method: RootMenuSwitch) {
    let click = method == RootMenuSwitch::Click;
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    use mondrian_ui_core::types::KeyCode;
    use mondrian_ui_core::widget::AccessibilityRole;
    use mondrian_ui_events::EventRouter;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 720.0);
    let mut host = AppUiHost::new_with_preferences_path(
        workspace_app_state(),
        AppUiPreferences::default(),
        temp_preferences_path("root-menu-hover"),
    );
    TreeWalker::layout(host.active_root_mut(), bounds);
    fn named_menu(widget: &dyn Widget, names: [&str; 2]) -> Option<mondrian_ui_core::WidgetId> {
        if widget.accessibility().is_some_and(|node| {
            node.role == AccessibilityRole::Menu
                && node.name.as_deref().is_some_and(|name| names.contains(&name))
        }) {
            return Some(widget.id());
        }
        (0..widget.child_count())
            .find_map(|i| widget.child(i).and_then(|child| named_menu(child, names)))
    }
    let file_id = named_menu(host.active_root(), ["文件", "File"]).expect("File trigger");
    let help_id = named_menu(host.active_root(), ["帮助", "Help"]).expect("Help trigger");
    let menu_bounds = host.root().menu_bar_bounds_for_test();
    let trigger_point = |id, host: &mut AppUiHost| {
        let tree = WidgetTreeView::new(host.active_root_mut());
        let menu = tree.get(id).expect("menu");
        (menu_bounds.x.floor() as i32..(menu_bounds.x + menu_bounds.width).ceil() as i32)
            .map(|x| Point::new(x as f32 + 0.5, menu_bounds.center().y))
            .find(|point| menu.hit_test(*point))
            .expect("laid out trigger")
    };
    let file_point = trigger_point(file_id, &mut host);
    let help_point = trigger_point(help_id, &mut host);
    let mut router = EventRouter::new(host.active_root().id());
    let actions = std::cell::RefCell::new(Vec::new());
    let dispatch = |action| actions.borrow_mut().push(action);
    for event in [
        UiEvent::MouseDown {
            position: file_point,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::MouseUp {
            position: file_point,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
    ] {
        router.route(
            event,
            &mut WidgetTreeView::new(host.active_root_mut()),
            &dispatch,
        );
    }
    assert_eq!(router.captured(), Some(file_id));
    assert!(actions.borrow().is_empty());
    assert_eq!(
        router.route(
            if method == RootMenuSwitch::Keyboard {
                UiEvent::KeyDown { key: KeyCode::Left, modifiers: Modifiers::none() }
            } else if click {
                UiEvent::MouseDown {
                    position: help_point,
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                }
            } else {
                UiEvent::MouseMove { position: help_point, modifiers: Modifiers::none() }
            },
            &mut WidgetTreeView::new(host.active_root_mut()),
            &dispatch,
        ),
        EventResult::Handled
    );
    if click {
        router.route(
            UiEvent::MouseUp {
                position: help_point,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut WidgetTreeView::new(host.active_root_mut()),
            &dispatch,
        );
    }
    {
        let tree = WidgetTreeView::new(host.active_root_mut());
        let expanded = |id| {
            tree.get(id)
                .expect("menu")
                .accessibility()
                .expect("menu semantics")
                .state
                .expanded
        };
        assert_eq!(
            expanded(help_id),
            Some(true),
            "real routed hover must open Help"
        );
        assert_eq!(
            expanded(file_id),
            Some(false),
            "only the hovered menu may remain open"
        );
    }
    assert_eq!(router.captured(), Some(help_id));
    assert_eq!(router.focused(), Some(help_id));
    assert!(
        WidgetTreeView::new(host.active_root_mut())
            .get(help_id)
            .expect("menu")
            .accessibility()
            .expect("menu semantics")
            .state
            .focused
    );
    router.route(
        UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
        &mut WidgetTreeView::new(host.active_root_mut()),
        &dispatch,
    );
    assert_eq!(
        actions.borrow().as_slice(),
        &[crate::app::ui_actions::app_shell_about_action()]
    );
    assert_eq!(router.captured(), None);
}

#[test]
fn host_intrinsic_inspector_refresh_retains_fields_and_current_key_marker() {
    use mondrian_core::automation::{Keyframe, PropertyHost, PropertyMutation, PropertyValue};
    use mondrian_timeline::clip::Transform2D;
    use mondrian_ui_widgets::{IconButton, NumberInput};
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let temp = tempfile::tempdir().unwrap();
    let mut state = workspace_app_state();
    let sequence = state.active_sequence_mut_uncommitted().unwrap();
    let tb = sequence.time_base();
    let time = |frame| TimelineTime::from_frame_position(FramePosition::new(frame, tb)).unwrap();
    let mut clip = Clip::new_solid_color(AssetId::new(), Color::WHITE, time(0), time(20)).unwrap();
    let parameter = clip
        .intrinsic_parameter_bag()
        .address_for_path(Transform2D::POSITION_PATH)
        .unwrap();
    for (frame, value) in [(0, glam::Vec2::ZERO), (10, glam::Vec2::new(100.0, 50.0))] {
        clip.apply_property_mutation(PropertyMutation::SetKeyframe {
            path: Transform2D::POSITION_PATH.to_owned(),
            keyframe: Keyframe::linear(time(frame), PropertyValue::Vec2(value)),
        })
        .unwrap();
    }
    let clip_id = clip.id;
    sequence.video_tracks[0].add_clip(clip).unwrap();
    state.select_clip_by_id(clip_id).unwrap();
    state.seek(0).unwrap();
    let mut host = host_without_preview_workers(state, temp.path().join("preferences.json"));
    let bounds = Rect::new(0.0, 0.0, 1600.0, 900.0);
    TreeWalker::layout(host.active_root_mut(), bounds);
    let field_key = |part| {
        format!(
            "inspector.layer.{}.{}.{}.{}",
            clip_id, parameter.animation_track_id, parameter.parameter_id, part
        )
    };
    let x_key = field_key("X");
    let marker_key = field_key("key");
    fn numeric(root: &dyn Widget, key: &str) -> Option<(mondrian_ui_core::WidgetId, f32)> {
        if let Some(input) = root.as_any().and_then(|any| any.downcast_ref::<NumberInput<f32>>())
            && input.control_inspection_key() == Some(key)
        {
            return Some((input.id(), input.committed_value()));
        }
        (0..root.child_count()).find_map(|i| numeric(root.child(i)?, key))
    }
    fn marker(root: &dyn Widget, key: &str) -> Option<(mondrian_ui_core::WidgetId, String)> {
        if let Some(button) = root.as_any().and_then(|any| any.downcast_ref::<IconButton>())
            && button.control_inspection_key() == Some(key)
        {
            return Some((button.id(), button.accessibility()?.name?));
        }
        (0..root.child_count()).find_map(|i| marker(root.child(i)?, key))
    }
    let (input_id, value) = numeric(host.active_root(), &x_key).expect("position field");
    assert_eq!(value, 0.0);
    let (marker_id, initial) = marker(host.active_root(), &marker_key).expect("filled key marker");
    host.app_state.borrow_mut().seek(5).unwrap();
    host.refresh_preview_state_without_rebuild();
    assert_eq!(numeric(host.active_root(), &x_key), Some((input_id, 50.0)));
    let (same_marker, between) = marker(host.active_root(), &marker_key).unwrap();
    assert_eq!(same_marker, marker_id);
    assert_ne!(between, initial);
    host.app_state.borrow_mut().seek(10).unwrap();
    host.refresh_preview_state_without_rebuild();
    assert_eq!(numeric(host.active_root(), &x_key), Some((input_id, 100.0)));
    assert_eq!(
        marker(host.active_root(), &marker_key),
        Some((marker_id, initial))
    );
    let generation = host.app_state().project_author_generation();
    let pending = PendingUiActions::default();
    pending.push(crate::app::ui_actions::app_shell_inspector_scale_link_changed_action(false));
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert!(!host.preferences().inspector_scale_linked);
    assert!(
        !load_app_ui_preferences_from(&temp.path().join("preferences.json")).inspector_scale_linked
    );
    assert_eq!(host.app_state().project_author_generation(), generation);
}

#[test]
fn host_layer_curve_channel_selection_and_drag_preserve_group_identity() {
    use crate::app_ui::panels::LayerCurveChannel;
    use mondrian_core::automation::{Keyframe, PropertyHost, PropertyMutation, PropertyValue};
    use mondrian_timeline::clip::Transform2D;
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    use mondrian_ui_events::EventRouter;
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let temp = tempfile::tempdir().unwrap();
    let mut state = workspace_app_state();
    let sequence = state.active_sequence_mut_uncommitted().unwrap();
    let time_base = sequence.time_base();
    let time =
        |frame| TimelineTime::from_frame_position(FramePosition::new(frame, time_base)).unwrap();
    let mut clip = Clip::new_solid_color(AssetId::new(), Color::WHITE, time(0), time(20)).unwrap();
    let clip_id = clip.id;
    let mut middle = None;
    for (frame, value) in [
        (0, glam::Vec2::ZERO),
        (10, glam::Vec2::new(10.0, 50.0)),
        (20, glam::Vec2::new(20.0, 100.0)),
    ] {
        let key = Keyframe::linear(time(frame), PropertyValue::Vec2(value));
        if frame == 10 {
            middle = Some(key.id);
        }
        clip.apply_property_mutation(PropertyMutation::SetKeyframe {
            path: Transform2D::POSITION_PATH.into(),
            keyframe: key,
        })
        .unwrap();
    }
    let middle = middle.unwrap();
    sequence.video_tracks[0].add_clip(clip).unwrap();
    state.select_clip_by_id(clip_id).unwrap();
    let mut host = host_without_preview_workers(state, temp.path().join("preferences.json"));
    let bounds = Rect::new(0.0, 0.0, 1280.0, 1600.0);
    TreeWalker::layout(host.active_root_mut(), bounds);
    let generation = host.app_state().project_author_generation();
    let pending = PendingUiActions::default();
    pending.push(LayerCurveChannel::PositionY.action());
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert_eq!(host.app_state().project_author_generation(), generation);
    let curve_id = panel_curve_with_point_count(host.active_root(), PanelKind::Inspector, false, 3)
        .expect("selected Y curve");
    let (point, moved) = {
        let tree = WidgetTreeView::new(host.active_root_mut());
        let widget = tree.get(curve_id).unwrap();
        let editor = widget
            .as_any()
            .unwrap()
            .downcast_ref::<mondrian_ui_widgets::CurveEditor>()
            .unwrap();
        assert_eq!(editor.points()[1].y, 50.0);
        let point = editor.point_position(editor.points()[1]);
        assert!(widget.hit_test(point));
        (
            point,
            editor.point_position(mondrian_ui_widgets::CurvePoint::new(0.65, 70.0)),
        )
    };
    let before = host.app_state().active_sequence().unwrap().clone();
    let dispatch = |action| pending.push(action);
    let mut router = EventRouter::new(host.active_root().id());
    for event in [
        UiEvent::MouseDown {
            position: point,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::MouseMove { position: moved, modifiers: Modifiers::none() },
        UiEvent::MouseUp {
            position: moved,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
    ] {
        router.route(
            event,
            &mut WidgetTreeView::new(host.active_root_mut()),
            &dispatch,
        );
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    }
    assert!(router.captured().is_none());
    let bag = host
        .app_state()
        .active_sequence()
        .unwrap()
        .find_clip(clip_id)
        .unwrap()
        .intrinsic_parameter_bag();
    let property = bag.property(Transform2D::POSITION_PATH).unwrap();
    let key = property.keyframe_by_id(middle).expect("shared group retains identity");
    let PropertyValue::Vec2(value) = key.value else {
        panic!("position");
    };
    assert_eq!(value.x, 10.0);
    assert_ne!(value.y, 50.0);
    assert_ne!(key.time, time(10));
    assert_eq!(host.app_state().project_author_generation(), generation + 1);
    pending.push(Action::Undo);
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert!(host
        .app_state()
        .active_sequence()
        .unwrap()
        .author_state_eq_ignoring_revision(&before));
    pending.push(LayerCurveChannel::PositionX.action());
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    let curve_id = panel_curve_with_point_count(host.active_root(), PanelKind::Inspector, false, 3)
        .expect("selected X curve");
    let tree = WidgetTreeView::new(host.active_root_mut());
    let editor = tree
        .get(curve_id)
        .unwrap()
        .as_any()
        .unwrap()
        .downcast_ref::<mondrian_ui_widgets::CurveEditor>()
        .unwrap();
    assert_eq!(editor.points()[1].y, 10.0);
}

#[test]
fn host_title_inspector_samples_exact_animation_without_recreating_fields() {
    use mondrian_core::automation::{Keyframe, PropertyHost, PropertyMutation, PropertyValue};
    use mondrian_core::BasicTitle;
    use mondrian_ui_widgets::{ColorPickerTrigger, IconButton, NumberInput};
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let temp = tempfile::tempdir().unwrap();
    let mut state = workspace_app_state();
    let sequence = state.active_sequence_mut_uncommitted().unwrap();
    let time_base = sequence.time_base();
    let time =
        |frame| TimelineTime::from_frame_position(FramePosition::new(frame, time_base)).unwrap();
    let mut clip = Clip::new_basic_title(
        "Animated title",
        mondrian_core::default_basic_title_font_family(),
        time(0),
        time(20),
    )
    .unwrap();
    let size_address = clip
        .intrinsic_parameter_bag()
        .address_for_path(BasicTitle::FONT_SIZE_PATH)
        .unwrap();
    let fill_address =
        clip.intrinsic_parameter_bag().address_for_path(BasicTitle::FILL_PATH).unwrap();
    for (frame, size, color) in [
        (0, 100.0, Color::from_rgba8(0, 0, 0, 255)),
        (10, 200.0, Color::from_rgba8(255, 255, 255, 255)),
    ] {
        clip.apply_property_mutation(PropertyMutation::SetKeyframe {
            path: BasicTitle::FONT_SIZE_PATH.to_owned(),
            keyframe: Keyframe::linear(time(frame), PropertyValue::Float(size)),
        })
        .unwrap();
        clip.apply_property_mutation(PropertyMutation::SetKeyframe {
            path: BasicTitle::FILL_PATH.to_owned(),
            keyframe: Keyframe::linear(time(frame), PropertyValue::Color(color)),
        })
        .unwrap();
    }
    let clip_id = clip.id;
    let expected_fill =
        clip.intrinsic_parameter_bag().evaluate(BasicTitle::FILL_PATH, time(5)).unwrap();
    let PropertyValue::Color(expected_fill) = expected_fill else {
        panic!("fill");
    };
    sequence.video_tracks[0].add_clip(clip).unwrap();
    state.select_clip_by_id(clip_id).unwrap();
    state.seek(0).unwrap();
    let mut host = host_without_preview_workers(state, temp.path().join("preferences.json"));
    let bounds = Rect::new(0.0, 0.0, 1600.0, 1000.0);
    TreeWalker::layout(host.active_root_mut(), bounds);
    let generation = host.app_state().project_author_generation();
    let size_key = format!(
        "inspector.title.{clip_id}.{}",
        size_address.animation_track_id
    );
    let fill_key = format!(
        "inspector.title.{clip_id}.{}",
        fill_address.animation_track_id
    );
    let marker_key = format!("{size_key}.key");
    fn number(root: &dyn Widget, key: &str) -> Option<(mondrian_ui_core::WidgetId, f32)> {
        if let Some(input) = root.as_any().and_then(|any| any.downcast_ref::<NumberInput<f32>>())
            && input.control_inspection_key() == Some(key)
        {
            return Some((input.id(), input.committed_value()));
        }
        (0..root.child_count()).find_map(|i| number(root.child(i)?, key))
    }
    fn fill(root: &dyn Widget, key: &str) -> Option<(mondrian_ui_core::WidgetId, Color)> {
        if let Some(input) = root.as_any().and_then(|any| any.downcast_ref::<ColorPickerTrigger>())
            && input.control_inspection_key() == Some(key)
        {
            return Some((input.id(), input.color()));
        }
        (0..root.child_count()).find_map(|i| fill(root.child(i)?, key))
    }
    fn marker(root: &dyn Widget, key: &str) -> Option<(mondrian_ui_core::WidgetId, String)> {
        if let Some(button) = root.as_any().and_then(|any| any.downcast_ref::<IconButton>())
            && button.control_inspection_key() == Some(key)
        {
            return Some((button.id(), button.accessibility()?.name?));
        }
        (0..root.child_count()).find_map(|i| marker(root.child(i)?, key))
    }
    let (size_id, size) = number(host.active_root(), &size_key).expect("font size field");
    assert_eq!(size, 100.0);
    let (fill_id, _) = fill(host.active_root(), &fill_key).expect("title fill");
    let (marker_id, initial) = marker(host.active_root(), &marker_key).expect("current title key");
    host.app_state.borrow_mut().seek(5).unwrap();
    host.refresh_preview_state_without_rebuild();
    assert_eq!(
        number(host.active_root(), &size_key),
        Some((size_id, 150.0))
    );
    assert_eq!(
        fill(host.active_root(), &fill_key),
        Some((fill_id, expected_fill))
    );
    let (same_marker, middle) = marker(host.active_root(), &marker_key).unwrap();
    assert_eq!(same_marker, marker_id);
    assert_ne!(middle, initial);
    host.app_state.borrow_mut().seek(10).unwrap();
    host.refresh_preview_state_without_rebuild();
    assert_eq!(
        number(host.active_root(), &size_key),
        Some((size_id, 200.0))
    );
    assert_eq!(
        marker(host.active_root(), &marker_key),
        Some((marker_id, initial))
    );
    assert_eq!(host.app_state().project_author_generation(), generation);
    host.preview_service.shutdown();
}

#[test]
fn host_precision_roll_retains_pointer_owner_through_selection_refresh() {
    use mondrian_ui_core::tree::WidgetTreeView;
    use mondrian_ui_core::types::KeyCode;
    use mondrian_ui_events::EventRouter;
    use mondrian_ui_widgets::{TimelineClipRef, TimelineTool};
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let temp = tempfile::tempdir().unwrap();
    let mut state = workspace_app_state();
    let sequence = state.active_sequence_mut_uncommitted().unwrap();
    let tb = sequence.time_base();
    let time = |frame| TimelineTime::from_frame_position(FramePosition::new(frame, tb)).unwrap();
    let clips = [0, 20, 40].map(|frame| {
        Clip::new_solid_color(
            AssetId::new(),
            Color::from_rgba8(24, 80, 160, 255),
            time(frame),
            time(20),
        )
        .unwrap()
    });
    let middle = clips[1].id;
    for clip in clips {
        sequence.video_tracks[0].add_clip(clip).unwrap();
    }
    let mut host = host_without_preview_workers(state, temp.path().join("preferences.json"));
    let bounds = Rect::new(0.0, 0.0, 1600.0, 900.0);
    TreeWalker::layout(host.active_root_mut(), bounds);
    let (timeline_id, start, scale) = {
        let timeline = crate::app_ui::shell::find_timeline_view(host.active_root()).unwrap();
        let rect = (0..8)
            .find_map(|track_index| {
                timeline.clip_bounds(TimelineClipRef { track_index, clip_index: 2 })?;
                timeline.clip_bounds(TimelineClipRef { track_index, clip_index: 1 })
            })
            .expect("visible three-clip track");
        (
            timeline.id(),
            Point::new(rect.x + 1.0, rect.center().y),
            timeline.pixels_per_frame(),
        )
    };
    let pending = PendingUiActions::default();
    let dispatch = |action| pending.push(action);
    let mut router = EventRouter::new(host.active_root().id());
    assert!(router.focus_widget(
        &mut WidgetTreeView::new(host.active_root_mut()),
        timeline_id,
        &dispatch
    ));
    let modifier = Modifiers::none();
    router.route(
        UiEvent::KeyDown { key: KeyCode::R, modifiers: modifier },
        &mut WidgetTreeView::new(host.active_root_mut()),
        &dispatch,
    );
    assert_eq!(
        crate::app_ui::shell::find_timeline_view(host.active_root())
            .unwrap()
            .active_tool(),
        TimelineTool::Roll
    );
    let generation = host.app_state().project_author_generation();
    router.route(
        UiEvent::MouseDown {
            position: start,
            button: MouseButton::Left,
            modifiers: modifier,
        },
        &mut WidgetTreeView::new(host.active_root_mut()),
        &dispatch,
    );
    assert_eq!(router.captured(), Some(timeline_id));
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    host.refresh_if_dirty(bounds);
    assert!(host.has_transient_interaction());
    assert_eq!(host.app_state().project_author_generation(), generation);
    assert!(host.app_state().selected_clips().iter().any(|clip| clip.clip_id == middle));
    let end = Point::new(start.x + 5.0 * scale, start.y);
    router.route(
        UiEvent::MouseUp {
            position: end,
            button: MouseButton::Left,
            modifiers: modifier,
        },
        &mut WidgetTreeView::new(host.active_root_mut()),
        &dispatch,
    );
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    host.refresh_if_dirty(bounds);
    assert!(router.captured().is_none());
    assert!(!host.has_transient_interaction());
    assert_eq!(
        host.app_state().active_sequence().unwrap().video_tracks[0].clips[1].position,
        time(25)
    );
    assert!(host.app_state.borrow_mut().undo_timeline().unwrap());
    assert_eq!(
        host.app_state().active_sequence().unwrap().video_tracks[0].clips[1].position,
        time(20)
    );
}

#[test]
fn host_defers_dirty_refresh_while_shell_overlay_is_open() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 720.0);
    let mut host = AppUiHost::new(workspace_app_state());
    TreeWalker::layout(host.root_mut(), bounds);

    let menu_bounds = host.root().menu_bar_bounds_for_test();
    let menu_point = Point::new(menu_bounds.x + 16.0, menu_bounds.center().y);
    click_root(host.root_mut(), menu_point);
    assert!(
        widget_tree_has_transient_interaction(host.active_root()),
        "test setup should leave the File menu overlay open"
    );

    host.mark_dirty();
    host.refresh_if_dirty(bounds);

    assert!(
        widget_tree_has_transient_interaction(host.active_root()),
        "dirty model refresh should not rebuild away an active menu/search overlay"
    );
    assert!(host.has_pending_ui_refresh());
    assert!(!host.needs_ui_redraw());
    host.preview_dirty.set(true);
    assert!(host.needs_ui_redraw());
    host.refresh_if_dirty(bounds);
    assert!(!host.needs_ui_redraw());
    host.mark_dirty();
    assert!(host.needs_ui_redraw());
    host.refresh_if_dirty(bounds);
    assert!(!host.needs_ui_redraw());
    host.force_model_refresh();
    host.mark_dirty();
    assert!(host.needs_ui_redraw());
    host.refresh_if_dirty(bounds);
    assert!(!host.has_pending_ui_refresh());
}

#[test]
fn host_returns_window_commands_without_dispatching_to_app_state() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut host = AppUiHost::new(AppState::new());
    let pending = PendingUiActions::default();

    pending.push(Action::ToggleFullscreen);
    pending.push(crate::app::ui_actions::app_shell_quit_action());
    let commands = host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );

    assert_eq!(
        commands,
        AppUiShellCommands {
            quit: true,
            toggle_fullscreen: true,
            ..AppUiShellCommands::default()
        }
    );
    assert!(!host.app_state().has_open_project());
    let waveform_shutdown =
        host.waveform_service.shutdown_until(Instant::now() + Duration::from_secs(1));
    assert!(
        waveform_shutdown.all_resources_released(),
        "{waveform_shutdown:#?}"
    );
    let thumbnails = host.asset_thumbnails.shutdown_until(Instant::now()).expect("sole closer");
    let catalog = host.audio_device_catalog.shutdown_until(Instant::now());
    assert!(thumbnails.all_resources_released(), "{thumbnails:?}");
    assert!(catalog.all_resources_released(), "{catalog:?}");
    assert!(!host.audio_device_catalog.request_refresh());
}

#[cfg(feature = "validation")]
#[test]
fn returned_app_owner_needs_a_new_still_ticket_for_its_next_window() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut state = workspace_app_state_with_timed_solid();
    state.seek(4).expect("seek still picture");
    let before = state.playback_diagnostic_snapshot();
    let old = state
        .playback_frame_presentation_ticket(mondrian_playback::FramePresentationQuality::Ready)
        .expect("first Window ticket");
    let host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        temp_preferences_path("returned-window-ticket-first"),
    );
    assert!(matches!(
        host.present_transparent_viewer_output(PreviewPresentationCandidate::new((), Some(old))),
        FramePresentationDisposition::Presented(_)
    ));
    let deadline = Instant::now() + VALIDATION_UI_SERVICE_SHUTDOWN_TIMEOUT;
    let (state, first_shutdown) = host.into_app_state_until(deadline);
    assert!(
        first_shutdown.all_resources_released(),
        "{first_shutdown:#?}"
    );
    assert!(state.pending_playback_frame_demand_identity().is_none());

    let host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        temp_preferences_path("returned-window-ticket-second"),
    );
    assert_eq!(host.viewer_gpu_preparation(Instant::now()), None);
    host.renew_still_frame_demand_after_output_retirement()
        .expect("bind the next physical Window carrier");
    let new = host.app_state().pending_playback_frame_demand_identity().expect("new ticket");
    assert_ne!(new, old.identity());
    assert_eq!(host.app_state().playback_diagnostic_snapshot(), before);
    assert_eq!(
        host.viewer_gpu_preparation(Instant::now()),
        Some(ViewerGpuPreparation::Current)
    );
    assert_eq!(
        host.present_transparent_viewer_output(PreviewPresentationCandidate::new((), Some(old))),
        FramePresentationDisposition::LostAuthority
    );
    assert_eq!(
        host.app_state().pending_playback_frame_demand_identity(),
        Some(new)
    );
    let (state, second_shutdown) = host.into_app_state_until(deadline);
    assert!(
        second_shutdown.all_resources_released(),
        "{second_shutdown:#?}"
    );
    let app_shutdown = state.shutdown_for_endurance(deadline);
    assert!(app_shutdown.all_resources_released(), "{app_shutdown:#?}");
}

#[cfg(feature = "validation")]
#[test]
fn validation_host_returns_app_owner_after_closing_ui_services() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let host = AppUiHost::new(AppState::new());

    let deadline = Instant::now()
        .checked_add(VALIDATION_UI_SERVICE_SHUTDOWN_TIMEOUT)
        .expect("test UI shutdown deadline");
    let (state, ui_shutdown) = host.into_app_state_until(deadline);

    assert!(ui_shutdown.all_resources_released(), "{ui_shutdown:#?}");
    let shutdown = state.shutdown_for_endurance(deadline);
    assert!(shutdown.all_resources_released(), "{shutdown:#?}");
    assert!(ui_shutdown.auxiliary.thumbnails.expect("sole closer").worker_started);
    // Test-disabled discovery is explicit, not proof of a native enumeration.
    assert!(!ui_shutdown.auxiliary.catalog.initial_discovery_required);
    let mut corrupted = ui_shutdown;
    corrupted.auxiliary.thumbnails.as_mut().expect("sole closer").worker =
        crate::app::owned_worker_lifecycle::OwnedWorkerShutdown::TimedOutDetached;
    assert!(!corrupted.all_resources_released());
    let mut corrupted = ui_shutdown;
    corrupted.auxiliary.catalog.workers_started = 1;
    assert!(!corrupted.all_resources_released());
}

#[cfg(feature = "validation")]
#[test]
#[ignore = "requires actual native audio-device enumeration"]
fn validation_host_native_ui_owners_close_with_the_same_app() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut state = AppState::new();
    state.set_status_hint(
        AppMessage::new("status-opaque-detail").with_text("detail", "native UI closure identity"),
        false,
    );
    let mut host = AppUiHost::new(state);
    assert!(host.audio_device_catalog.request_refresh());
    let deadline = Instant::now() + Duration::from_secs(15);
    let (state, ui) = host.into_app_state_until(deadline);
    let hint = state.status_hint().cloned();
    let app = state.shutdown_for_endurance(deadline);
    assert!(ui.all_resources_released(), "{ui:?}");
    assert!(app.all_resources_released(), "{app:?}");
    assert_eq!(ui.auxiliary.catalog.workers_started, 1);
    assert_eq!(ui.auxiliary.catalog.workers_joined, 1);
    assert!(format!("{hint:?}").contains("native UI closure identity"));
}

#[cfg(feature = "validation")]
#[test]
fn validation_host_does_not_renew_a_shared_shutdown_deadline() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let host = AppUiHost::new(AppState::new());
    let (entered_tx, entered_rx) = std::sync::mpsc::sync_channel(0);
    let (release_tx, release_rx) = std::sync::mpsc::sync_channel(0);
    let (finished_tx, finished_rx) = std::sync::mpsc::sync_channel(0);
    let worker = std::thread::spawn(move || {
        entered_tx.send(()).expect("report slow Preview owner entry");
        release_rx.recv().expect("release slow Preview owner");
        finished_tx.send(()).expect("report slow Preview owner exit");
    });
    host.preview_service.retain_shutdown_worker_for_test(worker);
    entered_rx.recv().expect("slow Preview owner entered");
    let started = Instant::now();
    let deadline = started
        .checked_add(Duration::from_millis(10))
        .expect("test UI shutdown deadline");

    let (state, ui_shutdown) = host.into_app_state_until(deadline);

    release_tx.send(()).expect("release detached Preview owner");
    finished_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("detached Preview owner exited");
    assert!(
        ui_shutdown.preview.worker_timeouts >= 1,
        "synthetic blocked owner must time out: {ui_shutdown:#?}"
    );
    assert_eq!(
        ui_shutdown.preview.worker_timeouts, ui_shutdown.preview.worker_deadline_detachments,
        "every owner beyond the shared deadline must detach: {ui_shutdown:#?}"
    );
    assert!(!ui_shutdown.all_resources_released());
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "UI shutdown renewed its caller-owned absolute deadline"
    );
    let app_shutdown = state.shutdown_for_endurance(
        Instant::now()
            .checked_add(Duration::from_secs(5))
            .expect("App cleanup deadline"),
    );
    assert!(app_shutdown.all_resources_released(), "{app_shutdown:#?}");
}

#[test]
fn host_guards_unsaved_close_project_with_pending_modal() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut host = AppUiHost::new(workspace_app_state());
    let pending = PendingUiActions::default();

    pending.push(Action::CloseProject);
    let commands = host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );

    assert_eq!(commands, AppUiShellCommands::default());
    assert!(host.app_state().has_open_project());
    assert!(host.root.has_pending_close_dialog());
    assert_eq!(
        host.pending_close_action,
        Some(PendingCloseAction::CloseProject)
    );
}

#[test]
fn host_guards_unsaved_quit_after_canceling_preview_work() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut host = workspace_host_without_preview_workers("quit-cancel-preview-work");
    host.preview_service.seed_pending_preview_work_for_test();
    let pending = PendingUiActions::default();

    pending.push(crate::app::ui_actions::app_shell_quit_action());
    let commands = host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );

    assert_eq!(commands, AppUiShellCommands::default());
    assert!(host.app_state().has_open_project());
    assert!(host.root.has_pending_close_dialog());
    let diagnostics = host.preview_service.diagnostics();
    assert_eq!(diagnostics.interactive_cancel_requests, 1);
    assert_eq!(diagnostics.interactive_cancel_scheduler_requests, 1);
    assert_eq!(diagnostics.interactive_cancel_queued_jobs, 1);
    assert_eq!(diagnostics.queue_canceled_jobs, 1);
    assert_eq!(diagnostics.scheduler.pending_requests, 0);
    assert_eq!(diagnostics.worker_queue.queued_jobs, 0);
}

#[test]
fn host_can_cancel_pending_close_project() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut host = AppUiHost::new(workspace_app_state());
    let pending = PendingUiActions::default();

    pending.push(Action::CloseProject);
    host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );
    pending.push(crate::app::ui_actions::app_shell_pending_close_cancel_action());
    let commands = host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );

    assert_eq!(commands, AppUiShellCommands::default());
    assert!(host.app_state().has_open_project());
    assert!(!host.root.has_pending_close_dialog());
    assert_eq!(host.pending_close_action, None);
}

#[test]
fn host_can_discard_pending_close_project() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut host = AppUiHost::new(workspace_app_state());
    let pending = PendingUiActions::default();

    pending.push(Action::CloseProject);
    host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );
    pending.push(crate::app::ui_actions::app_shell_pending_close_discard_action());
    let commands = host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );

    assert_eq!(commands, AppUiShellCommands::default());
    assert!(host.app_state().has_open_project());
    assert_eq!(
        host.quiescing_close_action,
        Some(PendingCloseAction::CloseProject)
    );
    assert!(!poll_host_until_project_close_finishes(&mut host));
    assert!(!host.app_state().has_open_project());
    assert!(!host.root.has_pending_close_dialog());
}

#[test]
fn host_can_save_and_continue_pending_close_project() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut host = AppUiHost::new(saved_workspace_app_state("save-close"));
    let pending = PendingUiActions::default();

    pending.push(Action::CloseProject);
    host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );
    assert!(host.root.has_pending_close_dialog());
    pending.push(crate::app::ui_actions::app_shell_pending_close_save_continue_action());
    let commands = host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );

    assert_eq!(commands, AppUiShellCommands::default());
    assert!(host.app_state().has_open_project());
    assert_eq!(
        host.quiescing_close_action,
        Some(PendingCloseAction::CloseProject)
    );
    assert!(!poll_host_until_project_close_finishes(&mut host));
    assert!(!host.app_state().has_open_project());
    assert!(!host.root.has_pending_close_dialog());
}

#[test]
fn host_does_not_quit_when_project_persistence_cannot_quiesce() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut state = saved_workspace_app_state("quit-quiescence-failure");
    state.save_project_file().expect("establish clean baseline");
    let project_file = state.authoring.as_ref().expect("open project").project_file().to_path_buf();
    state.test_poison_project_persistence_admission();
    let mut host = AppUiHost::new(state);
    let pending = PendingUiActions::default();

    pending.push(crate::app::ui_actions::app_shell_quit_action());
    let commands = host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );

    assert!(!commands.quit);
    assert!(host.app_state().has_open_project());
    assert!(host.app_state().status_hint().is_some_and(|(_, is_error)| *is_error));
    drop(host);
    cleanup_project_file(&project_file);
}

#[test]
fn host_requires_explicit_discard_before_quitting_a_faulted_handoff() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut state = saved_workspace_app_state("quit-fault-force-discard");
    state.save_project_file().expect("establish clean baseline");
    let project_file = state.authoring.as_ref().expect("open project").project_file().to_path_buf();
    let mut host = AppUiHost::new(state);
    let pending = PendingUiActions::default();

    pending.push(crate::app::ui_actions::app_shell_quit_action());
    let commands = host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );
    assert_eq!(commands, AppUiShellCommands::default());
    assert_eq!(
        host.quiescing_close_action,
        Some(PendingCloseAction::QuitApp)
    );
    host.app_state.borrow_mut().test_poison_project_persistence_admission();
    assert!(!poll_host_until_project_close_finishes(&mut host));
    assert!(host.app_state().has_open_project());
    assert!(host.root.has_pending_close_dialog());
    assert_eq!(host.pending_close_action, Some(PendingCloseAction::QuitApp));

    pending.push(crate::app::ui_actions::app_shell_pending_close_discard_action());
    let commands = host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );
    assert_eq!(
        commands,
        AppUiShellCommands { quit: true, ..AppUiShellCommands::default() }
    );
    assert!(!host.app_state().has_open_project());
    cleanup_project_file(&project_file);
}

#[test]
fn host_guards_unsaved_quit_until_discarded() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut host = AppUiHost::new(workspace_app_state());
    let pending = PendingUiActions::default();

    pending.push(crate::app::ui_actions::app_shell_quit_action());
    let commands = host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );
    assert_eq!(commands, AppUiShellCommands::default());
    assert!(host.app_state().has_open_project());
    assert!(host.root.has_pending_close_dialog());

    pending.push(crate::app::ui_actions::app_shell_pending_close_discard_action());
    let commands = host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );

    assert_eq!(commands, AppUiShellCommands::default());
    assert!(host.app_state().has_open_project());
    assert_eq!(
        host.quiescing_close_action,
        Some(PendingCloseAction::QuitApp)
    );
    assert!(poll_host_until_project_close_finishes(&mut host));
    assert!(!host.app_state().has_open_project());
}

#[test]
fn host_returns_custom_chrome_window_commands() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut host = AppUiHost::new(AppState::new());
    let pending = PendingUiActions::default();

    pending.push(crate::app::ui_actions::app_shell_window_minimize_action());
    pending.push(crate::app::ui_actions::app_shell_window_toggle_maximize_action());
    pending.push(crate::app::ui_actions::app_shell_window_drag_action());
    let commands = host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );

    assert_eq!(
        commands,
        AppUiShellCommands {
            minimize: true,
            toggle_maximize: true,
            begin_window_drag: true,
            ..AppUiShellCommands::default()
        }
    );
    assert!(!host.app_state().has_open_project());
}

#[test]
fn host_applies_and_persists_theme_preference_updates() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let path = temp_preferences_path("theme-preferences");
    let mut host = AppUiHost::new_with_preferences_path(
        AppState::new(),
        AppUiPreferences::default(),
        path.clone(),
    );
    let pending = PendingUiActions::default();

    pending.push(
        crate::app::ui_actions::app_shell_preferences_theme_changed_action(ThemePreference::Light),
    );
    let commands = host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );

    assert_eq!(commands, AppUiShellCommands::default());
    assert_eq!(host.preferences().theme_preference, ThemePreference::Light);
    assert_eq!(
        load_app_ui_preferences_from(&path).theme_preference,
        ThemePreference::Light
    );

    std::fs::remove_file(path).ok();
}

#[test]
fn host_persists_ui_locale_without_mutating_project_state() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let path = temp_preferences_path("locale-preferences");
    let mut host = AppUiHost::new_with_preferences_path(
        AppState::new(),
        AppUiPreferences::default(),
        path.clone(),
    );
    let pending = PendingUiActions::default();
    pending.push(
        crate::app::ui_actions::app_shell_preferences_locale_changed_action(
            crate::app_ui::localization::AppUiLocalePreference::EnUs,
        ),
    );

    let commands = host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );

    assert_eq!(commands, AppUiShellCommands::default());
    assert_eq!(
        host.preferences().locale_preference,
        crate::app_ui::localization::AppUiLocalePreference::EnUs
    );
    assert_eq!(
        load_app_ui_preferences_from(&path).locale_preference,
        crate::app_ui::localization::AppUiLocalePreference::EnUs
    );
    assert!(!host.app_state().has_open_project());
    std::fs::remove_file(path).ok();
}

#[test]
fn host_persists_specific_audio_device_intent_without_authoring_state() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let path = temp_preferences_path("audio-output-device-preferences");
    let mut host = AppUiHost::new_with_preferences_path(
        AppState::new(),
        AppUiPreferences::default(),
        path.clone(),
    );
    let device_id =
        mondrian_media::RealtimeAudioOutputDeviceId::new("wasapi:host-preference-device")
            .expect("fixture device identity");
    let selection = mondrian_media::RealtimeAudioOutputDeviceSelection::Specific { device_id };
    let pending = PendingUiActions::default();
    pending.push(
        crate::app::ui_actions::app_shell_preferences_audio_output_device_changed_action(
            selection.clone(),
        ),
    );

    let commands = host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );

    assert_eq!(commands, AppUiShellCommands::default());
    assert_eq!(host.preferences().audio_output_device, selection);
    assert_eq!(
        load_app_ui_preferences_from(&path).audio_output_device,
        selection
    );
    std::fs::remove_file(path).ok();
}

#[test]
fn deferred_audio_layout_preference_is_applied_to_the_next_playback_owner() {
    use mondrian_core::AudioChannelLayout;
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let path = temp_preferences_path("monitoring-layout-preferences");
    let mut host = AppUiHost::new_with_preferences_path(
        AppState::new(),
        AppUiPreferences::default(),
        path.clone(),
    );
    let original_layout = host.app_state().audio_output_layout_for_test().unwrap();
    let new_layout = [
        AudioChannelLayout::Surround71,
        AudioChannelLayout::Surround51Side,
    ]
    .into_iter()
    .find(|&layout| layout != original_layout)
    .unwrap();
    let pending = PendingUiActions::default();
    pending.push(
        crate::app::ui_actions::app_shell_preferences_audio_output_layout_changed_action(
            new_layout,
        ),
    );
    host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );
    assert!(!host.app_state().has_open_project());
    assert_eq!(
        host.app_state().audio_output_layout_for_test(),
        Some(original_layout)
    );
    drop(host);

    let preferences = load_app_ui_preferences_from(&path);
    std::fs::remove_file(path).ok();
    let reopened = AppState::new_with_audio_output_layout(preferences.audio_output_layout);
    assert_eq!(reopened.audio_output_layout_for_test(), Some(new_layout));
}

#[test]
fn host_restores_applies_and_persists_machine_local_display_policy() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let path = temp_preferences_path("display-management-preferences");
    let restored = mondrian_core::DisplayManagementPolicy::default()
        .with_monitor_output(mondrian_core::MonitorOutputIntent::ColorSpace(
            mondrian_core::ColorSpace::DisplayP3,
        ))
        .expect("Display P3 monitor target")
        .with_calibration(mondrian_core::DisplayCalibrationPolicy::OsDefault)
        .expect("OS default ICC calibration")
        .with_icc_rendering_intent(mondrian_core::IccRenderingIntent::RelativeColorimetric);
    let preferences = AppUiPreferences {
        display_management: restored.clone(),
        ..Default::default()
    };
    let mut host =
        AppUiHost::new_with_preferences_path(AppState::new(), preferences.clone(), path.clone());
    assert_eq!(host.app_state().viewer_display_management(), &restored);

    let next = restored.with_viewer_mode(mondrian_core::ViewerDisplayMode::HdrPq);
    let pending = PendingUiActions::default();
    pending.push(
        crate::app::ui_actions::app_shell_preferences_display_management_changed_action(
            next.clone(),
        ),
    );
    host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );

    assert_eq!(host.app_state().viewer_display_management(), &next);
    assert_eq!(host.preferences().display_management, next);
    assert_eq!(
        load_app_ui_preferences_from(&path).display_management,
        host.preferences().display_management
    );
    std::fs::remove_file(path).ok();
}

#[test]
fn host_resolves_system_theme_preference_from_desktop_theme() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut host = AppUiHost::new_with_preferences_path(
        AppState::new(),
        AppUiPreferences::default(),
        temp_preferences_path("system-theme-preferences"),
    );

    assert_eq!(host.preferences().theme_preference, ThemePreference::System);
    assert_eq!(current_theme().name, "Dark");

    assert!(host.set_system_theme_preset(ThemePreset::Light));
    assert_eq!(current_theme().name, "Light");
    assert!(host.set_system_theme_preset(ThemePreset::Dark));
    assert_eq!(current_theme().name, "Dark");

    let explicit = AppUiPreferences {
        theme_preference: ThemePreference::Dark,
        ..Default::default()
    };
    let mut explicit_host = AppUiHost::new_with_preferences_path(
        AppState::new(),
        explicit,
        temp_preferences_path("explicit-theme-preferences"),
    );

    assert!(!explicit_host.set_system_theme_preset(ThemePreset::Light));
    assert_eq!(current_theme().name, "Dark");
}

#[test]
fn host_applies_and_persists_shortcut_preference_updates() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let path = temp_preferences_path("shortcut-preferences");
    let mut preferences = AppUiPreferences::default();
    preferences
        .shortcut_overrides
        .push(AppUiShortcutOverride { id: "panel.inspector".to_owned(), binding: None });
    let mut host = AppUiHost::new_with_preferences_path(AppState::new(), preferences, path.clone());
    let pending = PendingUiActions::default();

    pending.push(
        crate::app::ui_actions::app_shell_preferences_shortcut_disabled_action("file.save_project"),
    );
    pending.push(
        crate::app::ui_actions::app_shell_preferences_shortcut_reset_action("panel.inspector"),
    );
    pending.push(
        crate::app::ui_actions::app_shell_preferences_shortcut_rebound_action(
            crate::app::ui_actions::PreferencesShortcutReboundPayload {
                id: "file.save_project".to_owned(),
                key: "I".to_owned(),
                ctrl: true,
                alt: true,
                shift: false,
                meta: false,
            },
        ),
    );
    let commands = host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );

    assert_eq!(commands, AppUiShellCommands::default());
    assert_eq!(
        host.preferences().shortcut_overrides,
        vec![
            AppUiShortcutOverride { id: "panel.inspector".to_owned(), binding: None },
            AppUiShortcutOverride {
                id: "file.save_project".to_owned(),
                binding: Some(AppUiShortcutBinding {
                    key: AppUiShortcutKey::I,
                    ctrl: true,
                    alt: true,
                    shift: false,
                    meta: false,
                }),
            },
        ]
    );
    assert_eq!(
        load_app_ui_preferences_from(&path).shortcut_overrides,
        host.preferences().shortcut_overrides
    );

    std::fs::remove_file(path).ok();
}

#[test]
fn named_workspace_dialog_and_persistence_round_trip_through_host() {
    use crate::app_ui::workspace_dialog::{self, workspace_action};
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    use mondrian_ui_core::types::KeyCode;
    use mondrian_ui_core::FocusManager;
    use mondrian_ui_events::EventRouter;
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("preferences.json");
    let mut host = AppUiHost::new_with_preferences_path(
        workspace_app_state(),
        AppUiPreferences::default(),
        path.clone(),
    );
    let bounds = Rect::new(0.0, 0.0, 1280.0, 720.0);
    let pending = PendingUiActions::default();
    let drain = |host: &mut AppUiHost| {
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        TreeWalker::layout(host.root_mut(), bounds);
    };
    let fill_name = |host: &mut AppUiHost, name: &str| {
        let scope = host.root().keyboard_focus_scope().expect("name dialog");
        let (input_id, point) = {
            let tree = WidgetTreeView::new(host.active_root_mut());
            let input = tree.get(scope).expect("dialog").child(2).expect("name input");
            let rect = input.accessibility_bounds().expect("input bounds");
            (
                input.id(),
                Point::new(rect.x + rect.width * 0.5, rect.y + rect.height * 0.5),
            )
        };
        let mut router = EventRouter::new(host.active_root().id());
        let dispatch = |action| pending.push(action);
        for event in [
            UiEvent::MouseDown {
                position: point,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            UiEvent::MouseUp {
                position: point,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            UiEvent::KeyDown {
                key: KeyCode::A,
                modifiers: crate::app_ui::test_utils::primary_text_modifiers(),
            },
            UiEvent::TextInput(name.to_owned()),
            UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
        ] {
            router.route(
                event,
                &mut WidgetTreeView::new(host.active_root_mut()),
                &dispatch,
            );
        }
        assert_eq!(router.focus_manager().focused_widget(), Some(input_id));
        drain(host);
        assert!(host.root().keyboard_focus_scope().is_none());
    };

    TreeWalker::layout(host.root_mut(), bounds);
    pending.push(workspace_action(workspace_dialog::NEW));
    drain(&mut host);
    let scope = host.root().keyboard_focus_scope();
    assert!(scope.is_some());
    pending.push(workspace_action(workspace_dialog::CONFIRM));
    drain(&mut host);
    assert_eq!(
        host.root().keyboard_focus_scope(),
        scope,
        "invalid name retains dialog"
    );
    fill_name(&mut host, "Assembly");
    let WorkspacePreset::Named(id) = host.root().workspace_preset() else {
        panic!("saved name");
    };
    drag_first_splitter_to(host.root_mut(), 0.72);
    host.sync_workspace_layout_from_root();
    let expected = host.root().workspace_layout().unwrap();
    pending.push(workspace_action(workspace_dialog::RENAME));
    drain(&mut host);
    fill_name(&mut host, "Cut");
    let loaded = load_app_ui_preferences_from(&path);
    assert_eq!(loaded.workspace_preset, WorkspacePreset::Named(id));
    assert_eq!(loaded.named_workspaces.get(id).unwrap().name, "Cut");
    assert_eq!(loaded.named_workspaces.get(id).unwrap().layout, expected);
    drop(host);
    let mut host =
        AppUiHost::new_with_preferences_path(workspace_app_state(), loaded, path.clone());
    TreeWalker::layout(host.root_mut(), bounds);
    assert_eq!(host.root().workspace_preset(), WorkspacePreset::Named(id));
    assert_eq!(host.root().workspace_layout(), Some(expected.clone()));
    pending.push(Action::SwitchWorkspace(WorkspacePreset::Audio));
    drain(&mut host);
    pending.push(Action::SwitchWorkspace(WorkspacePreset::Named(id)));
    drain(&mut host);
    assert_eq!(host.root().workspace_layout(), Some(expected));
    pending.push(workspace_action(workspace_dialog::DELETE));
    drain(&mut host);
    let loaded = load_app_ui_preferences_from(&path);
    assert_eq!(loaded.workspace_preset, WorkspacePreset::Custom);
    assert!(loaded.custom_workspace_layout.is_some());
    assert!(loaded.named_workspaces.is_empty());
}

#[test]
fn host_persists_workspace_preference_updates() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let path = temp_preferences_path("workspace-preferences");
    let mut host = AppUiHost::new_with_preferences_path(
        AppState::new(),
        AppUiPreferences {
            version: AppUiPreferences::default().version,
            theme_preference: ThemePreference::Dark,
            locale_preference: Default::default(),
            workspace_preset: WorkspacePreset::Editing,
            recent_projects: Vec::new(),
            installed_audio_plugins: Vec::new(),
            installed_openfx_bundles: Vec::new(),
            shortcut_overrides: Vec::new(),
            floating_tools: Vec::new(),
            named_workspaces: Default::default(),
            custom_workspace_layout: None,
            waveform_display: WaveformDisplay::BottomAligned,
            inspector_scale_linked: true,
            viewer_canvas_background: ViewerCanvasBackground::Checkerboard,
            video_scopes: Default::default(),
            audio_output_device: Default::default(),
            audio_output_layout: super::super::preferences_store::default_audio_output_layout(),
            reference_output: Default::default(),
            display_management: Default::default(),
        },
        path.clone(),
    );
    let pending = PendingUiActions::default();

    pending.push(Action::SwitchWorkspace(WorkspacePreset::Color));
    let commands = host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );

    assert_eq!(commands, AppUiShellCommands::default());
    assert_eq!(host.root().workspace_preset(), WorkspacePreset::Color);
    assert_eq!(host.preferences().workspace_preset, WorkspacePreset::Color);
    let loaded = load_app_ui_preferences_from(&path);
    assert_eq!(loaded.workspace_preset, WorkspacePreset::Color);
    assert_eq!(loaded.theme_preference, ThemePreference::Dark);

    std::fs::remove_file(path).ok();
}

#[test]
fn host_promotes_dragged_builtin_workspace_to_persisted_custom_layout() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let path = temp_preferences_path("workspace-custom-layout");
    let mut host = AppUiHost::new_with_preferences_path(
        workspace_app_state(),
        AppUiPreferences::default(),
        path.clone(),
    );
    TreeWalker::layout(host.root_mut(), Rect::new(0.0, 0.0, 1280.0, 720.0));
    assert_eq!(host.root().workspace_preset(), WorkspacePreset::Editing);

    drag_first_splitter_to(host.root_mut(), 0.78);
    let dragged_ratio = host.root().dock().ratio();
    host.sync_workspace_layout_from_root();

    assert_eq!(host.root().workspace_preset(), WorkspacePreset::Custom);
    assert_eq!(host.preferences().workspace_preset, WorkspacePreset::Custom);
    assert!(host.preferences().custom_workspace_layout.is_some());
    assert!((host.root().dock().ratio() - dragged_ratio).abs() < f32::EPSILON);
    let loaded = load_app_ui_preferences_from(&path);
    assert_eq!(loaded.workspace_preset, WorkspacePreset::Custom);
    assert_eq!(
        loaded.custom_workspace_layout,
        host.preferences().custom_workspace_layout
    );

    std::fs::remove_file(path).ok();
}

#[test]
fn host_persists_toggle_panel_hidden_custom_layout() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let path = temp_preferences_path("workspace-toggle-layout");
    let mut host = AppUiHost::new_with_preferences_path(
        workspace_app_state(),
        AppUiPreferences::default(),
        path.clone(),
    );
    TreeWalker::layout(host.root_mut(), Rect::new(0.0, 0.0, 1280.0, 720.0));
    let pending = PendingUiActions::default();

    pending.push(Action::TogglePanel(PanelKind::Inspector));
    let commands = host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );

    assert_eq!(commands, AppUiShellCommands::default());
    assert_eq!(host.root().workspace_preset(), WorkspacePreset::Custom);
    let layout = host.preferences().custom_workspace_layout.as_ref().expect("layout");
    assert!(!layout.contains_panel(PanelKind::Inspector));
    assert!(layout.contains_panel(PanelKind::Viewer));
    let loaded = load_app_ui_preferences_from(&path);
    assert_eq!(loaded.workspace_preset, WorkspacePreset::Custom);
    assert_eq!(
        loaded.custom_workspace_layout,
        host.preferences().custom_workspace_layout
    );

    std::fs::remove_file(path).ok();
}

#[test]
fn host_export_paste_changes_submit_availability_before_blur() {
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    use mondrian_ui_core::{KeyCode, WidgetId};

    fn destination(widget: &dyn Widget) -> Option<WidgetId> {
        if widget.as_any().is_some_and(|w| w.is::<mondrian_ui_widgets::TextInput>()) {
            return Some(widget.id());
        }
        (0..widget.child_count()).find_map(|i| destination(widget.child(i)?))
    }

    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let mut state = AppState::new();
    state.test_set_sequence(Some(Sequence::new("Review")));
    let mut host = AppUiHost::new(state);
    let bounds = Rect::new(0.0, 0.0, 960.0, 540.0);
    let pending = PendingUiActions::default();
    pending.push(crate::app_ui::panels::DetailPage::Overview.action());
    let platform = NumericTextClipboardPlatform::default();
    platform.clipboard_copy("Review.mp4").expect("copy path");
    host.drain_pending_actions(&pending, bounds, &platform);
    TreeWalker::layout(host.active_root_mut(), bounds);
    let root = host.active_root_mut();
    let scope = root.keyboard_focus_scope().expect("export modal");
    let mut router = mondrian_ui_events::EventRouter::with_platform(root.id(), Box::new(platform));
    let mut tree = WidgetTreeView::new(root);
    let modal = tree.get(scope).expect("dialog");
    let path = destination(modal).expect("destination");
    let submit = modal.child(modal.child_count() - 1).expect("submit").id();
    let dispatch = |action| panic!("premature export action {action:?}");
    assert!(router.focus_widget(&mut tree, path, &dispatch));
    let primary = crate::app_ui::test_utils::primary_text_modifiers();
    for (key, modifiers, disabled) in [
        (KeyCode::V, primary, false),
        (KeyCode::A, primary, false),
        (KeyCode::Backspace, Modifiers::none(), true),
    ] {
        router.route(UiEvent::KeyDown { key, modifiers }, &mut tree, &dispatch);
        assert_eq!(router.focused(), Some(path));
        let button = tree.get(submit).expect("same submit").accessibility().expect("button");
        assert_eq!(button.state.disabled, disabled);
    }
}

#[test]
fn host_export_does_not_persist_a_workspace_change() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let path = temp_preferences_path("workspace-focus-preferences");
    let mut host = AppUiHost::new_with_preferences_path(
        AppState::new(),
        AppUiPreferences {
            version: AppUiPreferences::default().version,
            theme_preference: ThemePreference::Dark,
            locale_preference: Default::default(),
            workspace_preset: WorkspacePreset::Editing,
            recent_projects: Vec::new(),
            installed_audio_plugins: Vec::new(),
            installed_openfx_bundles: Vec::new(),
            shortcut_overrides: Vec::new(),
            floating_tools: Vec::new(),
            named_workspaces: Default::default(),
            custom_workspace_layout: None,
            waveform_display: WaveformDisplay::BottomAligned,
            inspector_scale_linked: true,
            viewer_canvas_background: ViewerCanvasBackground::Checkerboard,
            video_scopes: Default::default(),
            audio_output_device: Default::default(),
            audio_output_layout: super::super::preferences_store::default_audio_output_layout(),
            reference_output: Default::default(),
            display_management: Default::default(),
        },
        path.clone(),
    );
    let pending = PendingUiActions::default();

    pending.push(crate::app_ui::panels::DetailPage::Overview.action());
    let commands = host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );

    assert_eq!(commands, AppUiShellCommands::default());
    assert_eq!(host.root().workspace_preset(), WorkspacePreset::Editing);
    assert_eq!(
        host.preferences().workspace_preset,
        WorkspacePreset::Editing
    );
    assert_eq!(
        load_app_ui_preferences_from(&path).workspace_preset,
        WorkspacePreset::Editing
    );

    std::fs::remove_file(path).ok();
}

#[test]
fn host_persists_workspace_changes_from_panel_focus_fallback() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let path = temp_preferences_path("workspace-focus-preferences");
    let mut host = AppUiHost::new_with_preferences_path(
        AppState::new(),
        AppUiPreferences {
            theme_preference: ThemePreference::Dark,
            workspace_preset: WorkspacePreset::Editing,
            ..AppUiPreferences::default()
        },
        path.clone(),
    );
    let pending = PendingUiActions::default();

    pending.push(Action::FocusPanel(PanelKind::Scopes));
    let commands = host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );

    assert_eq!(commands, AppUiShellCommands::default());
    assert_eq!(host.root().workspace_preset(), WorkspacePreset::Color);
    assert_eq!(host.preferences().workspace_preset, WorkspacePreset::Color);
    assert_eq!(
        load_app_ui_preferences_from(&path).workspace_preset,
        WorkspacePreset::Color
    );

    std::fs::remove_file(path).ok();
}

#[test]
fn host_reports_unknown_app_shell_actions_as_status_errors() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut host = AppUiHost::new(AppState::new());
    let pending = PendingUiActions::default();

    pending.push(Action::Custom {
        namespace: crate::app::ui_actions::APP_SHELL_NAMESPACE.into(),
        name: "missing_command".into(),
        payload: serde_json::Value::Null,
    });
    let commands = host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );

    assert_eq!(commands, AppUiShellCommands::default());
    assert!(
        host.app_state().status_hint().is_some_and(|(message, is_error)| {
            *is_error
                && crate::app_ui::localization::chinese_product_message(message)
                    .contains("missing_command")
        })
    );
}

#[test]
fn host_ignores_unavailable_editor_actions_before_dispatch() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut host = AppUiHost::new(AppState::new());
    let pending = PendingUiActions::default();

    pending.push(Action::ImportMedia(vec![PathBuf::from("E:/media/a.mov")]));
    pending.push(Action::Undo);
    let commands = host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );

    assert_eq!(commands, AppUiShellCommands::default());
    assert!(host.app_state().status_hint().is_none());
    assert!(!host.app_state().can_undo_action());
}

#[test]
fn host_ignores_unavailable_typed_timeline_actions_before_dispatch() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut host = AppUiHost::new(workspace_app_state());
    let could_undo_before = host.app_state().can_undo_action();
    let time_base = host.app_state().active_sequence().expect("sequence").time_base();
    let pending = PendingUiActions::default();

    pending.push(crate::app::ui_actions::timeline_move_clip_action(
        crate::app::ui_actions::TimelineMoveClipPayload {
            target_track_id: TrackId::new(),
            clip_id: ClipId::new(),
            position: FramePosition::new(12, time_base),
        },
    ));
    let commands = host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );

    assert_eq!(commands, AppUiShellCommands::default());
    assert!(host.app_state().status_hint().is_none());
    assert_eq!(host.app_state().can_undo_action(), could_undo_before);
}

#[test]
fn host_ignores_unavailable_app_shell_dialogs_before_platform_access() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut host = AppUiHost::new(AppState::new());
    let pending = PendingUiActions::default();
    let platform = CountingPlatform::default();

    pending.push(crate::app::ui_actions::app_shell_import_media_dialog_action());
    let commands =
        host.drain_pending_actions(&pending, Rect::new(0.0, 0.0, 1280.0, 720.0), &platform);

    assert_eq!(commands, AppUiShellCommands::default());
    assert_eq!(platform.open_file_dialog_calls.load(Ordering::Relaxed), 0);
    assert!(host.app_state().status_hint().is_none());
}

#[test]
fn host_import_media_dialog_places_selected_files_in_target_asset_folder() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let library_root = temp_asset_library_dir("asset-dialog-import-library");
    let media_root = temp_asset_library_dir("asset-dialog-import-media");
    std::fs::create_dir_all(&media_root).expect("media root");
    let media_path = media_root.join("dialog-tone.wav");
    write_minimal_wav(&media_path);
    let library = AssetLibrary::open(library_root.clone()).expect("open asset library");
    let folder_id = library.create_folder("Rushes", None).expect("create folder");
    let mut state = workspace_app_state();
    state.test_set_asset_library(Some(library));
    let mut host = AppUiHost::new(state);
    let pending = PendingUiActions::default();
    let platform = ProjectDialogPlatform {
        open_paths: Some(vec![media_path.clone()]),
        save_path: None,
    };

    pending.push(
        crate::app::ui_actions::app_shell_import_media_dialog_action_with_target(
            crate::app::ui_actions::ImportMediaDialogPayload { folder_id: Some(folder_id.clone()) },
        ),
    );
    let commands =
        host.drain_pending_actions(&pending, Rect::new(0.0, 0.0, 1280.0, 720.0), &platform);

    assert_eq!(commands, AppUiShellCommands::default());
    assert_eq!(host.app_state().pending_media_import_batches(), 1);
    assert!(
        host.app_state().status_hint().is_some_and(|(message, is_error)| !*is_error
            && crate::app_ui::localization::chinese_product_message(message).contains("正在导入"))
    );

    poll_host_background_tasks_until_imports_idle(&mut host);

    let assets = host
        .app_state()
        .asset_library()
        .expect("library")
        .list_assets()
        .expect("list assets");
    assert_eq!(assets.len(), 1);
    assert_eq!(assets[0].name, "dialog-tone.wav");
    assert_eq!(assets[0].folder_id.as_deref(), Some(folder_id.as_str()));
    assert!(
        host.app_state().status_hint().is_some_and(|(message, is_error)| !*is_error
            && message.id == "status-import-summary"
            && message.args.get("imported") == Some(&crate::app::AppMessageValue::Number(1)))
    );

    let _ = std::fs::remove_dir_all(library_root);
    let _ = std::fs::remove_dir_all(media_root);
}

#[derive(Clone, Default)]
struct HostRelinkMemoryProbe {
    critical: Arc<std::sync::atomic::AtomicBool>,
}

impl mondrian_platform::ProcessMemoryProbe for HostRelinkMemoryProbe {
    fn process_memory(
        &self,
        scope: mondrian_platform::ProcessMemoryScope,
    ) -> mondrian_platform::ProcessMemoryProbeResult {
        let backend = match scope {
            mondrian_platform::ProcessMemoryScope::CurrentProcess => {
                mondrian_platform::ProcessMemoryProbeBackend::WindowsCurrentProcessStatus
            }
            mondrian_platform::ProcessMemoryScope::ProductProcessTree => {
                mondrian_platform::ProcessMemoryProbeBackend::WindowsToolhelpProcessTree
            }
        };
        let bytes = 64 * 1024 * 1024;
        mondrian_platform::ProcessMemoryProbeResult::observed(
            scope, backend, 1, 1, bytes, bytes, bytes,
        )
    }
}

impl mondrian_platform::SystemMemoryProbe for HostRelinkMemoryProbe {
    fn current_system_memory(&self) -> mondrian_platform::SystemMemoryProbeResult {
        let critical = self.critical.load(Ordering::Acquire);
        mondrian_platform::SystemMemoryProbeResult::observed(
            mondrian_platform::SystemMemoryProbeBackend::WindowsGlobalMemoryStatus,
            16 * 1024 * 1024 * 1024,
            if critical {
                128 * 1024 * 1024
            } else {
                14 * 1024 * 1024 * 1024
            },
            if critical { 99 } else { 12 },
        )
    }
}

fn poll_host_until_relink_memory_pressure(
    host: &mut AppUiHost,
    expected: crate::app::execution_resource_coordination::ExecutionResourcePressure,
) {
    let bounds = Rect::new(0.0, 0.0, 1280.0, 720.0);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        host.poll_background_tasks(bounds);
        let state = host.app_state();
        let decision = state.execution_resource_decision();
        if decision.pressure == expected
                && decision.pressure_source
                    == crate::app::execution_resource_coordination::ExecutionResourcePressureSource::NativeMemory
            {
                let observation = decision.memory_observation.as_ref().expect("observed memory");
                assert!(observation.product_process_tree.is_complete_for(
                    mondrian_platform::ProcessMemoryScope::ProductProcessTree
                ));
                assert!(observation.system.available_physical_bytes.is_some());
                assert!(observation.system.error.is_none());
                return;
            }
        assert!(
            Instant::now() < deadline,
            "scripted pressure did not reach {expected:?}; decision={decision:?}"
        );
        drop(state);
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn host_background_poll_renews_consumed_still_on_pressure_change_and_recovery() {
    use crate::app::execution_resource_coordination::ExecutionResourcePressure;

    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let probe = HostRelinkMemoryProbe::default();
    let mut state = workspace_app_state_with_timed_solid();
    state.active_sequence_mut_uncommitted().expect("Sequence").video_tracks[0].clips[0]
        .is_disabled = false;
    state.test_start_execution_memory_probe(probe.clone()).expect("memory probe");
    state.seek(4).expect("bind still");
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        temp_preferences_path("still-pressure-recovery"),
    );
    poll_host_until_relink_memory_pressure(&mut host, ExecutionResourcePressure::Nominal);
    let before = host.app_state().playback_diagnostic_snapshot();
    let mut sizes = Vec::new();
    for (pressure, name) in [
        (ExecutionResourcePressure::Nominal, "original"),
        (ExecutionResourcePressure::Critical, "limited"),
        (ExecutionResourcePressure::Nominal, "recovered"),
    ] {
        probe.critical.store(
            pressure == ExecutionResourcePressure::Critical,
            Ordering::Release,
        );
        poll_host_until_relink_memory_pressure(&mut host, pressure);
        assert_eq!(
            host.viewer_gpu_preparation(Instant::now()),
            Some(ViewerGpuPreparation::Current)
        );
        let PreviewGpuFrameState::Ready(frame) = host.gpu_preview_frame_for_current_state() else {
            panic!("expected a renderable still at {pressure:?}");
        };
        sizes.push(frame.width);
        let presentation = ViewerExternalTexturePresentation::full_frame(frame.width, frame.height)
            .expect("presentation");
        assert!(matches!(
            host.set_external_viewer_frame(&frame, name, presentation),
            FramePresentationDisposition::Presented(_)
        ));
        host.poll_background_tasks(Rect::new(0.0, 0.0, 1280.0, 720.0));
        assert!(host.app_state().pending_playback_frame_demand_identity().is_none());
        assert_eq!(host.app_state().playback_diagnostic_snapshot(), before);
    }
    assert!(sizes[1] < sizes[0]);
    assert_eq!(sizes[2], sizes[0]);
}

#[test]
fn host_background_poll_commits_prepared_asset_relink() {
    assert_host_asset_relink_completion(false);
}

#[test]
fn host_background_poll_retains_asset_relink_until_native_pressure_recovers() {
    assert_host_asset_relink_completion(true);
}

fn assert_host_asset_relink_completion(hold_for_critical_pressure: bool) {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let library_root = temp_asset_library_dir("asset-relink-poll-library");
    let media_root = temp_asset_library_dir("asset-relink-poll-media");
    std::fs::create_dir_all(&media_root).expect("media root");
    let original_path = media_root.join("original.wav");
    let replacement_path = media_root.join("replacement.wav");
    write_minimal_wav(&original_path);
    write_minimal_wav(&replacement_path);
    let library = AssetLibrary::open(library_root.clone()).expect("open asset library");
    let memory_probe = HostRelinkMemoryProbe::default();
    let mut state = workspace_app_state();
    state
        .test_start_execution_memory_probe(memory_probe.clone())
        .expect("start memory input");
    state.test_set_asset_library(Some(library));
    state
        .start_media_import_batch(vec![original_path.clone()], None)
        .expect("admit original import");
    let preferences_path = temp_preferences_path("asset-relink-poll");
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        preferences_path.clone(),
    );
    poll_host_background_tasks_until_imports_idle(&mut host);
    poll_host_until_relink_memory_pressure(
        &mut host,
        crate::app::execution_resource_coordination::ExecutionResourcePressure::Nominal,
    );
    let asset_id = host
        .app_state()
        .asset_library()
        .expect("library")
        .list_assets()
        .expect("list assets")[0]
        .id;

    if hold_for_critical_pressure {
        memory_probe.critical.store(true, Ordering::Release);
        poll_host_until_relink_memory_pressure(
            &mut host,
            crate::app::execution_resource_coordination::ExecutionResourcePressure::Critical,
        );
        assert!(!host.app_state().media_asset_mutation_diagnostics().dispatch_enabled);
    }

    host.app_state
        .borrow_mut()
        .dispatch_action(crate::app::ui_actions::assets_relink_asset_action(
            crate::app::ui_actions::AssetsRelinkAssetPayload {
                asset_id,
                path: replacement_path.clone(),
            },
        ))
        .expect("admit relink");
    assert_eq!(
        host.app_state().media_asset_mutation_diagnostics().outstanding,
        1
    );

    let bounds = Rect::new(0.0, 0.0, 1280.0, 720.0);
    if hold_for_critical_pressure {
        assert_eq!(
            host.app_state().status_hint().map(|(message, _)| message.id),
            Some("status-relink-waiting")
        );
        let queued = host.app_state().media_asset_mutation_diagnostics();
        assert_eq!(queued.queued, 1);
        assert_eq!(queued.running, 0);
        assert_eq!(queued.outstanding, 1);
        assert_eq!(queued.transport_occupied, 1);
        assert!(queued.worker_available);
        assert!(!queued.worker_unexpectedly_exited);
        assert!(!queued.dispatch_enabled);
        assert!(queued.terminals.is_empty());
        host.poll_background_tasks(bounds);
        let retained = host.app_state().media_asset_mutation_diagnostics();
        assert_eq!(retained.generation, queued.generation);
        assert_eq!(retained.queued, 1);
        assert_eq!(retained.running, 0);
        assert_eq!(retained.outstanding, 1);
        assert_eq!(retained.transport_occupied, 1);
        assert_eq!(retained.completions, 0);
        assert!(retained.terminals.is_empty());
        let original = host
            .app_state()
            .asset_library()
            .expect("library")
            .get_asset(asset_id)
            .expect("query queued Asset")
            .expect("queued Asset");
        assert_eq!(
            original
                .file_path()
                .expect("original file path")
                .canonicalize()
                .expect("original path"),
            original_path.canonicalize().expect("canonical original path")
        );
        memory_probe.critical.store(false, Ordering::Release);
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut terminal_poll_requested_refresh = false;
    let mut reviewed = false;
    while host.app_state().media_asset_mutation_diagnostics().outstanding > 0 {
        let outcome = host.poll_background_tasks(bounds);
        if host.app_state().pending_relink_decision().is_some() {
            assert!(!reviewed);
            let original =
                host.app_state().asset_library().unwrap().get_asset(asset_id).unwrap().unwrap();
            assert_eq!(
                original.file_path().unwrap().canonicalize().unwrap(),
                original_path.canonicalize().unwrap()
            );
            let pending = PendingUiActions::default();
            pending.push(crate::app_ui::project_prompt::action(
                crate::app_ui::project_prompt::CONFIRM,
            ));
            host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
            reviewed = true;
        }
        if host.app_state().media_asset_mutation_diagnostics().outstanding == 0 {
            terminal_poll_requested_refresh = outcome.repaint_required;
            break;
        }
        assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for host Asset relink completion; mutation={:?}; resources={:?}; status={:?}",
                host.app_state().media_asset_mutation_diagnostics(),
                host.app_state().execution_resource_decision(),
                host.app_state().status_hint(),
            );
        std::thread::sleep(Duration::from_millis(10));
    }

    assert!(reviewed);
    assert!(terminal_poll_requested_refresh);
    assert_eq!(
        host.app_state().execution_resource_decision().pressure,
        crate::app::execution_resource_coordination::ExecutionResourcePressure::Nominal
    );
    let asset = host
        .app_state()
        .asset_library()
        .expect("library")
        .get_asset(asset_id)
        .expect("query asset")
        .expect("asset");
    let stored_path = asset.file_path().expect("file-backed Asset path");
    assert_eq!(
        stored_path.canonicalize().expect("canonical stored path"),
        replacement_path.canonicalize().expect("canonical replacement path")
    );
    let diagnostics = host.app_state().media_asset_mutation_diagnostics();
    assert_eq!(
        diagnostics.terminals.last().expect("terminal").evidence.disposition,
        mondrian_core::ExecutionTerminalDisposition::Completed
    );

    let _ = std::fs::remove_dir_all(library_root);
    let _ = std::fs::remove_dir_all(media_root);
    let _ = std::fs::remove_file(preferences_path);
}

#[test]
fn host_handles_asset_folder_navigation_as_shell_local_state() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let root = temp_asset_library_dir("asset-folder-navigation");
    let library = AssetLibrary::open(root.clone()).expect("open asset library");
    let folder_id = library.create_folder("Rushes", None).expect("create folder");
    let mut state = AppState::new();
    state.test_set_asset_library(Some(library));
    let mut host = AppUiHost::new(state);
    let pending = PendingUiActions::default();

    pending.push(crate::app::ui_actions::assets_open_folder_action(
        crate::app::ui_actions::AssetsOpenFolderPayload { folder_id: Some(folder_id.clone()) },
    ));
    let commands = host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );

    assert_eq!(commands, AppUiShellCommands::default());
    assert_eq!(host.root().asset_folder_id(), Some(folder_id.as_str()));
    assert!(host.app_state().status_hint().is_none());

    pending.push(crate::app::ui_actions::assets_open_folder_action(
        crate::app::ui_actions::AssetsOpenFolderPayload { folder_id: None },
    ));
    host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );

    assert_eq!(host.root().asset_folder_id(), None);
    assert!(host.app_state().status_hint().is_none());

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn host_refresh_preserves_valid_asset_folder_and_normalizes_deleted_folder() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let root = temp_asset_library_dir("asset-folder-refresh-normalize");
    let library = AssetLibrary::open(root.clone()).expect("open asset library");
    let folder_id = library.create_folder("Rushes", None).expect("create folder");
    let mut state = workspace_app_state();
    state.test_set_asset_library(Some(library));
    let mut host = AppUiHost::new(state);
    let bounds = Rect::new(0.0, 0.0, 1280.0, 720.0);

    host.root_mut().set_asset_folder_id(Some(folder_id.clone()));
    host.mark_dirty();
    host.refresh_if_dirty(bounds);
    assert_eq!(host.root().asset_folder_id(), Some(folder_id.as_str()));

    host.app_state()
        .asset_library()
        .expect("library")
        .delete_folder(&folder_id)
        .expect("delete folder");
    host.mark_dirty();
    host.refresh_if_dirty(bounds);

    assert_eq!(host.root().asset_folder_id(), None);

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn host_clears_deleted_asset_folder_selection_after_dispatch() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let root = temp_asset_library_dir("asset-folder-delete-normalize");
    let library = AssetLibrary::open(root.clone()).expect("open asset library");
    let folder_id = library.create_folder("Rushes", None).expect("create folder");
    let mut state = AppState::new();
    state.test_set_asset_library(Some(library));
    let mut host = AppUiHost::new(state);
    let pending = PendingUiActions::default();

    pending.push(crate::app::ui_actions::assets_open_folder_action(
        crate::app::ui_actions::AssetsOpenFolderPayload { folder_id: Some(folder_id.clone()) },
    ));
    host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );
    assert_eq!(host.root().asset_folder_id(), Some(folder_id.as_str()));

    pending.push(crate::app::ui_actions::assets_delete_folder_action(
        crate::app::ui_actions::AssetsDeleteFolderPayload { folder_id: folder_id.clone() },
    ));
    let commands = host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );

    assert_eq!(commands, AppUiShellCommands::default());
    assert_eq!(host.root().asset_folder_id(), None);
    assert!(
        host.app_state().status_hint().is_some_and(|(message, is_error)| !*is_error
            && crate::app_ui::localization::chinese_product_message(message).contains("Rushes"))
    );

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn host_ignores_disabled_editor_action_without_false_failure() {
    let _theme_guard = crate::app_ui::test_utils::theme_test_guard();
    let mut host = AppUiHost::new(AppState::new());
    let pending = PendingUiActions::default();

    pending.push(crate::app::ui_actions::assets_prepare_drag_action(
        crate::app::ui_actions::AssetsPrepareDragPayload { asset_id: AssetId::new() },
    ));
    let commands = host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );
    assert_eq!(commands, AppUiShellCommands::default());
    assert!(host.app_state().status_hint().is_none());

    assert!(
        host.model_refresh.get() == ModelRefresh::Clean,
        "failed editor actions should refresh the root immediately"
    );
}

fn inspection_host_fixture(
    name: &str,
) -> (
    AppUiHost,
    mondrian_core::AudioProcessingScopeId,
    mondrian_core::AudioProcessorInstanceId,
) {
    use mondrian_timeline::audio::{AudioProcessorInstance, BUILTIN_GAIN_DEFINITION_ID};
    let mut state = workspace_app_state();
    let sequence = state.active_sequence_mut_uncommitted().expect("Sequence");
    let track_id = sequence.audio_tracks[0].id;
    sequence
        .add_media_audio_clip(
            track_id,
            Clip::new(AssetId::new(), TimelineTime::ZERO, TimelineTime::ONE).expect("Clip"),
            mondrian_core::AudioSourceComponentId::primary(),
        )
        .expect("Scope occurrence");
    let clip = &mut sequence.audio_tracks[0].clips[0];
    let clip_id = clip.id;
    let edit = &mut clip.audio_components[0];
    edit.processing.scope_in = TimelineTime::new(5, 1).expect("Scope offset");
    let scope_id = edit.processing.scope_id;
    let mut processor = AudioProcessorInstance::built_in(BUILTIN_GAIN_DEFINITION_ID, 1);
    processor
        .parameters
        .get_mut(&mondrian_core::ParameterId::new_static(
            mondrian_timeline::audio::GAIN_DB_PARAMETER_ID,
        ))
        .expect("Gain parameter")
        .automation
        .as_mut()
        .expect("bound host curve")
        .default_value = -18.4;
    let processor_id = processor.id;
    sequence
        .audio_program
        .processing_scopes
        .iter_mut()
        .find(|scope| scope.id == scope_id)
        .expect("Scope")
        .processors
        .processors
        .push(processor);
    state.selection.selected_clips =
        vec![crate::app::SelectedClipRef { track_id, clip_id, is_video_track: false }];
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences {
            locale_preference: crate::app_ui::localization::AppUiLocalePreference::ZhCn,
            ..AppUiPreferences::default()
        },
        temp_preferences_path(name),
    );
    host.preview_service.shutdown();
    host.preview_service = Box::new(WindowPreviewAdapter::new_without_workers_for_test());
    (host, scope_id, processor_id)
}

fn inspection_control(
    widget: &dyn Widget,
    in_inspector: bool,
    role: mondrian_ui_core::AccessibilityRole,
    name: Option<&str>,
) -> Option<mondrian_ui_core::WidgetId> {
    let in_inspector = in_inspector || widget.panel_kind() == Some(PanelKind::Inspector);
    if in_inspector && widget.can_focus() && widget.accessibility().is_some_and(|node| {
            node.role == role && match name {
                Some(name) => node.name.as_deref() == Some(name),
                None => matches!(node.value, Some(mondrian_ui_core::AccessibilityValue::Number { value, .. }) if value.to_bits() == (-18.4_f64).to_bits()),
            }
        }) { return Some(widget.id()); }
    (0..widget.child_count()).find_map(|index| {
        widget
            .child(index)
            .and_then(|child| inspection_control(child, in_inspector, role, name))
    })
}

fn inspection_focus_by_tab(
    host: &mut AppUiHost,
    router: &mut mondrian_ui_events::EventRouter,
    target: mondrian_ui_core::WidgetId,
    pending: &PendingUiActions,
) {
    use mondrian_ui_core::tree::WidgetTreeView;
    for _ in 0..256 {
        if router.focused() == Some(target) {
            return;
        }
        router.route(
            UiEvent::KeyDown {
                key: mondrian_ui_core::KeyCode::Tab,
                modifiers: Modifiers::none(),
            },
            &mut WidgetTreeView::new(host.active_root_mut()),
            &|action| pending.push(action),
        );
    }
    panic!("actual dock Tab traversal did not reach the fixture control");
}

fn inspection_scope_gain(
    state: &AppState,
    scope_id: mondrian_core::AudioProcessingScopeId,
    processor_id: mondrian_core::AudioProcessorInstanceId,
) -> f64 {
    state
        .active_sequence()
        .expect("Sequence")
        .audio_program
        .processing_scopes
        .iter()
        .find(|scope| scope.id == scope_id)
        .expect("Scope")
        .processors
        .processors
        .iter()
        .find(|processor| processor.id == processor_id)
        .expect("Gain processor")
        .parameters
        [&mondrian_core::ParameterId::new_static(mondrian_timeline::audio::GAIN_DB_PARAMETER_ID)]
        .automation
        .as_ref()
        .expect("bound host curve")
        .default_value
}

#[test]
fn scope_rack_slider_continuous_keyboard_nudges_survive_real_host_refresh_and_undo() {
    use mondrian_ui_core::tree::WidgetTreeView;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 1600.0);
    let (mut host, scope_id, processor_id) = inspection_host_fixture("scope-keyboard-slider");
    TreeWalker::layout(host.active_root_mut(), bounds);
    let slider_id = inspection_control(
        host.active_root(),
        false,
        mondrian_ui_core::AccessibilityRole::Slider,
        None,
    )
    .expect("actual Scope Gain slider");
    let pending = PendingUiActions::default();
    let mut router = mondrian_ui_events::EventRouter::new(host.active_root().id());
    inspection_focus_by_tab(&mut host, &mut router, slider_id, &pending);
    let original = host.app_state().active_sequence().expect("original").clone();
    let original_gain = inspection_scope_gain(&host.app_state(), scope_id, processor_id);
    let mut snapshots = Vec::new();
    let mut last_gain = original_gain;
    for nudge in 0..2 {
        router.route(
            UiEvent::KeyDown {
                key: mondrian_ui_core::KeyCode::Left,
                modifiers: Modifiers::none(),
            },
            &mut WidgetTreeView::new(host.active_root_mut()),
            &|action| pending.push(action),
        );
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        let gain = inspection_scope_gain(&host.app_state(), scope_id, processor_id);
        assert!(gain < last_gain, "nudge {nudge}: each consecutive keyboard nudge must reach the same canonical Scope parameter after actual Host refresh; before={last_gain}, after={gain}, router_focus={:?}", router.focused());
        last_gain = gain;
        snapshots.push(host.app_state().active_sequence().expect("nudge").clone());
    }
    assert!(host.app_state.borrow_mut().undo_timeline().expect("Undo second nudge"));
    assert!(host
        .app_state()
        .active_sequence()
        .expect("Undo second")
        .author_state_eq_ignoring_revision(&snapshots[0]));
    assert!(host.app_state.borrow_mut().undo_timeline().expect("Undo first nudge"));
    assert!(host
        .app_state()
        .active_sequence()
        .expect("Undo first")
        .author_state_eq_ignoring_revision(&original));
    assert!(host.app_state.borrow_mut().redo_timeline().expect("Redo first"));
    assert!(host.app_state.borrow_mut().redo_timeline().expect("Redo second"));
    assert!(host
        .app_state()
        .active_sequence()
        .expect("Redo both")
        .author_state_eq_ignoring_revision(&snapshots[1]));
}

#[test]
fn scope_rack_bypass_continuous_keyboard_toggles_survive_real_host_refresh() {
    use mondrian_ui_core::tree::WidgetTreeView;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 1600.0);
    let (mut host, scope_id, processor_id) = inspection_host_fixture("scope-keyboard-bypass");
    TreeWalker::layout(host.active_root_mut(), bounds);
    let localizer =
        Localizer::new(crate::app_ui::localization::AppUiLocale::ZhCn).expect("catalog");
    let checkbox_id = inspection_control(
        host.active_root(),
        false,
        mondrian_ui_core::AccessibilityRole::Checkbox,
        Some(&localizer.text("audio-rack-bypass")),
    )
    .expect("actual bypass checkbox");
    let pending = PendingUiActions::default();
    let mut router = mondrian_ui_events::EventRouter::new(host.active_root().id());
    inspection_focus_by_tab(&mut host, &mut router, checkbox_id, &pending);
    let original = host.app_state().active_sequence().expect("original").clone();
    for expected in [true, false] {
        router.route(
            UiEvent::KeyDown {
                key: mondrian_ui_core::KeyCode::Space,
                modifiers: Modifiers::none(),
            },
            &mut WidgetTreeView::new(host.active_root_mut()),
            &|action| pending.push(action),
        );
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        let state = host.app_state();
        let processor = state
            .active_sequence()
            .expect("Sequence")
            .audio_program
            .processing_scopes
            .iter()
            .find(|scope| scope.id == scope_id)
            .expect("Scope")
            .processors
            .processors
            .iter()
            .find(|processor| processor.id == processor_id)
            .expect("processor");
        assert_eq!(
            processor.bypassed, expected,
            "each keyboard activation must reach the same actual bypass control after refresh"
        );
        drop(state);
        router.route(
            UiEvent::KeyUp {
                key: mondrian_ui_core::KeyCode::Space,
                modifiers: Modifiers::none(),
            },
            &mut WidgetTreeView::new(host.active_root_mut()),
            &|action| pending.push(action),
        );
    }
    assert!(host.app_state.borrow_mut().undo_timeline().expect("Undo second bypass"));
    assert!(host.app_state.borrow_mut().undo_timeline().expect("Undo first bypass"));
    assert!(host
        .app_state()
        .active_sequence()
        .expect("Undo bypass")
        .author_state_eq_ignoring_revision(&original));
}

#[test]
fn scope_rack_add_dropdown_keyboard_reopens_after_real_author_commit() {
    use mondrian_ui_core::tree::WidgetTreeView;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 1600.0);
    let (mut host, scope_id, _) = inspection_host_fixture("scope-keyboard-dropdown");
    TreeWalker::layout(host.active_root_mut(), bounds);
    let localizer =
        Localizer::new(crate::app_ui::localization::AppUiLocale::ZhCn).expect("catalog");
    let dropdown_id = inspection_control(
        host.active_root(),
        false,
        mondrian_ui_core::AccessibilityRole::Menu,
        Some(&localizer.text("audio-rack-add-processor")),
    )
    .expect("actual Scope add Dropdown");
    let pending = PendingUiActions::default();
    let mut router = mondrian_ui_events::EventRouter::new(host.active_root().id());
    inspection_focus_by_tab(&mut host, &mut router, dropdown_id, &pending);
    let original = host.app_state().active_sequence().expect("original").clone();
    for key in [
        mondrian_ui_core::KeyCode::Enter,
        mondrian_ui_core::KeyCode::Home,
        mondrian_ui_core::KeyCode::Enter,
    ] {
        router.route(
            UiEvent::KeyDown { key, modifiers: Modifiers::none() },
            &mut WidgetTreeView::new(host.active_root_mut()),
            &|action| pending.push(action),
        );
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    }
    assert_eq!(
        host.app_state()
            .active_sequence()
            .expect("Sequence")
            .audio_program
            .processing_scopes
            .iter()
            .find(|scope| scope.id == scope_id)
            .expect("Scope")
            .processors
            .processors
            .len(),
        2,
        "actual dropdown command inserts exactly one processor"
    );
    router.route(
        UiEvent::KeyDown {
            key: mondrian_ui_core::KeyCode::Enter,
            modifiers: Modifiers::none(),
        },
        &mut WidgetTreeView::new(host.active_root_mut()),
        &|action| pending.push(action),
    );
    assert!(widget_tree_has_transient_interaction(host.active_root()), "Enter reopens the same semantic add control after the author commit rebuilt actual dock contents");
    router.route(
        UiEvent::KeyDown {
            key: mondrian_ui_core::KeyCode::Escape,
            modifiers: Modifiers::none(),
        },
        &mut WidgetTreeView::new(host.active_root_mut()),
        &|action| pending.push(action),
    );
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert!(host.app_state.borrow_mut().undo_timeline().expect("Undo single insertion"));
    assert!(host
        .app_state()
        .active_sequence()
        .expect("Undo insertion")
        .author_state_eq_ignoring_revision(&original));
}

fn inspection_native_host_fixture(
    name: &str,
) -> (
    Box<AppUiHost>,
    crate::app::product_action::AudioProcessorInputQueryPayload,
    Arc<AtomicUsize>,
    std::sync::mpsc::Receiver<()>,
    std::sync::mpsc::SyncSender<()>,
) {
    let (mut state, queries, calls, started, release) =
        crate::app::audio_input_observation::tests::observed_native_scope_fixture();
    let query = queries[0];
    // The shared fixture has already inspected one native metadata snapshot.
    // Cancel its transient cache through the product action before testing a fresh query.
    let mut cancel = query;
    cancel.operation = crate::app::product_action::AudioProcessorInputQueryOperation::Cancel;
    state
        .dispatch_action(
            ProductAction::Audio(AudioProductAction::QueryProcessorInputs(cancel))
                .into_external_action(),
        )
        .expect("clear setup observation");
    let mondrian_audio::AudioProcessorInputInspectionTarget::ProcessingScope {
        scope_id,
        occurrence,
    } = query.target
    else {
        panic!("native Scope fixture");
    };
    state
        .active_sequence_mut_uncommitted()
        .expect("Sequence")
        .audio_program
        .processing_scopes
        .iter_mut()
        .find(|scope| scope.id == scope_id)
        .expect("Scope")
        .processors
        .processors
        .iter_mut()
        .find(|processor| processor.id == query.processor_id)
        .expect("processor")
        .parameters
        .get_mut(&mondrian_core::ParameterId::new_static(
            mondrian_timeline::audio::GAIN_DB_PARAMETER_ID,
        ))
        .expect("Gain parameter")
        .automation
        .as_mut()
        .expect("bound host curve")
        .default_value = -18.4;
    state.selection.selected_clips = vec![crate::app::SelectedClipRef {
        track_id: occurrence.track_id,
        clip_id: occurrence.clip_id,
        is_video_track: false,
    }];
    let mut host = Box::new(AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences {
            locale_preference: crate::app_ui::localization::AppUiLocalePreference::ZhCn,
            ..AppUiPreferences::default()
        },
        temp_preferences_path(name),
    ));
    host.preview_service.shutdown();
    host.preview_service = Box::new(WindowPreviewAdapter::new_without_workers_for_test());
    (host, query, calls, started, release)
}

#[test]
fn scope_rack_keyboard_focus_cannot_outlive_deleted_locked_rebound_occurrence_or_session_owner() {
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 1600.0);
    for boundary in 0..5 {
        let (mut host, query, _, _, _) =
            inspection_native_host_fixture("scope-focus-owner-refusal");
        let mondrian_audio::AudioProcessorInputInspectionTarget::ProcessingScope {
            scope_id,
            occurrence,
        } = query.target
        else {
            panic!("Scope");
        };
        TreeWalker::layout(host.active_root_mut(), bounds);
        let slider_id = inspection_control(
            host.active_root(),
            false,
            mondrian_ui_core::AccessibilityRole::Slider,
            None,
        )
        .expect("Scope Gain Slider");
        let pending = PendingUiActions::default();
        let mut router = mondrian_ui_events::EventRouter::new(host.active_root().id());
        inspection_focus_by_tab(&mut host, &mut router, slider_id, &pending);
        router.route(
            UiEvent::KeyDown {
                key: mondrian_ui_core::KeyCode::Left,
                modifiers: Modifiers::none(),
            },
            &mut WidgetTreeView::new(host.active_root_mut()),
            &|action| pending.push(action),
        );
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        match boundary {
            0 => host
                .app_state
                .borrow_mut()
                .dispatch_action(crate::app::ui_actions::audio_processor_rack_edit_action(
                    mondrian_timeline::AudioProcessorRackEditRequest {
                        address: mondrian_timeline::AudioProcessorRackAddress::ProcessingScope {
                            scope_id,
                        },
                        edit: mondrian_timeline::AudioProcessorRackEdit::Remove {
                            processor_id: query.processor_id,
                        },
                    },
                ))
                .expect("Delete exact processor"),
            1 => host
                .app_state
                .borrow_mut()
                .dispatch_action(crate::app::ui_actions::track_set_author_control_action(
                    crate::app::product_action::TrackSetAuthorControlPayload {
                        track_id: occurrence.track_id,
                        control: crate::app::product_action::TrackAuthorControl::Lock,
                        enabled: true,
                    },
                ))
                .expect("Lock owning track"),
            2 => {
                // Changed-binding ownership fixture; product Rebind still requires its native probe.
                let mut state = host.app_state.borrow_mut();
                let processor = state
                    .active_sequence_mut_uncommitted()
                    .expect("Sequence")
                    .audio_program
                    .processing_scopes
                    .iter_mut()
                    .find(|scope| scope.id == scope_id)
                    .expect("Scope")
                    .processors
                    .processors
                    .iter_mut()
                    .find(|processor| processor.id == query.processor_id)
                    .expect("processor");
                let mondrian_timeline::audio::AudioProcessorDefinitionRef::Clap {
                    binary_sha256,
                    ..
                } = &mut processor.definition
                else {
                    panic!("CLAP fixture");
                };
                *binary_sha256 = Some([8; 32]);
            }
            3 => {
                let mut state = host.app_state.borrow_mut();
                let next = state.active_sequence().expect("Sequence").audio_tracks[0]
                    .clips
                    .iter()
                    .find(|clip| clip.id != occurrence.clip_id)
                    .expect("other materialization")
                    .id;
                state.selection.selected_clips = vec![crate::app::SelectedClipRef {
                    track_id: occurrence.track_id,
                    clip_id: next,
                    is_video_track: false,
                }];
            }
            4 => {
                let mut state = host.app_state.borrow_mut();
                let same_ids = state.active_sequence().expect("Sequence").clone();
                state.test_set_sequence(None);
                state.test_set_sequence(Some(same_ids));
            }
            _ => unreachable!(),
        }
        host.mark_dirty();
        host.refresh_if_dirty(bounds);
        assert!(
            WidgetTreeView::new(host.active_root_mut()).get(slider_id).is_none(),
            "boundary {boundary}: invalid old author control identity must disappear"
        );
        let before = host.app_state().active_sequence().expect("new owner").clone();
        let history = host.app_state().authoring_history().expect("history").diagnostics();
        router.route(
            UiEvent::KeyDown {
                key: mondrian_ui_core::KeyCode::Left,
                modifiers: Modifiers::none(),
            },
            &mut WidgetTreeView::new(host.active_root_mut()),
            &|action| pending.push(action),
        );
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        assert!(
            host.app_state()
                .active_sequence()
                .expect("after late key")
                .author_state_eq_ignoring_revision(&before),
            "boundary {boundary}: late key must not edit old or replacement author content"
        );
        assert_eq!(
            host.app_state().authoring_history().expect("history").diagnostics(),
            history
        );
    }
}

#[test]
fn scope_rack_slider_keyboard_owner_survives_locale_refresh_without_author_side_effects() {
    use mondrian_ui_core::tree::WidgetTreeView;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 1600.0);
    let (mut host, scope_id, processor_id) = inspection_host_fixture("scope-focus-locale");
    TreeWalker::layout(host.active_root_mut(), bounds);
    let slider_id = inspection_control(
        host.active_root(),
        false,
        mondrian_ui_core::AccessibilityRole::Slider,
        None,
    )
    .expect("Scope Gain");
    let pending = PendingUiActions::default();
    let mut router = mondrian_ui_events::EventRouter::new(host.active_root().id());
    inspection_focus_by_tab(&mut host, &mut router, slider_id, &pending);
    router.route(
        UiEvent::KeyDown {
            key: mondrian_ui_core::KeyCode::Left,
            modifiers: Modifiers::none(),
        },
        &mut WidgetTreeView::new(host.active_root_mut()),
        &|action| pending.push(action),
    );
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    for (preference, locale) in [
        (
            crate::app_ui::localization::AppUiLocalePreference::EnUs,
            crate::app_ui::localization::AppUiLocale::EnUs,
        ),
        (
            crate::app_ui::localization::AppUiLocalePreference::Pseudo,
            crate::app_ui::localization::AppUiLocale::Pseudo,
        ),
        (
            crate::app_ui::localization::AppUiLocalePreference::ZhCn,
            crate::app_ui::localization::AppUiLocale::ZhCn,
        ),
    ] {
        let before = host.app_state().active_sequence().expect("before locale").clone();
        let history = host.app_state().authoring_history().expect("history").diagnostics();
        let last_gain = inspection_scope_gain(&host.app_state(), scope_id, processor_id);
        pending
            .push(crate::app::ui_actions::app_shell_preferences_locale_changed_action(preference));
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        assert!(host
            .app_state()
            .active_sequence()
            .expect("after locale")
            .author_state_eq_ignoring_revision(&before));
        assert_eq!(
            host.app_state().authoring_history().expect("history").diagnostics(),
            history
        );
        let localized = Localizer::new(locale).expect("catalog").text("audio-rack-bypass");
        assert!(
            inspection_control(
                host.active_root(),
                false,
                mondrian_ui_core::AccessibilityRole::Checkbox,
                Some(&localized)
            )
            .is_some(),
            "locale changes must reach fresh actual panel labels"
        );
        router.route(
            UiEvent::KeyDown {
                key: mondrian_ui_core::KeyCode::Left,
                modifiers: Modifiers::none(),
            },
            &mut WidgetTreeView::new(host.active_root_mut()),
            &|action| pending.push(action),
        );
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        assert!(
            inspection_scope_gain(&host.app_state(), scope_id, processor_id) < last_gain,
            "same actual Scope parameter accepts continued keyboard editing after locale refresh"
        );
        assert!(host
            .app_state
            .borrow_mut()
            .undo_timeline()
            .expect("Undo locale-following nudge"));
        assert!(host
            .app_state()
            .active_sequence()
            .expect("Undo nudge")
            .author_state_eq_ignoring_revision(&before));
    }
    std::fs::remove_file(&host.preferences_path).ok();
}

#[test]
fn scope_rack_duplicate_projection_keys_refuse_ambiguous_keyboard_retargeting() {
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 1600.0);
    let (mut host, _, _) = inspection_host_fixture("scope-focus-duplicate");
    TreeWalker::layout(host.active_root_mut(), bounds);
    let slider_id = inspection_control(
        host.active_root(),
        false,
        mondrian_ui_core::AccessibilityRole::Slider,
        None,
    )
    .expect("Scope Gain");
    let pending = PendingUiActions::default();
    let mut router = mondrian_ui_events::EventRouter::new(host.active_root().id());
    inspection_focus_by_tab(&mut host, &mut router, slider_id, &pending);
    router.route(
        UiEvent::KeyDown {
            key: mondrian_ui_core::KeyCode::Left,
            modifiers: Modifiers::none(),
        },
        &mut WidgetTreeView::new(host.active_root_mut()),
        &|action| pending.push(action),
    );
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    let mut models = crate::app_ui::panels::AppUiPanelModels::from_app_state(&host.app_state());
    let same_rack = models.inspector.audio_processor_racks[0].clone();
    models.inspector.audio_processor_racks.push(same_rack);
    host.root.set_models(models);
    TreeWalker::layout(host.active_root_mut(), bounds);
    assert!(
        WidgetTreeView::new(host.active_root_mut()).get(slider_id).is_none(),
        "two actual projected controls cannot both inherit one formerly unique input identity"
    );
    let before = host.app_state().active_sequence().expect("before late key").clone();
    let history = host.app_state().authoring_history().expect("history").diagnostics();
    router.route(
        UiEvent::KeyDown {
            key: mondrian_ui_core::KeyCode::Left,
            modifiers: Modifiers::none(),
        },
        &mut WidgetTreeView::new(host.active_root_mut()),
        &|action| pending.push(action),
    );
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert!(host
        .app_state()
        .active_sequence()
        .expect("after late key")
        .author_state_eq_ignoring_revision(&before));
    assert_eq!(
        host.app_state().authoring_history().expect("history").diagnostics(),
        history
    );
}

#[test]
fn scope_rack_modal_keyboard_scope_restores_only_a_live_enabled_author_owner() {
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 1600.0);
    for lock_during_modal in [false, true] {
        let (mut host, scope_id, processor_id) = inspection_host_fixture("scope-focus-modal");
        TreeWalker::layout(host.active_root_mut(), bounds);
        let slider_id = inspection_control(
            host.active_root(),
            false,
            mondrian_ui_core::AccessibilityRole::Slider,
            None,
        )
        .expect("Scope Gain");
        let pending = PendingUiActions::default();
        let mut router = mondrian_ui_events::EventRouter::new(host.active_root().id());
        inspection_focus_by_tab(&mut host, &mut router, slider_id, &pending);
        router.route(
            UiEvent::KeyDown {
                key: mondrian_ui_core::KeyCode::Left,
                modifiers: Modifiers::none(),
            },
            &mut WidgetTreeView::new(host.active_root_mut()),
            &|action| pending.push(action),
        );
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        let gain_before_modal = inspection_scope_gain(&host.app_state(), scope_id, processor_id);
        pending.push(crate::app::ui_actions::app_shell_preferences_action());
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        let scope = host.active_root().keyboard_focus_scope().expect("actual modal scope");
        let before_modal_keys = host.app_state().active_sequence().expect("modal snapshot").clone();
        for modifiers in [Modifiers::none(), Modifiers::shift(), Modifiers::none()] {
            router.route(
                UiEvent::KeyDown { key: mondrian_ui_core::KeyCode::Tab, modifiers },
                &mut WidgetTreeView::new(host.active_root_mut()),
                &|action| pending.push(action),
            );
            let tree = WidgetTreeView::new(host.active_root_mut());
            let mut focused = router.focused().expect("modal owns keyboard focus");
            while focused != scope {
                focused = tree.parent_id(focused).expect("focus must be a descendant of the modal");
            }
        }
        router.route(
            UiEvent::KeyDown {
                key: mondrian_ui_core::KeyCode::Left,
                modifiers: Modifiers::none(),
            },
            &mut WidgetTreeView::new(host.active_root_mut()),
            &|action| pending.push(action),
        );
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        assert!(host
            .app_state()
            .active_sequence()
            .expect("modal key")
            .author_state_eq_ignoring_revision(&before_modal_keys));
        if lock_during_modal {
            let track_id = host.app_state().active_sequence().expect("Sequence").audio_tracks[0].id;
            host.app_state
                .borrow_mut()
                .dispatch_action(crate::app::ui_actions::track_set_author_control_action(
                    crate::app::product_action::TrackSetAuthorControlPayload {
                        track_id,
                        control: crate::app::product_action::TrackAuthorControl::Lock,
                        enabled: true,
                    },
                ))
                .expect("external owner lock during modal");
        }
        pending.push(crate::app::ui_actions::app_shell_close_modal_action());
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        let after_close = host.app_state().active_sequence().expect("closed modal").clone();
        let history = host.app_state().authoring_history().expect("history").diagnostics();
        router.route(
            UiEvent::KeyDown {
                key: mondrian_ui_core::KeyCode::Left,
                modifiers: Modifiers::none(),
            },
            &mut WidgetTreeView::new(host.active_root_mut()),
            &|action| pending.push(action),
        );
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        if lock_during_modal {
            assert!(host
                .app_state()
                .active_sequence()
                .expect("locked after close")
                .author_state_eq_ignoring_revision(&after_close));
            assert_eq!(
                host.app_state().authoring_history().expect("history").diagnostics(),
                history
            );
        } else {
            assert!(
                inspection_scope_gain(&host.app_state(), scope_id, processor_id)
                    < gain_before_modal,
                "closing a modal restores continued editing only to the same live author control"
            );
        }
    }
}

#[test]
fn scope_rack_slider_focus_survives_current_native_input_metadata_publication() {
    use mondrian_ui_core::tree::WidgetTreeView;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 1600.0);
    let (mut host, query, calls, started, release) =
        inspection_native_host_fixture("scope-focus-metadata");
    let baseline_prepares = calls.load(Ordering::SeqCst);
    let mondrian_audio::AudioProcessorInputInspectionTarget::ProcessingScope { scope_id, .. } =
        query.target
    else {
        panic!("Scope");
    };
    TreeWalker::layout(host.active_root_mut(), bounds);
    let slider_id = inspection_control(
        host.active_root(),
        false,
        mondrian_ui_core::AccessibilityRole::Slider,
        None,
    )
    .expect("Scope Gain");
    let pending = PendingUiActions::default();
    let mut router = mondrian_ui_events::EventRouter::new(host.active_root().id());
    inspection_focus_by_tab(&mut host, &mut router, slider_id, &pending);
    router.route(
        UiEvent::KeyDown {
            key: mondrian_ui_core::KeyCode::Left,
            modifiers: Modifiers::none(),
        },
        &mut WidgetTreeView::new(host.active_root_mut()),
        &|action| pending.push(action),
    );
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    let before_query = host.app_state().active_sequence().expect("before query").clone();
    let history = host.app_state().authoring_history().expect("history").diagnostics();
    let gain = inspection_scope_gain(&host.app_state(), scope_id, query.processor_id);
    pending.push(
        ProductAction::Audio(AudioProductAction::QueryProcessorInputs(query))
            .into_external_action(),
    );
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    started.recv_timeout(Duration::from_secs(5)).expect("metadata query starts");
    release.send(()).expect("release metadata query");
    crate::app::audio_input_observation::tests::finish(&mut host.app_state.borrow_mut());
    host.mark_dirty();
    host.refresh_if_dirty(bounds);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        baseline_prepares + 1,
        "one metadata preparation; refreshing controls never re-probes"
    );
    assert!(host
        .app_state()
        .active_sequence()
        .expect("after query")
        .author_state_eq_ignoring_revision(&before_query));
    assert_eq!(
        host.app_state().authoring_history().expect("history").diagnostics(),
        history
    );
    let add_source = Localizer::new(crate::app_ui::localization::AppUiLocale::ZhCn)
        .expect("catalog")
        .text("audio-sidechain-add-source");
    assert!(
        inspection_control(
            host.active_root(),
            false,
            mondrian_ui_core::AccessibilityRole::Menu,
            Some(&add_source)
        )
        .is_some(),
        "current native metadata reaches actual newly built input menus"
    );
    router.route(
        UiEvent::KeyDown {
            key: mondrian_ui_core::KeyCode::Left,
            modifiers: Modifiers::none(),
        },
        &mut WidgetTreeView::new(host.active_root_mut()),
        &|action| pending.push(action),
    );
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert!(
        inspection_scope_gain(&host.app_state(), scope_id, query.processor_id) < gain,
        "same canonical parameter keeps its keyboard owner across metadata row insertion"
    );
}

#[test]
fn scope_rack_native_query_button_keyboard_can_cancel_and_requery_after_model_refresh() {
    use mondrian_ui_core::tree::WidgetTreeView;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 1600.0);
    let (mut host, query, calls, started, release) =
        inspection_native_host_fixture("scope-focus-query-button");
    let baseline_prepares = calls.load(Ordering::SeqCst);
    TreeWalker::layout(host.active_root_mut(), bounds);
    let query_name = Localizer::new(crate::app_ui::localization::AppUiLocale::ZhCn)
        .expect("catalog")
        .text("audio-input-query");
    let button_id = inspection_control(
        host.active_root(),
        false,
        mondrian_ui_core::AccessibilityRole::Button,
        Some(&query_name),
    )
    .expect("actual native Query Button");
    let pending = PendingUiActions::default();
    let mut router = mondrian_ui_events::EventRouter::new(host.active_root().id());
    inspection_focus_by_tab(&mut host, &mut router, button_id, &pending);
    let before = host.app_state().active_sequence().expect("before query").clone();
    let history = host.app_state().authoring_history().expect("history").diagnostics();
    for activation in 0..2 {
        router.route(
            UiEvent::KeyDown {
                key: mondrian_ui_core::KeyCode::Enter,
                modifiers: Modifiers::none(),
            },
            &mut WidgetTreeView::new(host.active_root_mut()),
            &|action| pending.push(action),
        );
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        if activation == 0 {
            started.recv_timeout(Duration::from_secs(5)).expect("query starts");
        }
        router.route(
            UiEvent::KeyUp {
                key: mondrian_ui_core::KeyCode::Enter,
                modifiers: Modifiers::none(),
            },
            &mut WidgetTreeView::new(host.active_root_mut()),
            &|action| pending.push(action),
        );
    }
    assert!(
        matches!(
            host.app_state().audio_processor_input_observation(query),
            crate::app::audio_input_observation::AudioInputObservation::Unknown
        ),
        "second actual keyboard activation cancels the still-owned pending observation"
    );
    release.send(()).expect("release canceled worker");
    crate::app::audio_input_observation::tests::finish(&mut host.app_state.borrow_mut());
    host.mark_dirty();
    host.refresh_if_dirty(bounds);
    router.route(
        UiEvent::KeyDown {
            key: mondrian_ui_core::KeyCode::Enter,
            modifiers: Modifiers::none(),
        },
        &mut WidgetTreeView::new(host.active_root_mut()),
        &|action| pending.push(action),
    );
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    started.recv_timeout(Duration::from_secs(5)).expect("new actual query starts");
    release.send(()).expect("release requery worker");
    crate::app::audio_input_observation::tests::finish(&mut host.app_state.borrow_mut());
    host.mark_dirty();
    host.refresh_if_dirty(bounds);
    assert!(
        matches!(
            host.app_state().audio_processor_input_observation(query),
            crate::app::audio_input_observation::AudioInputObservation::Ready(_)
        ),
        "requery publishes actual current metadata"
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        baseline_prepares + 2,
        "only Query and Requery prepare metadata; Cancel does not"
    );
    assert!(host
        .app_state()
        .active_sequence()
        .expect("query is read only")
        .author_state_eq_ignoring_revision(&before));
    assert_eq!(
        host.app_state().authoring_history().expect("history").diagnostics(),
        history
    );
}

fn inspection_keyboard_key(
    host: &mut AppUiHost,
    router: &mut mondrian_ui_events::EventRouter,
    pending: &PendingUiActions,
    bounds: Rect,
    key: mondrian_ui_core::KeyCode,
) {
    use mondrian_ui_core::tree::WidgetTreeView;
    router.route(
        UiEvent::KeyDown { key, modifiers: Modifiers::none() },
        &mut WidgetTreeView::new(host.active_root_mut()),
        &|action| pending.push(action),
    );
    router.route(
        UiEvent::KeyUp { key, modifiers: Modifiers::none() },
        &mut WidgetTreeView::new(host.active_root_mut()),
        &|action| pending.push(action),
    );
    host.drain_pending_actions(pending, bounds, &NoopPlatformService);
}

fn inspection_numeric_value_control(
    widget: &dyn Widget,
    in_inspector: bool,
    value: f64,
) -> Option<mondrian_ui_core::WidgetId> {
    let in_inspector = in_inspector || widget.panel_kind() == Some(PanelKind::Inspector);
    if in_inspector && widget.can_focus() && widget.accessibility().is_some_and(|node| node.role == mondrian_ui_core::AccessibilityRole::Slider && matches!(node.value, Some(mondrian_ui_core::AccessibilityValue::Number { value: current, .. }) if current.to_bits() == value.to_bits())) { return Some(widget.id()); }
    (0..widget.child_count()).find_map(|index| {
        widget
            .child(index)
            .and_then(|child| inspection_numeric_value_control(child, in_inspector, value))
    })
}

fn inspection_sidechain_host_fixture(
    name: &str,
) -> (
    Box<AppUiHost>,
    crate::app::product_action::AudioProcessorInputQueryPayload,
    mondrian_core::AudioRouteId,
) {
    let bounds = Rect::new(0.0, 0.0, 1280.0, 1800.0);
    let (mut host, query, _, started, release) = inspection_native_host_fixture(name);
    let pending = PendingUiActions::default();
    pending.push(
        ProductAction::Audio(AudioProductAction::QueryProcessorInputs(query))
            .into_external_action(),
    );
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    started
        .recv_timeout(Duration::from_secs(5))
        .expect("controlled metadata query starts");
    release.send(()).expect("release metadata");
    crate::app::audio_input_observation::tests::finish(&mut host.app_state.borrow_mut());
    let route_id = {
        let mut state = host.app_state.borrow_mut();
        let crate::app::audio_input_observation::AudioInputObservation::Ready(observed) =
            state.audio_processor_input_observation(query)
        else {
            panic!("current native metadata");
        };
        let source_track = state.active_sequence().expect("Sequence").audio_tracks[1].id;
        state
            .dispatch_action(
                ProductAction::Audio(AudioProductAction::ConnectProcessorInput(
                    crate::app::product_action::AudioProcessorInputConnectionPayload {
                        binding: observed.binding,
                        source: mondrian_timeline::audio::AudioRouteSource::Track {
                            track_id: source_track,
                            port: mondrian_timeline::audio::AudioChannelStripOutputPort::PostMute,
                        },
                        bus_key: "detector.7".to_owned(),
                    },
                ))
                .into_external_action(),
            )
            .expect("connect actual admitted native input");
        let route_id = state
            .active_sequence()
            .expect("Sequence")
            .audio_program
            .sidechain_routes
            .last()
            .expect("new route")
            .id;
        state
            .dispatch_action(crate::app::ui_actions::audio_routing_edit_action(
                mondrian_timeline::AudioRoutingEditRequest {
                    edit: mondrian_timeline::AudioRoutingEdit::SetProcessorSidechainGainDb {
                        route_id,
                        value: -29.2,
                    },
                },
            ))
            .expect("unique initial gain through canonical routing transaction");
        route_id
    };
    host.mark_dirty();
    host.refresh_if_dirty(bounds);
    (host, query, route_id)
}

#[test]
fn scope_sidechain_gain_continuous_keyboard_edits_keep_exact_route_and_undo() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 1800.0);
    let (mut host, _, route_id) = inspection_sidechain_host_fixture("sidechain-keyboard-gain");
    let slider_id = inspection_numeric_value_control(host.active_root(), false, -29.2_f64)
        .expect("actual sidechain gain Slider");
    let pending = PendingUiActions::default();
    let mut router = mondrian_ui_events::EventRouter::new(host.active_root().id());
    inspection_focus_by_tab(&mut host, &mut router, slider_id, &pending);
    let original = host.app_state().active_sequence().expect("original").clone();
    let mut previous = -29.2;
    for step in 0..2 {
        inspection_keyboard_key(
            &mut host,
            &mut router,
            &pending,
            bounds,
            mondrian_ui_core::KeyCode::Left,
        );
        let state = host.app_state();
        let route = state
            .active_sequence()
            .expect("edit")
            .audio_program
            .sidechain_routes
            .iter()
            .find(|route| route.id == route_id)
            .expect("same exact route");
        assert!(
            route.gain_db < previous,
            "step {step}: each actual routed key must edit the retained canonical route"
        );
        previous = route.gain_db;
    }
    let committed = host.app_state().active_sequence().expect("committed").clone();
    for _ in 0..2 {
        assert!(host.app_state.borrow_mut().undo_timeline().expect("Undo gain"));
    }
    assert!(host
        .app_state()
        .active_sequence()
        .expect("restored")
        .author_state_eq_ignoring_revision(&original));
    for _ in 0..2 {
        assert!(host.app_state.borrow_mut().redo_timeline().expect("Redo gain"));
    }
    assert!(host
        .app_state()
        .active_sequence()
        .expect("redone")
        .author_state_eq_ignoring_revision(&committed));
}

#[test]
fn scope_sidechain_enable_continuous_keyboard_edits_keep_exact_route_and_undo() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 1800.0);
    let (mut host, _, route_id) = inspection_sidechain_host_fixture("sidechain-keyboard-enable");
    let name = Localizer::new(crate::app_ui::localization::AppUiLocale::ZhCn)
        .expect("catalog")
        .text("mixer-pass-signal");
    let checkbox_id = inspection_control(
        host.active_root(),
        false,
        mondrian_ui_core::AccessibilityRole::Checkbox,
        Some(&name),
    )
    .expect("actual sidechain enable Checkbox");
    let pending = PendingUiActions::default();
    let mut router = mondrian_ui_events::EventRouter::new(host.active_root().id());
    inspection_focus_by_tab(&mut host, &mut router, checkbox_id, &pending);
    let original = host.app_state().active_sequence().expect("original").clone();
    for expected in [false, true] {
        inspection_keyboard_key(
            &mut host,
            &mut router,
            &pending,
            bounds,
            mondrian_ui_core::KeyCode::Space,
        );
        assert_eq!(
            host.app_state()
                .active_sequence()
                .expect("edit")
                .audio_program
                .sidechain_routes
                .iter()
                .find(|route| route.id == route_id)
                .expect("same exact route")
                .enabled,
            expected,
            "each actual Space must toggle the same retained author route"
        );
    }
    for _ in 0..2 {
        assert!(host.app_state.borrow_mut().undo_timeline().expect("Undo enabled"));
    }
    assert!(host
        .app_state()
        .active_sequence()
        .expect("restored")
        .author_state_eq_ignoring_revision(&original));
}

#[test]
fn scope_sidechain_source_dropdown_reopens_with_fresh_expected_source_after_each_commit() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 1800.0);
    let (mut host, _, route_id) = inspection_sidechain_host_fixture("sidechain-keyboard-source");
    let source_name = crate::app_ui::panels::AppUiPanelModels::from_app_state(&host.app_state())
        .inspector
        .audio_processor_racks[0]
        .processors[0]
        .sidechain_routes
        .iter()
        .find(|route| route.route_id == route_id)
        .expect("source model")
        .source_label
        .clone();
    let dropdown_id = inspection_control(
        host.active_root(),
        false,
        mondrian_ui_core::AccessibilityRole::Menu,
        Some(&source_name),
    )
    .expect("actual retained source Dropdown");
    let pending = PendingUiActions::default();
    let mut router = mondrian_ui_events::EventRouter::new(host.active_root().id());
    inspection_focus_by_tab(&mut host, &mut router, dropdown_id, &pending);
    let original = host.app_state().active_sequence().expect("original").clone();
    let mut previous = original
        .audio_program
        .sidechain_routes
        .iter()
        .find(|route| route.id == route_id)
        .expect("route")
        .source
        .clone();
    for edit in 0..2 {
        for key in [
            mondrian_ui_core::KeyCode::Enter,
            mondrian_ui_core::KeyCode::Home,
            mondrian_ui_core::KeyCode::Down,
            mondrian_ui_core::KeyCode::Enter,
        ] {
            inspection_keyboard_key(&mut host, &mut router, &pending, bounds, key);
        }
        let state = host.app_state();
        let route = state
            .active_sequence()
            .expect("source edit")
            .audio_program
            .sidechain_routes
            .iter()
            .find(|route| route.id == route_id)
            .expect("retained identity");
        assert_ne!(
            route.source, previous,
            "edit {edit}: reopened control must carry the newly current source fingerprint"
        );
        assert_eq!(route.gain_db, -29.2);
        assert!(route.enabled);
        previous = route.source.clone();
    }
    for _ in 0..2 {
        assert!(host.app_state.borrow_mut().undo_timeline().expect("Undo source"));
    }
    assert!(host
        .app_state()
        .active_sequence()
        .expect("restored")
        .author_state_eq_ignoring_revision(&original));
}

#[test]
fn scope_sidechain_add_source_dropdown_keeps_keyboard_trigger_after_route_commit() {
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 1800.0);
    let (mut host, _, _) = inspection_sidechain_host_fixture("sidechain-keyboard-add");
    let name = Localizer::new(crate::app_ui::localization::AppUiLocale::ZhCn)
        .expect("catalog")
        .text("audio-sidechain-add-source");
    let dropdown_id = inspection_control(
        host.active_root(),
        false,
        mondrian_ui_core::AccessibilityRole::Menu,
        Some(&name),
    )
    .expect("first actual input Add Source Dropdown");
    let pending = PendingUiActions::default();
    let mut router = mondrian_ui_events::EventRouter::new(host.active_root().id());
    inspection_focus_by_tab(&mut host, &mut router, dropdown_id, &pending);
    let original = host.app_state().active_sequence().expect("original").clone();
    for key in [
        mondrian_ui_core::KeyCode::Enter,
        mondrian_ui_core::KeyCode::Home,
        mondrian_ui_core::KeyCode::Enter,
    ] {
        inspection_keyboard_key(&mut host, &mut router, &pending, bounds, key);
    }
    assert_eq!(
        host.app_state()
            .active_sequence()
            .expect("new source")
            .audio_program
            .sidechain_routes
            .len(),
        original.audio_program.sidechain_routes.len() + 1
    );
    assert_eq!(
        host.app_state()
            .active_sequence()
            .expect("new source")
            .audio_program
            .sidechain_routes
            .last()
            .expect("added route")
            .bus_key,
        "detector.11"
    );
    inspection_keyboard_key(
        &mut host,
        &mut router,
        &pending,
        bounds,
        mondrian_ui_core::KeyCode::Enter,
    );
    assert!(
        WidgetTreeView::new(host.active_root_mut())
            .get(dropdown_id)
            .and_then(|widget| widget.accessibility())
            .is_some_and(|node| node.state.expanded == Some(true)),
        "same canonical input trigger reopens after actual author commit"
    );
    inspection_keyboard_key(
        &mut host,
        &mut router,
        &pending,
        bounds,
        mondrian_ui_core::KeyCode::Escape,
    );
    assert!(host.app_state.borrow_mut().undo_timeline().expect("Undo source add"));
    assert!(host
        .app_state()
        .active_sequence()
        .expect("restored")
        .author_state_eq_ignoring_revision(&original));
}

#[test]
fn scope_rack_move_icon_keyboard_repeats_until_disabled_and_never_transfers_to_another_processor() {
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 1800.0);
    let (mut host, scope_id, moving_id) = inspection_host_fixture("rack-keyboard-move");
    let (first_id, second_id) = {
        let mut state = host.app_state.borrow_mut();
        let scope = state
            .active_sequence_mut_uncommitted()
            .expect("Sequence")
            .audio_program
            .processing_scopes
            .iter_mut()
            .find(|scope| scope.id == scope_id)
            .expect("Scope");
        let first = mondrian_timeline::audio::AudioProcessorInstance::built_in(
            mondrian_timeline::audio::BUILTIN_SAMPLE_DELAY_DEFINITION_ID,
            1,
        );
        let second = mondrian_timeline::audio::AudioProcessorInstance::built_in(
            mondrian_timeline::audio::BUILTIN_LOOKAHEAD_LIMITER_DEFINITION_ID,
            1,
        );
        let ids = (first.id, second.id);
        scope.processors.processors.insert(0, second);
        scope.processors.processors.insert(0, first);
        ids
    };
    host.mark_dirty();
    host.refresh_if_dirty(bounds);
    let tooltip = Localizer::new(crate::app_ui::localization::AppUiLocale::ZhCn)
        .expect("catalog")
        .text("audio-rack-move-up-tooltip");
    let candidates = inspection_named_controls(
        host.active_root(),
        false,
        mondrian_ui_core::AccessibilityRole::Button,
        &tooltip,
    );
    let move_id = *candidates.last().expect("moving processor Up IconButton");
    let pending = PendingUiActions::default();
    let mut router = mondrian_ui_events::EventRouter::new(host.active_root().id());
    inspection_focus_by_tab(&mut host, &mut router, move_id, &pending);
    let original = host.app_state().active_sequence().expect("original").clone();
    for (activation, expected) in [
        vec![first_id, moving_id, second_id],
        vec![moving_id, first_id, second_id],
    ]
    .into_iter()
    .enumerate()
    {
        if activation == 0 {
            // Flush initial Tab setup callbacks with one completed activation.
            inspection_keyboard_key(
                &mut host,
                &mut router,
                &pending,
                bounds,
                mondrian_ui_core::KeyCode::Enter,
            );
        } else {
            // Match the native window: route and drain each down/up event separately.
            for event in [
                UiEvent::KeyDown {
                    key: mondrian_ui_core::KeyCode::Enter,
                    modifiers: Modifiers::none(),
                },
                UiEvent::KeyUp {
                    key: mondrian_ui_core::KeyCode::Enter,
                    modifiers: Modifiers::none(),
                },
            ] {
                router.route(
                    event,
                    &mut WidgetTreeView::new(host.active_root_mut()),
                    &|action| pending.push(action),
                );
                host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
            }
        }
        assert_eq!(
            host.app_state()
                .active_sequence()
                .expect("moved")
                .audio_program
                .processing_scopes
                .iter()
                .find(|scope| scope.id == scope_id)
                .expect("Scope")
                .processors
                .processors
                .iter()
                .map(|processor| processor.id)
                .collect::<Vec<_>>(),
            expected,
            "continued activation moves the same stable processor"
        );
    }
    assert!(
        WidgetTreeView::new(host.active_root_mut()).get(move_id).is_none(),
        "newly disabled Up control cannot keep its old live input identity"
    );
    let boundary = host.app_state().active_sequence().expect("boundary").clone();
    let history = host.app_state().authoring_history().expect("history").diagnostics();
    inspection_keyboard_key(
        &mut host,
        &mut router,
        &pending,
        bounds,
        mondrian_ui_core::KeyCode::Enter,
    );
    assert!(host
        .app_state()
        .active_sequence()
        .expect("late key")
        .author_state_eq_ignoring_revision(&boundary));
    assert_eq!(
        host.app_state().authoring_history().expect("history").diagnostics(),
        history
    );
    for _ in 0..2 {
        assert!(host.app_state.borrow_mut().undo_timeline().expect("Undo move"));
    }
    assert!(host
        .app_state()
        .active_sequence()
        .expect("restored")
        .author_state_eq_ignoring_revision(&original));
}

fn inspection_named_controls(
    widget: &dyn Widget,
    in_inspector: bool,
    role: mondrian_ui_core::AccessibilityRole,
    name: &str,
) -> Vec<mondrian_ui_core::WidgetId> {
    let in_inspector = in_inspector || widget.panel_kind() == Some(PanelKind::Inspector);
    let mut controls = Vec::new();
    if in_inspector
        && widget.can_focus()
        && widget
            .accessibility()
            .is_some_and(|node| node.role == role && node.name.as_deref() == Some(name))
    {
        controls.push(widget.id());
    }
    for index in 0..widget.child_count() {
        if let Some(child) = widget.child(index) {
            controls.extend(inspection_named_controls(child, in_inspector, role, name));
        }
    }
    controls
}

#[test]
fn scope_rack_remove_icon_keyboard_never_transfers_to_a_same_caption_replacement() {
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 1800.0);
    let (mut host, scope_id, removed_id) = inspection_host_fixture("rack-keyboard-delete");
    let retained_id = {
        let mut state = host.app_state.borrow_mut();
        let scope = state
            .active_sequence_mut_uncommitted()
            .expect("Sequence")
            .audio_program
            .processing_scopes
            .iter_mut()
            .find(|scope| scope.id == scope_id)
            .expect("Scope");
        let processor = mondrian_timeline::audio::AudioProcessorInstance::built_in(
            mondrian_timeline::audio::BUILTIN_GAIN_DEFINITION_ID,
            1,
        );
        let id = processor.id;
        scope.processors.processors.push(processor);
        id
    };
    host.mark_dirty();
    host.refresh_if_dirty(bounds);
    let tooltip = Localizer::new(crate::app_ui::localization::AppUiLocale::ZhCn)
        .expect("catalog")
        .text("audio-rack-remove-tooltip");
    let button_id = inspection_control(
        host.active_root(),
        false,
        mondrian_ui_core::AccessibilityRole::Button,
        Some(&tooltip),
    )
    .expect("exact first processor remove IconButton");
    let pending = PendingUiActions::default();
    let mut router = mondrian_ui_events::EventRouter::new(host.active_root().id());
    inspection_focus_by_tab(&mut host, &mut router, button_id, &pending);
    inspection_keyboard_key(
        &mut host,
        &mut router,
        &pending,
        bounds,
        mondrian_ui_core::KeyCode::Enter,
    );
    let removed = host.app_state().active_sequence().expect("removed").clone();
    assert!(!removed
        .audio_program
        .processing_scopes
        .iter()
        .find(|scope| scope.id == scope_id)
        .expect("Scope")
        .processors
        .processors
        .iter()
        .any(|processor| processor.id == removed_id));
    assert_eq!(
        removed
            .audio_program
            .processing_scopes
            .iter()
            .find(|scope| scope.id == scope_id)
            .expect("Scope")
            .processors
            .processors[0]
            .id,
        retained_id
    );
    assert!(WidgetTreeView::new(host.active_root_mut()).get(button_id).is_none());
    let history = host.app_state().authoring_history().expect("history").diagnostics();
    inspection_keyboard_key(
        &mut host,
        &mut router,
        &pending,
        bounds,
        mondrian_ui_core::KeyCode::Enter,
    );
    assert!(host
        .app_state()
        .active_sequence()
        .expect("late key")
        .author_state_eq_ignoring_revision(&removed));
    assert_eq!(
        host.app_state().authoring_history().expect("history").diagnostics(),
        history
    );
}

#[test]
fn scope_occurrence_selector_keeps_navigation_trigger_and_refuses_other_inspected_clip() {
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 1800.0);
    let (mut host, scope_id, _) = inspection_host_fixture("scope-keyboard-occurrence");
    let (track_id, clip_id, second_address, other_clip_id) = {
        let mut state = host.app_state.borrow_mut();
        let sequence = state.active_sequence_mut_uncommitted().expect("Sequence");
        let track_id = sequence.audio_tracks[0].id;
        let clip = &mut sequence.audio_tracks[0].clips[0];
        let clip_id = clip.id;
        let mut second = mondrian_timeline::audio::AudioComponentEdit::media(
            mondrian_core::AudioSourceComponentId::new(),
            scope_id,
        );
        second.processing.scope_in = TimelineTime::new(9, 1).expect("Scope offset");
        let address =
            mondrian_timeline::AudioComponentAddress { track_id, clip_id, edit_id: second.id };
        clip.audio_components.push(second);
        let mut other = clip.clone();
        other.id = mondrian_core::ClipId::new();
        for edit in &mut other.audio_components {
            edit.id = mondrian_core::AudioComponentEditId::new();
        }
        let other_id = other.id;
        sequence.audio_tracks[0].clips.push(other);
        (track_id, clip_id, address, other_id)
    };
    host.mark_dirty();
    host.refresh_if_dirty(bounds);
    let choose = Localizer::new(crate::app_ui::localization::AppUiLocale::ZhCn)
        .expect("catalog")
        .text("audio-rack-occurrence-choose");
    let dropdown_id = inspection_control(
        host.active_root(),
        false,
        mondrian_ui_core::AccessibilityRole::Menu,
        Some(&choose),
    )
    .expect("ambiguous same-Clip Scope occurrence selector");
    let pending = PendingUiActions::default();
    let mut router = mondrian_ui_events::EventRouter::new(host.active_root().id());
    inspection_focus_by_tab(&mut host, &mut router, dropdown_id, &pending);
    let original = host.app_state().active_sequence().expect("original").clone();
    let history = host.app_state().authoring_history().expect("history").diagnostics();
    for key in [
        mondrian_ui_core::KeyCode::Enter,
        mondrian_ui_core::KeyCode::Home,
        mondrian_ui_core::KeyCode::Down,
        mondrian_ui_core::KeyCode::Enter,
    ] {
        inspection_keyboard_key(&mut host, &mut router, &pending, bounds, key);
    }
    assert_eq!(
        host.app_state().selection.audio_scope_occurrences.get(&(original.id, scope_id)),
        Some(&second_address)
    );
    assert!(host
        .app_state()
        .active_sequence()
        .expect("navigation")
        .author_state_eq_ignoring_revision(&original));
    assert_eq!(
        host.app_state().authoring_history().expect("history").diagnostics(),
        history
    );
    inspection_keyboard_key(
        &mut host,
        &mut router,
        &pending,
        bounds,
        mondrian_ui_core::KeyCode::Enter,
    );
    assert!(
        WidgetTreeView::new(host.active_root_mut())
            .get(dropdown_id)
            .and_then(|widget| widget.accessibility())
            .is_some_and(|node| node.state.expanded == Some(true)),
        "same Clip navigation trigger reopens across a changed chosen occurrence"
    );
    inspection_keyboard_key(
        &mut host,
        &mut router,
        &pending,
        bounds,
        mondrian_ui_core::KeyCode::Escape,
    );
    host.app_state.borrow_mut().selection.selected_clips = vec![crate::app::SelectedClipRef {
        track_id,
        clip_id: other_clip_id,
        is_video_track: false,
    }];
    host.mark_dirty();
    host.refresh_if_dirty(bounds);
    assert!(
        WidgetTreeView::new(host.active_root_mut()).get(dropdown_id).is_none(),
        "navigation owner includes the originally inspected outer Clip"
    );
    let replacement_id = inspection_control(
        host.active_root(),
        false,
        mondrian_ui_core::AccessibilityRole::Menu,
        Some(&choose),
    )
    .expect("fresh other-Clip selector");
    inspection_keyboard_key(
        &mut host,
        &mut router,
        &pending,
        bounds,
        mondrian_ui_core::KeyCode::Enter,
    );
    assert!(
        WidgetTreeView::new(host.active_root_mut())
            .get(replacement_id)
            .and_then(|widget| widget.accessibility())
            .is_some_and(|node| node.state.expanded == Some(false)),
        "late key cannot open the other Clip's same-Scope selector"
    );
    assert_eq!(
        host.app_state().selection.selected_clips[0].clip_id,
        other_clip_id
    );
    assert_ne!(clip_id, other_clip_id);
    assert!(host
        .app_state()
        .active_sequence()
        .expect("late navigation")
        .author_state_eq_ignoring_revision(&original));
    assert_eq!(
        host.app_state().authoring_history().expect("history").diagnostics(),
        history
    );
}

#[test]
fn scope_sidechain_disconnect_keyboard_never_transfers_to_same_caption_other_route() {
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 1800.0);
    let (mut host, query, removed_id) =
        inspection_sidechain_host_fixture("sidechain-keyboard-disconnect");
    let retained_id = {
        let mut state = host.app_state.borrow_mut();
        let crate::app::audio_input_observation::AudioInputObservation::Ready(observed) =
            state.audio_processor_input_observation(query)
        else {
            panic!("current observation");
        };
        let source_track = state.active_sequence().expect("Sequence").audio_tracks[1].id;
        state
            .dispatch_action(
                ProductAction::Audio(AudioProductAction::ConnectProcessorInput(
                    crate::app::product_action::AudioProcessorInputConnectionPayload {
                        binding: observed.binding,
                        source: mondrian_timeline::audio::AudioRouteSource::Track {
                            track_id: source_track,
                            port: mondrian_timeline::audio::AudioChannelStripOutputPort::PreFader,
                        },
                        bus_key: "detector.7".to_owned(),
                    },
                ))
                .into_external_action(),
            )
            .expect("second actual retained route");
        state
            .active_sequence()
            .expect("Sequence")
            .audio_program
            .sidechain_routes
            .last()
            .expect("second route")
            .id
    };
    host.mark_dirty();
    host.refresh_if_dirty(bounds);
    let name = Localizer::new(crate::app_ui::localization::AppUiLocale::ZhCn)
        .expect("catalog")
        .text("audio-sidechain-disconnect");
    let button_id = inspection_control(
        host.active_root(),
        false,
        mondrian_ui_core::AccessibilityRole::Button,
        Some(&name),
    )
    .expect("first exact sidechain Disconnect Button");
    let pending = PendingUiActions::default();
    let mut router = mondrian_ui_events::EventRouter::new(host.active_root().id());
    inspection_focus_by_tab(&mut host, &mut router, button_id, &pending);
    let original = host.app_state().active_sequence().expect("original").clone();
    inspection_keyboard_key(
        &mut host,
        &mut router,
        &pending,
        bounds,
        mondrian_ui_core::KeyCode::Enter,
    );
    let removed = host.app_state().active_sequence().expect("disconnected").clone();
    assert!(!removed
        .audio_program
        .sidechain_routes
        .iter()
        .any(|route| route.id == removed_id));
    assert!(removed
        .audio_program
        .sidechain_routes
        .iter()
        .any(|route| route.id == retained_id));
    assert!(
        WidgetTreeView::new(host.active_root_mut()).get(button_id).is_none(),
        "deleted route trigger is never a shared caption owner"
    );
    let history = host.app_state().authoring_history().expect("history").diagnostics();
    inspection_keyboard_key(
        &mut host,
        &mut router,
        &pending,
        bounds,
        mondrian_ui_core::KeyCode::Enter,
    );
    assert!(host
        .app_state()
        .active_sequence()
        .expect("late key")
        .author_state_eq_ignoring_revision(&removed));
    assert_eq!(
        host.app_state().authoring_history().expect("history").diagnostics(),
        history
    );
    assert!(host.app_state.borrow_mut().undo_timeline().expect("Undo disconnect"));
    assert!(host
        .app_state()
        .active_sequence()
        .expect("restored")
        .author_state_eq_ignoring_revision(&original));
}

fn inspection_armed_move_host_fixture(
    name: &str,
) -> (
    Box<AppUiHost>,
    crate::app::product_action::AudioProcessorInputQueryPayload,
    mondrian_ui_events::EventRouter,
    PendingUiActions,
) {
    let bounds = Rect::new(0.0, 0.0, 1280.0, 1800.0);
    let (mut host, query, _, _, _) = inspection_native_host_fixture(name);
    let mondrian_audio::AudioProcessorInputInspectionTarget::ProcessingScope { scope_id, .. } =
        query.target
    else {
        panic!("Scope");
    };
    {
        let mut state = host.app_state.borrow_mut();
        let scope = state
            .active_sequence_mut_uncommitted()
            .expect("Sequence")
            .audio_program
            .processing_scopes
            .iter_mut()
            .find(|scope| scope.id == scope_id)
            .expect("Scope");
        scope.processors.processors.push(
            mondrian_timeline::audio::AudioProcessorInstance::built_in(
                mondrian_timeline::audio::BUILTIN_SAMPLE_DELAY_DEFINITION_ID,
                1,
            ),
        );
        scope.processors.processors.push(
            mondrian_timeline::audio::AudioProcessorInstance::built_in(
                mondrian_timeline::audio::BUILTIN_LOOKAHEAD_LIMITER_DEFINITION_ID,
                1,
            ),
        );
    }
    host.mark_dirty();
    host.refresh_if_dirty(bounds);
    let tooltip = Localizer::new(crate::app_ui::localization::AppUiLocale::ZhCn)
        .expect("catalog")
        .text("audio-rack-move-down-tooltip");
    let target = inspection_named_controls(
        host.active_root(),
        false,
        mondrian_ui_core::AccessibilityRole::Button,
        &tooltip,
    )[0];
    let pending = PendingUiActions::default();
    let mut router = mondrian_ui_events::EventRouter::new(host.active_root().id());
    inspection_focus_by_tab(&mut host, &mut router, target, &pending);
    // One completed setup activation flushes the fixture's incidental Tab blur callbacks.
    // Every tested held activation below drains each native-shaped event individually.
    inspection_keyboard_key(
        &mut host,
        &mut router,
        &pending,
        bounds,
        mondrian_ui_core::KeyCode::Enter,
    );
    assert_eq!(
        host.app_state()
            .active_sequence()
            .expect("setup commit")
            .audio_program
            .processing_scopes
            .iter()
            .find(|scope| scope.id == scope_id)
            .expect("Scope")
            .processors
            .processors[1]
            .id,
        query.processor_id,
        "setup moves the exact native author once"
    );
    (host, query, router, pending)
}

fn inspection_key_event(
    host: &mut AppUiHost,
    router: &mut mondrian_ui_events::EventRouter,
    pending: &PendingUiActions,
    bounds: Rect,
    event: UiEvent,
) {
    use mondrian_ui_core::tree::WidgetTreeView;
    router.route(
        event,
        &mut WidgetTreeView::new(host.active_root_mut()),
        &|action| pending.push(action),
    );
    host.drain_pending_actions(pending, bounds, &NoopPlatformService);
}

#[test]
fn scope_rack_release_activation_survives_live_locale_or_metadata_refresh() {
    use mondrian_ui_core::tree::WidgetTreeView;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 1800.0);
    for metadata_refresh in [false, true] {
        let (mut host, query, calls, started, release) =
            inspection_native_host_fixture("rack-held-key-live");
        let mondrian_audio::AudioProcessorInputInspectionTarget::ProcessingScope {
            scope_id, ..
        } = query.target
        else {
            panic!("Scope");
        };
        {
            let mut state = host.app_state.borrow_mut();
            let scope = state
                .active_sequence_mut_uncommitted()
                .expect("Sequence")
                .audio_program
                .processing_scopes
                .iter_mut()
                .find(|scope| scope.id == scope_id)
                .expect("Scope");
            scope.processors.processors.push(
                mondrian_timeline::audio::AudioProcessorInstance::built_in(
                    mondrian_timeline::audio::BUILTIN_SAMPLE_DELAY_DEFINITION_ID,
                    1,
                ),
            );
            scope.processors.processors.push(
                mondrian_timeline::audio::AudioProcessorInstance::built_in(
                    mondrian_timeline::audio::BUILTIN_LOOKAHEAD_LIMITER_DEFINITION_ID,
                    1,
                ),
            );
        }
        host.mark_dirty();
        host.refresh_if_dirty(bounds);
        let tooltip = Localizer::new(crate::app_ui::localization::AppUiLocale::ZhCn)
            .expect("catalog")
            .text("audio-rack-move-down-tooltip");
        let target = inspection_named_controls(
            host.active_root(),
            false,
            mondrian_ui_core::AccessibilityRole::Button,
            &tooltip,
        )[0];
        let pending = PendingUiActions::default();
        let mut router = mondrian_ui_events::EventRouter::new(host.active_root().id());
        inspection_focus_by_tab(&mut host, &mut router, target, &pending);
        inspection_keyboard_key(
            &mut host,
            &mut router,
            &pending,
            bounds,
            mondrian_ui_core::KeyCode::Enter,
        );
        let before = host.app_state().active_sequence().expect("before held key").clone();
        let history = host.app_state().authoring_history().expect("history").diagnostics();
        let prepares = calls.load(Ordering::SeqCst);
        assert_eq!(
            before
                .audio_program
                .processing_scopes
                .iter()
                .find(|scope| scope.id == scope_id)
                .expect("Scope")
                .processors
                .processors[1]
                .id,
            query.processor_id
        );
        inspection_key_event(
            &mut host,
            &mut router,
            &pending,
            bounds,
            UiEvent::KeyDown {
                key: mondrian_ui_core::KeyCode::Enter,
                modifiers: Modifiers::none(),
            },
        );
        if metadata_refresh {
            pending.push(
                ProductAction::Audio(AudioProductAction::QueryProcessorInputs(query))
                    .into_external_action(),
            );
            host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
            started
                .recv_timeout(Duration::from_secs(5))
                .expect("actual query starts between keyboard press and release");
            release.send(()).expect("release metadata");
            crate::app::audio_input_observation::tests::finish(&mut host.app_state.borrow_mut());
            host.mark_dirty();
            host.refresh_if_dirty(bounds);
            assert_eq!(calls.load(Ordering::SeqCst), prepares + 1);
            assert!(matches!(
                host.app_state().audio_processor_input_observation(query),
                crate::app::audio_input_observation::AudioInputObservation::Ready(_)
            ));
        } else {
            pending.push(
                crate::app::ui_actions::app_shell_preferences_locale_changed_action(
                    crate::app_ui::localization::AppUiLocalePreference::EnUs,
                ),
            );
            host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
            let english = Localizer::new(crate::app_ui::localization::AppUiLocale::EnUs)
                .expect("catalog")
                .text("audio-rack-bypass");
            assert!(
                inspection_control(
                    host.active_root(),
                    false,
                    mondrian_ui_core::AccessibilityRole::Checkbox,
                    Some(&english)
                )
                .is_some(),
                "legitimate refresh changed actual projected labels"
            );
        }
        assert!(host
            .app_state()
            .active_sequence()
            .expect("refresh read only")
            .author_state_eq_ignoring_revision(&before));
        assert_eq!(
            host.app_state().authoring_history().expect("history").diagnostics(),
            history
        );
        router.route(
            UiEvent::KeyUp {
                key: mondrian_ui_core::KeyCode::Enter,
                modifiers: Modifiers::none(),
            },
            &mut WidgetTreeView::new(host.active_root_mut()),
            &|action| pending.push(action),
        );
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        assert_eq!(
            host.app_state()
                .active_sequence()
                .expect("actual release")
                .audio_program
                .processing_scopes
                .iter()
                .find(|scope| scope.id == scope_id)
                .expect("Scope")
                .processors
                .processors[2]
                .id,
            query.processor_id,
            "same enabled semantic owner must execute exactly once on actual release after refresh"
        );
        let committed = host.app_state().active_sequence().expect("commit").clone();
        let committed_history =
            host.app_state().authoring_history().expect("history").diagnostics();
        inspection_key_event(
            &mut host,
            &mut router,
            &pending,
            bounds,
            UiEvent::KeyUp {
                key: mondrian_ui_core::KeyCode::Enter,
                modifiers: Modifiers::none(),
            },
        );
        assert!(host
            .app_state()
            .active_sequence()
            .expect("duplicate release")
            .author_state_eq_ignoring_revision(&committed));
        assert_eq!(
            host.app_state().authoring_history().expect("history").diagnostics(),
            committed_history
        );
        assert!(host.app_state.borrow_mut().undo_timeline().expect("Undo release activation"));
        assert!(host
            .app_state()
            .active_sequence()
            .expect("restored")
            .author_state_eq_ignoring_revision(&before));
        std::fs::remove_file(&host.preferences_path).ok();
    }
}

#[test]
fn scope_rack_release_activation_refuses_deleted_locked_rebound_other_occurrence_or_new_session_owner(
) {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 1800.0);
    for boundary in 0..5 {
        let (mut host, query, mut router, pending) =
            inspection_armed_move_host_fixture("rack-held-key-refusal");
        let mondrian_audio::AudioProcessorInputInspectionTarget::ProcessingScope {
            scope_id,
            occurrence,
        } = query.target
        else {
            panic!("Scope");
        };
        inspection_key_event(
            &mut host,
            &mut router,
            &pending,
            bounds,
            UiEvent::KeyDown {
                key: mondrian_ui_core::KeyCode::Enter,
                modifiers: Modifiers::none(),
            },
        );
        match boundary {
            0 => host
                .app_state
                .borrow_mut()
                .dispatch_action(crate::app::ui_actions::audio_processor_rack_edit_action(
                    mondrian_timeline::AudioProcessorRackEditRequest {
                        address: mondrian_timeline::AudioProcessorRackAddress::ProcessingScope {
                            scope_id,
                        },
                        edit: mondrian_timeline::AudioProcessorRackEdit::Remove {
                            processor_id: query.processor_id,
                        },
                    },
                ))
                .expect("delete exact armed owner"),
            1 => host
                .app_state
                .borrow_mut()
                .dispatch_action(crate::app::ui_actions::track_set_author_control_action(
                    crate::app::product_action::TrackSetAuthorControlPayload {
                        track_id: occurrence.track_id,
                        control: crate::app::product_action::TrackAuthorControl::Lock,
                        enabled: true,
                    },
                ))
                .expect("lock exact owner"),
            2 => {
                let mut state = host.app_state.borrow_mut();
                let processor = state
                    .active_sequence_mut_uncommitted()
                    .expect("Sequence")
                    .audio_program
                    .processing_scopes
                    .iter_mut()
                    .find(|scope| scope.id == scope_id)
                    .expect("Scope")
                    .processors
                    .processors
                    .iter_mut()
                    .find(|processor| processor.id == query.processor_id)
                    .expect("native processor");
                let mondrian_timeline::audio::AudioProcessorDefinitionRef::Clap {
                    binary_sha256,
                    ..
                } = &mut processor.definition
                else {
                    panic!("native fixture");
                };
                *binary_sha256 = Some([8; 32]);
            }
            3 => {
                let mut state = host.app_state.borrow_mut();
                let other = state.active_sequence().expect("Sequence").audio_tracks[0]
                    .clips
                    .iter()
                    .find(|clip| clip.id != occurrence.clip_id)
                    .expect("other occurrence")
                    .id;
                state.selection.selected_clips = vec![crate::app::SelectedClipRef {
                    track_id: occurrence.track_id,
                    clip_id: other,
                    is_video_track: false,
                }];
            }
            4 => {
                let mut state = host.app_state.borrow_mut();
                let same_ids = state.active_sequence().expect("Sequence").clone();
                state.test_set_sequence(None);
                state.test_set_sequence(Some(same_ids));
            }
            _ => unreachable!(),
        }
        host.mark_dirty();
        host.refresh_if_dirty(bounds);
        let before = host.app_state().active_sequence().expect("new owner").clone();
        let history = host.app_state().authoring_history().expect("history").diagnostics();
        inspection_key_event(
            &mut host,
            &mut router,
            &pending,
            bounds,
            UiEvent::KeyUp {
                key: mondrian_ui_core::KeyCode::Enter,
                modifiers: Modifiers::none(),
            },
        );
        assert!(
            host.app_state()
                .active_sequence()
                .expect("late release")
                .author_state_eq_ignoring_revision(&before),
            "boundary {boundary}: release cannot transfer intent to an invalid/replacement owner"
        );
        assert_eq!(
            host.app_state().authoring_history().expect("history").diagnostics(),
            history
        );
    }
}

#[test]
fn scope_rack_release_activation_cancels_on_modal_boundary_even_without_an_intervening_router_event(
) {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 1800.0);
    for route_modal_tab in [false, true] {
        let (mut host, _, mut router, pending) =
            inspection_armed_move_host_fixture("rack-held-key-modal");
        inspection_key_event(
            &mut host,
            &mut router,
            &pending,
            bounds,
            UiEvent::KeyDown {
                key: mondrian_ui_core::KeyCode::Enter,
                modifiers: Modifiers::none(),
            },
        );
        let before = host.app_state().active_sequence().expect("before modal").clone();
        let history = host.app_state().authoring_history().expect("history").diagnostics();
        pending.push(crate::app::ui_actions::app_shell_preferences_action());
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        assert!(host.active_root().keyboard_focus_scope().is_some());
        if route_modal_tab {
            inspection_key_event(
                &mut host,
                &mut router,
                &pending,
                bounds,
                UiEvent::KeyDown {
                    key: mondrian_ui_core::KeyCode::Tab,
                    modifiers: Modifiers::none(),
                },
            );
        }
        pending.push(crate::app::ui_actions::app_shell_close_modal_action());
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        assert!(host.active_root().keyboard_focus_scope().is_none());
        inspection_key_event(
            &mut host,
            &mut router,
            &pending,
            bounds,
            UiEvent::KeyUp {
                key: mondrian_ui_core::KeyCode::Enter,
                modifiers: Modifiers::none(),
            },
        );
        assert!(host.app_state().active_sequence().expect("modal canceled release").author_state_eq_ignoring_revision(&before),"entering modal cancels an armed author command even if the modal closes before Router next runs");
        assert_eq!(
            host.app_state().authoring_history().expect("history").diagnostics(),
            history
        );
    }
}

#[derive(Clone, Default)]
struct NumericTextClipboardPlatform {
    state: Arc<std::sync::Mutex<NumericTextClipboardState>>,
}

#[derive(Default)]
struct NumericTextClipboardState {
    text: Option<String>,
    writes: Vec<String>,
    reads: usize,
    fail_write: bool,
    fail_read: bool,
}

impl PlatformService for NumericTextClipboardPlatform {
    fn clipboard_copy(&self, text: &str) -> Result<(), ClipboardError> {
        let mut state = self.state.lock().expect("recording clipboard");
        state.writes.push(text.to_owned());
        if state.fail_write {
            return Err(ClipboardError::WriteFailed);
        }
        state.text = Some(text.to_owned());
        Ok(())
    }

    fn clipboard_paste(&self) -> Result<Option<String>, ClipboardError> {
        let mut state = self.state.lock().expect("recording clipboard");
        state.reads += 1;
        if state.fail_read {
            return Err(ClipboardError::ReadFailed);
        }
        Ok(state.text.clone())
    }

    fn open_file_dialog(
        &self,
        title: &str,
        filters: &[FileFilter],
    ) -> Result<FileDialogOutcome<Vec<PathBuf>>, FileDialogError> {
        NoopPlatformService.open_file_dialog(title, filters)
    }

    fn save_file_dialog(
        &self,
        title: &str,
        default_name: &str,
        filters: &[FileFilter],
    ) -> Result<FileDialogOutcome<PathBuf>, FileDialogError> {
        NoopPlatformService.save_file_dialog(title, default_name, filters)
    }

    fn reveal_in_file_manager(&self, path: &Path) -> Result<(), FileRevealError> {
        NoopPlatformService.reveal_in_file_manager(path)
    }
}

#[derive(Clone, Copy)]
struct NumericTextMenuContext<'a> {
    pending: &'a PendingUiActions,
    platform: &'a NumericTextClipboardPlatform,
    emitted: &'a std::cell::RefCell<Vec<Action>>,
    bounds: Rect,
}

fn numeric_text_menu_event(
    host: &mut AppUiHost,
    router: &mut mondrian_ui_events::EventRouter,
    context: &NumericTextMenuContext<'_>,
    event: UiEvent,
) -> EventResult {
    let NumericTextMenuContext { pending, platform, emitted, bounds } = *context;
    let result = router.route(
        event,
        &mut mondrian_ui_core::tree::WidgetTreeView::new(host.active_root_mut()),
        &|action: Action| {
            emitted.borrow_mut().push(action.clone());
            pending.push(action);
        },
    );
    host.drain_pending_actions(pending, bounds, platform);
    TreeWalker::layout(host.active_root_mut(), bounds);
    result
}

fn numeric_text_edit_menu(
    host: &mut AppUiHost,
    router: &mut mondrian_ui_events::EventRouter,
    context: &NumericTextMenuContext<'_>,
    entry: mondrian_ui_core::WidgetId,
    command: mondrian_ui_core::widget::EditCommand,
    available: bool,
) {
    let emitted = context.emitted;
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    use mondrian_ui_core::{AccessibilityRole, KeyCode};
    fn edit_menu(widget: &dyn Widget) -> Option<mondrian_ui_core::WidgetId> {
        if widget.accessibility().is_some_and(|node| {
            node.role == AccessibilityRole::Menu
                && matches!(node.name.as_deref(), Some("编辑" | "Edit"))
        }) {
            return Some(widget.id());
        }
        (0..widget.child_count()).find_map(|i| widget.child(i).and_then(edit_menu))
    }
    assert_eq!(
        router.focused(),
        Some(entry),
        "exact numeric owner before menu"
    );
    let menu_id = edit_menu(host.active_root()).expect("actual root Edit menu");
    let menu_bounds = host.root().menu_bar_bounds_for_test();
    let trigger = {
        let tree = WidgetTreeView::new(host.active_root_mut());
        let menu = tree.get(menu_id).expect("Edit trigger");
        (menu_bounds.x.floor() as i32..(menu_bounds.x + menu_bounds.width).ceil() as i32)
            .map(|x| Point::new(x as f32 + 0.5, menu_bounds.center().y))
            .find(|point| menu.hit_test(*point))
            .expect("laid out Edit trigger")
    };
    let click = |position| {
        [
            UiEvent::MouseDown {
                position,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            UiEvent::MouseUp {
                position,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
        ]
    };
    for event in click(trigger) {
        assert_eq!(
            numeric_text_menu_event(host, router, context, event),
            EventResult::Handled
        );
    }
    let (row_point, label) = edit_command_target(menu_bounds, trigger, command);
    {
        let tree = WidgetTreeView::new(host.active_root_mut());
        let menu = tree.get(menu_id).expect("open actual Edit menu");
        assert_eq!(
            menu.accessibility().expect("menu").state.expanded,
            Some(true)
        );
        let mut matching = Vec::new();
        menu.visit_accessibility_nodes(&mut |node| {
            if node.role == AccessibilityRole::MenuItem
                && node.name.as_deref() == Some(label.as_str())
            {
                matching.push(node.state.disabled);
            }
        });
        assert_eq!(
            matching,
            vec![!available],
            "actual numeric text command availability: {command:?}"
        );
    }
    for event in click(row_point) {
        assert_eq!(
            numeric_text_menu_event(host, router, context, event),
            EventResult::Handled
        );
    }
    if !available {
        numeric_text_menu_event(
            host,
            router,
            context,
            UiEvent::KeyDown { key: KeyCode::Escape, modifiers: Modifiers::none() },
        );
    }
    assert_eq!(
        router.focused(),
        Some(entry),
        "Edit menu restores exact numeric text owner"
    );
    assert!(
        !emitted
            .borrow()
            .iter()
            .any(|action| matches!(action, Action::Cut | Action::Copy | Action::Paste)),
        "numeric text commands must never fall through to Clip edit actions"
    );
}

#[derive(Clone, Copy, Debug)]
enum NumericTextMenuScenario {
    CopyCutPaste,
    CopyCutPasteThenEscape,
    ClipboardFailure,
    UnavailableSelectionAndEmptyPaste,
}

fn assert_numeric_text_menu_ownership(scenario: NumericTextMenuScenario) {
    use mondrian_ui_core::{widget::EditCommand, KeyCode};
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 1800.0);
    let (mut host, scope_id, processor_id) = inspection_host_fixture("numeric-text-menu");
    TreeWalker::layout(host.active_root_mut(), bounds);
    let entry = inspection_scope_numeric_entry_id(&mut host);
    let platform = NumericTextClipboardPlatform::default();
    let pending = PendingUiActions::default();
    let emitted = std::cell::RefCell::new(Vec::new());
    let context = NumericTextMenuContext {
        pending: &pending,
        platform: &platform,
        emitted: &emitted,
        bounds,
    };
    let mut router = mondrian_ui_events::EventRouter::with_platform(
        host.active_root().id(),
        Box::new(platform.clone()),
    );
    inspection_focus_by_tab(&mut host, &mut router, entry, &pending);
    host.drain_pending_actions(&pending, bounds, &platform);
    let before = host.app_state().active_sequence().expect("original").clone();
    let history = host.app_state().authoring_history().expect("history").diagnostics();
    let key = |key, modifiers| UiEvent::KeyDown { key, modifiers };
    for event in [
        key(
            KeyCode::A,
            crate::app_ui::test_utils::primary_text_modifiers(),
        ),
        UiEvent::TextInput("-20.125".to_owned()),
    ] {
        numeric_text_menu_event(&mut host, &mut router, &context, event);
    }
    if matches!(
        scenario,
        NumericTextMenuScenario::UnavailableSelectionAndEmptyPaste
    ) {
        for command in [EditCommand::Copy, EditCommand::Cut] {
            numeric_text_edit_menu(&mut host, &mut router, &context, entry, command, false);
        }
        let clipboard = platform.state.lock().expect("clipboard");
        assert!(
            clipboard.writes.is_empty(),
            "disabled commands cannot contact clipboard"
        );
        drop(clipboard);
    }
    for event in [
        key(KeyCode::Home, Modifiers::none()),
        key(KeyCode::Right, Modifiers::none()),
        key(KeyCode::Right, Modifiers::shift()),
    ] {
        numeric_text_menu_event(&mut host, &mut router, &context, event);
    }
    match scenario {
        NumericTextMenuScenario::CopyCutPaste | NumericTextMenuScenario::CopyCutPasteThenEscape => {
            for command in [EditCommand::Copy, EditCommand::Cut] {
                numeric_text_edit_menu(&mut host, &mut router, &context, entry, command, true);
                assert_eq!(
                    platform.state.lock().expect("clipboard").text.as_deref(),
                    Some("2")
                );
            }
            platform.state.lock().expect("clipboard").text = Some("3".to_owned());
        }
        NumericTextMenuScenario::ClipboardFailure => {
            let mut clipboard = platform.state.lock().expect("clipboard");
            clipboard.text = Some("unchanged external clipboard".to_owned());
            clipboard.fail_write = true;
            clipboard.fail_read = true;
            drop(clipboard);
            numeric_text_edit_menu(
                &mut host,
                &mut router,
                &context,
                entry,
                EditCommand::Cut,
                true,
            );
        }
        NumericTextMenuScenario::UnavailableSelectionAndEmptyPaste => {
            platform.state.lock().expect("clipboard").text = Some(String::new());
        }
    }
    numeric_text_edit_menu(
        &mut host,
        &mut router,
        &context,
        entry,
        EditCommand::Paste,
        true,
    );
    if !matches!(
        scenario,
        NumericTextMenuScenario::CopyCutPaste | NumericTextMenuScenario::CopyCutPasteThenEscape
    ) {
        numeric_text_menu_event(
            &mut host,
            &mut router,
            &context,
            UiEvent::TextInput("3".to_owned()),
        );
    }
    assert!(host
        .app_state()
        .active_sequence()
        .expect("unconfirmed text")
        .author_state_eq_ignoring_revision(&before));
    assert_eq!(
        host.app_state().authoring_history().expect("history").diagnostics(),
        history
    );
    assert_eq!(
        host.app_state().active_clipboard_kind(),
        None,
        "text clipboard cannot create an author Clip clipboard"
    );
    {
        let clipboard = platform.state.lock().expect("clipboard");
        assert_eq!(clipboard.reads, 1);
        let expected_writes: &[&str] = match scenario {
            NumericTextMenuScenario::CopyCutPaste
            | NumericTextMenuScenario::CopyCutPasteThenEscape => &["2", "2"],
            NumericTextMenuScenario::ClipboardFailure => &["2"],
            NumericTextMenuScenario::UnavailableSelectionAndEmptyPaste => &[],
        };
        assert_eq!(
            clipboard.writes.iter().map(String::as_str).collect::<Vec<_>>(),
            expected_writes
        );
        if matches!(scenario, NumericTextMenuScenario::ClipboardFailure) {
            assert_eq!(
                clipboard.text.as_deref(),
                Some("unchanged external clipboard")
            );
        }
    }
    if matches!(scenario, NumericTextMenuScenario::CopyCutPasteThenEscape) {
        use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
        let tree = WidgetTreeView::new(host.active_root_mut());
        assert_eq!(
            tree.get(entry)
                .expect("exact numeric draft owner")
                .accessibility()
                .expect("numeric text semantics")
                .value,
            Some(mondrian_ui_core::AccessibilityValue::Text(
                "-30.125".to_owned()
            )),
            "actual text clipboard operations modify only the owned draft before Escape"
        );
        numeric_text_menu_event(
            &mut host,
            &mut router,
            &context,
            key(KeyCode::Escape, Modifiers::none()),
        );
        assert!(host
            .app_state()
            .active_sequence()
            .expect("Escape")
            .author_state_eq_ignoring_revision(&before));
        assert_eq!(
            host.app_state().authoring_history().expect("history").diagnostics(),
            history
        );
        inspection_focus_by_tab(&mut host, &mut router, entry, &pending);
        numeric_text_menu_event(
            &mut host,
            &mut router,
            &context,
            key(KeyCode::Enter, Modifiers::none()),
        );
        assert_eq!(
            inspection_scope_gain(&host.app_state(), scope_id, processor_id),
            -18.4
        );
        assert!(host
            .app_state()
            .active_sequence()
            .expect("unchanged confirmation")
            .author_state_eq_ignoring_revision(&before));
        assert_eq!(
            host.app_state().authoring_history().expect("history").diagnostics(),
            history
        );
        return;
    }
    for confirmation in 0..2 {
        numeric_text_menu_event(
            &mut host,
            &mut router,
            &context,
            key(KeyCode::Enter, Modifiers::none()),
        );
        assert_eq!(inspection_scope_gain(&host.app_state(), scope_id, processor_id), -30.125,
                "correct local Cut/Paste selection survives menu focus suspension, clipboard failure and empty Paste: {scenario:?}, confirmation={confirmation}");
        assert_eq!(
            host.app_state()
                .authoring_history()
                .expect("history")
                .diagnostics()
                .undo_entries,
            history.undo_entries + 1
        );
    }
    assert!(host.app_state.borrow_mut().undo_timeline().expect("Undo numeric commit"));
    assert!(host
        .app_state()
        .active_sequence()
        .expect("Undo")
        .author_state_eq_ignoring_revision(&before));
}

#[test]
fn scope_rack_numeric_edit_menu_copy_cut_paste_owns_local_text_and_commits_once() {
    assert_numeric_text_menu_ownership(NumericTextMenuScenario::CopyCutPaste);
}

#[test]
fn scope_rack_numeric_edit_menu_clipboard_failure_preserves_selection_without_clip_fallback() {
    assert_numeric_text_menu_ownership(NumericTextMenuScenario::ClipboardFailure);
}

#[test]
fn scope_rack_numeric_edit_menu_disables_unselected_copy_cut_and_empty_paste_preserves_selection() {
    assert_numeric_text_menu_ownership(NumericTextMenuScenario::UnavailableSelectionAndEmptyPaste);
}

#[test]
fn scope_rack_numeric_edit_menu_escape_after_text_cut_paste_has_no_author_history() {
    assert_numeric_text_menu_ownership(NumericTextMenuScenario::CopyCutPasteThenEscape);
}

fn inspection_scope_numeric_entry_id(host: &mut AppUiHost) -> mondrian_ui_core::WidgetId {
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    let slider = inspection_control(
        host.active_root(),
        false,
        mondrian_ui_core::AccessibilityRole::Slider,
        None,
    )
    .expect("unique fixture Scope parameter Slider");
    let tree = WidgetTreeView::new(host.active_root_mut());
    let compound = tree
        .get(tree.parent_id(slider).expect("numeric compound"))
        .expect("numeric compound exists");
    assert_eq!(
        compound.child_count(),
        2,
        "actual numeric compound has a Slider and exact NumberInput"
    );
    let controls = (0..compound.child_count())
        .filter_map(|index| compound.child(index))
        .filter(|child| child.id() != slider && child.can_focus())
        .map(|child| child.id())
        .collect::<Vec<_>>();
    assert_eq!(
        controls.len(),
        1,
        "identify exact sibling for test setup without production label/value identity"
    );
    controls[0]
}

fn inspection_numeric_draft_refresh_check(metadata_refresh: bool, cancel: bool) {
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    let bounds = Rect::new(0.0, 0.0, 1280.0, 1800.0);
    let (mut host, query, calls, started, release) =
        inspection_native_host_fixture("scope-numeric-draft-refresh");
    let mondrian_audio::AudioProcessorInputInspectionTarget::ProcessingScope { scope_id, .. } =
        query.target
    else {
        panic!("Scope");
    };
    TreeWalker::layout(host.active_root_mut(), bounds);
    let entry = inspection_scope_numeric_entry_id(&mut host);
    let pending = PendingUiActions::default();
    let mut router = mondrian_ui_events::EventRouter::new(host.active_root().id());
    inspection_focus_by_tab(&mut host, &mut router, entry, &pending);
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    let before = host.app_state().active_sequence().expect("before draft").clone();
    let history = host.app_state().authoring_history().expect("history").diagnostics();
    let prepares = calls.load(Ordering::SeqCst);
    for event in [
        UiEvent::KeyDown {
            key: mondrian_ui_core::KeyCode::A,
            modifiers: crate::app_ui::test_utils::primary_text_modifiers(),
        },
        UiEvent::TextInput("-20.125".to_owned()),
        UiEvent::KeyDown {
            key: mondrian_ui_core::KeyCode::Home,
            modifiers: Modifiers::none(),
        },
        UiEvent::KeyDown {
            key: mondrian_ui_core::KeyCode::Right,
            modifiers: Modifiers::none(),
        },
        UiEvent::KeyDown {
            key: mondrian_ui_core::KeyCode::Right,
            modifiers: Modifiers::shift(),
        },
    ] {
        inspection_key_event(&mut host, &mut router, &pending, bounds, event);
    }
    assert!(
        host.app_state()
            .active_sequence()
            .expect("local draft")
            .author_state_eq_ignoring_revision(&before),
        "typed text and caret/selection remain local until explicit confirmation"
    );
    assert_eq!(
        host.app_state().authoring_history().expect("history").diagnostics(),
        history
    );
    if metadata_refresh {
        pending.push(
            ProductAction::Audio(AudioProductAction::QueryProcessorInputs(query))
                .into_external_action(),
        );
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        started
            .recv_timeout(Duration::from_secs(5))
            .expect("actual bounded metadata work starts while a numeric draft owns focus");
        release.send(()).expect("publish fresh input metadata");
        crate::app::audio_input_observation::tests::finish(&mut host.app_state.borrow_mut());
        host.mark_dirty();
        host.refresh_if_dirty(bounds);
        assert_eq!(calls.load(Ordering::SeqCst), prepares + 1);
        assert!(matches!(
            host.app_state().audio_processor_input_observation(query),
            crate::app::audio_input_observation::AudioInputObservation::Ready(_)
        ));
        let add_source = Localizer::new(crate::app_ui::localization::AppUiLocale::ZhCn)
            .expect("catalog")
            .text("audio-sidechain-add-source");
        assert!(inspection_control(host.active_root(),false,mondrian_ui_core::AccessibilityRole::Menu,Some(&add_source)).is_some(),"fresh Ready metadata is projected while the numeric draft remains focused; focus cannot indefinitely defer model refresh");
    } else {
        pending.push(
            crate::app::ui_actions::app_shell_preferences_locale_changed_action(
                crate::app_ui::localization::AppUiLocalePreference::EnUs,
            ),
        );
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        let english = Localizer::new(crate::app_ui::localization::AppUiLocale::EnUs)
            .expect("catalog")
            .text("audio-rack-bypass");
        assert!(
            inspection_control(
                host.active_root(),
                false,
                mondrian_ui_core::AccessibilityRole::Checkbox,
                Some(&english)
            )
            .is_some(),
            "actual localized projection changed"
        );
    }
    assert!(host
        .app_state()
        .active_sequence()
        .expect("refresh")
        .author_state_eq_ignoring_revision(&before));
    assert_eq!(
        host.app_state().authoring_history().expect("history").diagnostics(),
        history,
        "metadata/locale refresh is not an author edit"
    );
    if cancel {
        assert!(
            WidgetTreeView::new(host.active_root_mut())
                .get(entry)
                .is_some_and(|widget| widget.accepts_text_input()),
            "the exact enabled numeric owner must still hold its local draft before Escape"
        );
        inspection_key_event(
            &mut host,
            &mut router,
            &pending,
            bounds,
            UiEvent::KeyDown {
                key: mondrian_ui_core::KeyCode::Escape,
                modifiers: Modifiers::none(),
            },
        );
        assert!(host
            .app_state()
            .active_sequence()
            .expect("Escape")
            .author_state_eq_ignoring_revision(&before));
        assert_eq!(
            host.app_state().authoring_history().expect("history").diagnostics(),
            history,
            "Escape discards retained draft without history"
        );
        inspection_focus_by_tab(&mut host, &mut router, entry, &pending);
        inspection_key_event(
            &mut host,
            &mut router,
            &pending,
            bounds,
            UiEvent::KeyDown {
                key: mondrian_ui_core::KeyCode::Enter,
                modifiers: Modifiers::none(),
            },
        );
        assert!(
            host.app_state()
                .active_sequence()
                .expect("fresh baseline")
                .author_state_eq_ignoring_revision(&before),
            "Escape restored the canonical baseline; a later unchanged Enter is a no-op"
        );
        assert_eq!(
            host.app_state().authoring_history().expect("history").diagnostics(),
            history
        );
    } else {
        inspection_key_event(
            &mut host,
            &mut router,
            &pending,
            bounds,
            UiEvent::TextInput("3".to_owned()),
        );
        inspection_key_event(
            &mut host,
            &mut router,
            &pending,
            bounds,
            UiEvent::KeyDown {
                key: mondrian_ui_core::KeyCode::Enter,
                modifiers: Modifiers::none(),
            },
        );
        assert_eq!(inspection_scope_gain(&host.app_state(),scope_id,query.processor_id),-30.125,"refresh retained the raw draft, Home/Right caret and Shift+Right selection; replacing selected 2 with 3 commits exact authored precision");
        assert_eq!(
            host.app_state()
                .authoring_history()
                .expect("history")
                .diagnostics()
                .undo_entries,
            history.undo_entries + 1,
            "one confirmed numeric edit creates one history entry"
        );
        inspection_key_event(
            &mut host,
            &mut router,
            &pending,
            bounds,
            UiEvent::KeyDown {
                key: mondrian_ui_core::KeyCode::Enter,
                modifiers: Modifiers::none(),
            },
        );
        assert_eq!(
            host.app_state()
                .authoring_history()
                .expect("history")
                .diagnostics()
                .undo_entries,
            history.undo_entries + 1,
            "repeated Enter cannot repeat confirmation"
        );
        assert!(host
            .app_state
            .borrow_mut()
            .undo_timeline()
            .expect("Undo one numeric confirmation"));
        assert!(host
            .app_state()
            .active_sequence()
            .expect("Undo")
            .author_state_eq_ignoring_revision(&before));
        assert_eq!(
            host.app_state()
                .authoring_history()
                .expect("history")
                .diagnostics()
                .undo_entries,
            history.undo_entries,
            "Undo consumed only the confirmed edit; refresh and drafting created no extra history"
        );
    }
}

#[test]
fn scope_rack_numeric_draft_survives_locale_refresh_and_commits_once() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    inspection_numeric_draft_refresh_check(false, false);
}

#[test]
fn scope_rack_numeric_draft_survives_native_input_metadata_publication_and_commits_once() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    inspection_numeric_draft_refresh_check(true, false);
}

#[test]
fn scope_rack_numeric_draft_escape_after_locale_or_metadata_refresh_has_no_author_history() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    for metadata in [false, true] {
        inspection_numeric_draft_refresh_check(metadata, true);
    }
}

#[test]
fn scope_rack_numeric_draft_refuses_changed_baseline_schema_deleted_locked_rebound_occurrence_or_session(
) {
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 1800.0);
    for boundary in 0..7 {
        let (mut host, query, _, _, _) =
            inspection_native_host_fixture("scope-numeric-draft-refusal");
        let mondrian_audio::AudioProcessorInputInspectionTarget::ProcessingScope {
            scope_id,
            occurrence,
        } = query.target
        else {
            panic!("Scope");
        };
        TreeWalker::layout(host.active_root_mut(), bounds);
        let entry = inspection_scope_numeric_entry_id(&mut host);
        let pending = PendingUiActions::default();
        let mut router = mondrian_ui_events::EventRouter::new(host.active_root().id());
        inspection_focus_by_tab(&mut host, &mut router, entry, &pending);
        for event in [
            UiEvent::KeyDown {
                key: mondrian_ui_core::KeyCode::A,
                modifiers: crate::app_ui::test_utils::primary_text_modifiers(),
            },
            UiEvent::TextInput("-42.125".to_owned()),
        ] {
            inspection_key_event(&mut host, &mut router, &pending, bounds, event);
        }
        match boundary {
            0 => host
                .app_state
                .borrow_mut()
                .dispatch_action(crate::app::ui_actions::audio_processor_rack_edit_action(
                    mondrian_timeline::AudioProcessorRackEditRequest {
                        address: mondrian_timeline::AudioProcessorRackAddress::ProcessingScope {
                            scope_id,
                        },
                        edit: mondrian_timeline::AudioProcessorRackEdit::SetParameterStaticValue {
                            processor_id: query.processor_id,
                            parameter_id: mondrian_core::ParameterId::new_static(
                                mondrian_timeline::audio::GAIN_DB_PARAMETER_ID,
                            ),
                            value: -11.0,
                        },
                    },
                ))
                .expect("external canonical value edit"),
            1 => {
                // Changed schema fixture; draft admission must use canonical schema identity.
                let mut state = host.app_state.borrow_mut();
                state
                    .active_sequence_mut_uncommitted()
                    .expect("Sequence")
                    .audio_program
                    .processing_scopes
                    .iter_mut()
                    .find(|scope| scope.id == scope_id)
                    .expect("Scope")
                    .processors
                    .processors
                    .iter_mut()
                    .find(|processor| processor.id == query.processor_id)
                    .expect("processor")
                    .parameters
                    .get_mut(&mondrian_core::ParameterId::new_static(
                        mondrian_timeline::audio::GAIN_DB_PARAMETER_ID,
                    ))
                    .expect("parameter")
                    .schema
                    .schema_version += 1;
            }
            2 => host
                .app_state
                .borrow_mut()
                .dispatch_action(crate::app::ui_actions::audio_processor_rack_edit_action(
                    mondrian_timeline::AudioProcessorRackEditRequest {
                        address: mondrian_timeline::AudioProcessorRackAddress::ProcessingScope {
                            scope_id,
                        },
                        edit: mondrian_timeline::AudioProcessorRackEdit::Remove {
                            processor_id: query.processor_id,
                        },
                    },
                ))
                .expect("delete exact draft owner"),
            3 => host
                .app_state
                .borrow_mut()
                .dispatch_action(crate::app::ui_actions::track_set_author_control_action(
                    crate::app::product_action::TrackSetAuthorControlPayload {
                        track_id: occurrence.track_id,
                        control: crate::app::product_action::TrackAuthorControl::Lock,
                        enabled: true,
                    },
                ))
                .expect("lock exact owner"),
            4 => {
                // Changed native binding fixture; actual rebind admission remains native-probe owned.
                let mut state = host.app_state.borrow_mut();
                let processor = state
                    .active_sequence_mut_uncommitted()
                    .expect("Sequence")
                    .audio_program
                    .processing_scopes
                    .iter_mut()
                    .find(|scope| scope.id == scope_id)
                    .expect("Scope")
                    .processors
                    .processors
                    .iter_mut()
                    .find(|processor| processor.id == query.processor_id)
                    .expect("processor");
                let mondrian_timeline::audio::AudioProcessorDefinitionRef::Clap {
                    binary_sha256,
                    ..
                } = &mut processor.definition
                else {
                    panic!("CLAP fixture");
                };
                *binary_sha256 = Some([8; 32]);
            }
            5 => {
                let mut state = host.app_state.borrow_mut();
                let other = state.active_sequence().expect("Sequence").audio_tracks[0]
                    .clips
                    .iter()
                    .find(|clip| clip.id != occurrence.clip_id)
                    .expect("other materialization")
                    .id;
                state.selection.selected_clips = vec![crate::app::SelectedClipRef {
                    track_id: occurrence.track_id,
                    clip_id: other,
                    is_video_track: false,
                }];
            }
            6 => {
                let mut state = host.app_state.borrow_mut();
                let same_ids = state.active_sequence().expect("Sequence").clone();
                state.test_set_sequence(None);
                state.test_set_sequence(Some(same_ids));
            }
            _ => unreachable!(),
        }
        host.mark_dirty();
        host.refresh_if_dirty(bounds);
        assert!(
            WidgetTreeView::new(host.active_root_mut()).get(entry).is_none(),
            "boundary {boundary}: invalid draft cannot keep the old input identity"
        );
        let after_boundary = host.app_state().active_sequence().expect("live owner").clone();
        let history = host.app_state().authoring_history().expect("history").diagnostics();
        inspection_key_event(
            &mut host,
            &mut router,
            &pending,
            bounds,
            UiEvent::KeyDown {
                key: mondrian_ui_core::KeyCode::Enter,
                modifiers: Modifiers::none(),
            },
        );
        assert!(host.app_state().active_sequence().expect("late confirmation").author_state_eq_ignoring_revision(&after_boundary),"boundary {boundary}: late Enter cannot overwrite a current value or transfer the draft");
        assert_eq!(
            host.app_state().authoring_history().expect("history").diagnostics(),
            history
        );
    }
}

#[derive(Clone, Copy, Debug)]
enum NumericLocalHistoryScenario {
    ConfirmThenAuthorUndo,
    Escape,
    LocaleRefresh,
    MetadataRefresh,
}

fn numeric_local_history_text(host: &mut AppUiHost, owner: mondrian_ui_core::WidgetId) -> String {
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    let tree = WidgetTreeView::new(host.active_root_mut());
    let value = tree
        .get(owner)
        .expect("exact live numeric history owner")
        .accessibility()
        .expect("numeric text accessibility")
        .value;
    let Some(mondrian_ui_core::AccessibilityValue::Text(text)) = value else {
        panic!("numeric text value");
    };
    text
}

fn assert_numeric_local_history(scenario: NumericLocalHistoryScenario) {
    use mondrian_ui_core::{shortcut::ShortcutBinding, KeyCode};
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 1800.0);
    let refresh = matches!(
        scenario,
        NumericLocalHistoryScenario::LocaleRefresh | NumericLocalHistoryScenario::MetadataRefresh
    );
    let (mut host, scope_id, processor_id, metadata) = if refresh {
        let (host, query, calls, started, release) =
            inspection_native_host_fixture("numeric-local-history-refresh");
        let mondrian_audio::AudioProcessorInputInspectionTarget::ProcessingScope {
            scope_id, ..
        } = query.target
        else {
            panic!("Scope")
        };
        (
            host,
            scope_id,
            query.processor_id,
            Some((query, calls, started, release)),
        )
    } else {
        let (host, scope_id, processor_id) =
            inspection_host_fixture("numeric-local-history-confirm");
        (Box::new(host), scope_id, processor_id, None)
    };
    if !refresh {
        let clip_id = host.app_state().selection.selected_clips[0].clip_id;
        host.app_state
            .borrow_mut()
            .dispatch_action(Action::NudgeClip { clip_id, delta_frames: 1 })
            .expect("seed an unrelated real Clip edit before numeric text ownership");
        host.mark_dirty();
        host.refresh_if_dirty(bounds);
    }
    TreeWalker::layout(host.active_root_mut(), bounds);
    let entry = inspection_scope_numeric_entry_id(&mut host);
    let platform = NumericTextClipboardPlatform::default();
    let pending = PendingUiActions::default();
    let emitted = std::cell::RefCell::new(Vec::new());
    let context = NumericTextMenuContext {
        pending: &pending,
        platform: &platform,
        emitted: &emitted,
        bounds,
    };
    let mut router = mondrian_ui_events::EventRouter::with_platform(
        host.active_root().id(),
        Box::new(platform.clone()),
    );
    let primary = crate::app_ui::test_utils::primary_text_modifiers();
    let redo = Modifiers { shift: true, ..primary };
    router
        .shortcut_manager_mut()
        .register_global(ShortcutBinding::new(KeyCode::Z, primary), Action::Undo);
    router
        .shortcut_manager_mut()
        .register_global(ShortcutBinding::new(KeyCode::Z, redo), Action::Redo);
    inspection_focus_by_tab(&mut host, &mut router, entry, &pending);
    host.drain_pending_actions(&pending, bounds, &platform);
    let before = host.app_state().active_sequence().expect("before local typing").clone();
    let generation = host.app_state().project_author_generation();
    let history = host.app_state().authoring_history().expect("history").diagnostics();
    let baseline = numeric_local_history_text(&mut host, entry);
    let key = |key, modifiers| UiEvent::KeyDown { key, modifiers };
    for event in [
        key(KeyCode::A, primary),
        UiEvent::TextInput("-20.125".to_owned()),
    ] {
        numeric_text_menu_event(&mut host, &mut router, &context, event);
    }
    assert_eq!(numeric_local_history_text(&mut host, entry), "-20.125");
    if refresh {
        if matches!(scenario, NumericLocalHistoryScenario::MetadataRefresh) {
            let (query, calls, started, release) =
                metadata.as_ref().expect("native refresh fixture");
            let prepares = calls.load(Ordering::SeqCst);
            pending.push(
                ProductAction::Audio(AudioProductAction::QueryProcessorInputs(*query))
                    .into_external_action(),
            );
            host.drain_pending_actions(&pending, bounds, &platform);
            started
                .recv_timeout(Duration::from_secs(5))
                .expect("actual metadata request starts with local text history");
            release.send(()).expect("complete metadata query");
            crate::app::audio_input_observation::tests::finish(&mut host.app_state.borrow_mut());
            host.mark_dirty();
            host.refresh_if_dirty(bounds);
            assert_eq!(calls.load(Ordering::SeqCst), prepares + 1);
            let add = Localizer::new(crate::app_ui::localization::AppUiLocale::ZhCn)
                .expect("catalog")
                .text("audio-sidechain-add-source");
            assert!(
                inspection_control(
                    host.active_root(),
                    false,
                    mondrian_ui_core::AccessibilityRole::Menu,
                    Some(&add)
                )
                .is_some(),
                "fresh metadata is actually projected while owned local history is retained"
            );
        } else {
            pending.push(
                crate::app::ui_actions::app_shell_preferences_locale_changed_action(
                    crate::app_ui::localization::AppUiLocalePreference::EnUs,
                ),
            );
            host.drain_pending_actions(&pending, bounds, &platform);
            let bypass = Localizer::new(crate::app_ui::localization::AppUiLocale::EnUs)
                .expect("catalog")
                .text("audio-rack-bypass");
            assert!(
                inspection_control(
                    host.active_root(),
                    false,
                    mondrian_ui_core::AccessibilityRole::Checkbox,
                    Some(&bypass)
                )
                .is_some(),
                "the actual current projection has changed locale"
            );
        }
        TreeWalker::layout(host.active_root_mut(), bounds);
    }
    for (modifiers, expected) in [
        (primary, baseline.as_str()),
        (redo, "-20.125"),
        (primary, baseline.as_str()),
        (redo, "-20.125"),
    ] {
        assert_eq!(
            numeric_text_menu_event(&mut host, &mut router, &context, key(KeyCode::Z, modifiers)),
            EventResult::Handled
        );
        assert!(host.app_state().active_sequence().expect("local Undo/Redo").author_state_eq_ignoring_revision(&before), "local Undo/Redo cannot commit a numeric draft or undo the prior Clip edit: {scenario:?}");
        assert_eq!(host.app_state().project_author_generation(), generation, "a commit followed by author Undo would conceal a wrong value but advance author generation");
        assert_eq!(
            host.app_state().authoring_history().expect("local history").diagnostics(),
            history
        );
        assert!(
            !emitted
                .borrow()
                .iter()
                .any(|action| matches!(action, Action::Undo | Action::Redo)),
            "owned text history must not emit author Undo/Redo"
        );
        assert_eq!(numeric_local_history_text(&mut host, entry), expected);
    }
    if matches!(scenario, NumericLocalHistoryScenario::Escape) {
        numeric_text_menu_event(
            &mut host,
            &mut router,
            &context,
            key(KeyCode::Escape, Modifiers::none()),
        );
        inspection_focus_by_tab(&mut host, &mut router, entry, &pending);
        numeric_text_menu_event(
            &mut host,
            &mut router,
            &context,
            key(KeyCode::Enter, Modifiers::none()),
        );
        assert!(host
            .app_state()
            .active_sequence()
            .expect("Escape")
            .author_state_eq_ignoring_revision(&before));
        assert_eq!(host.app_state().project_author_generation(), generation);
        assert_eq!(
            host.app_state().authoring_history().expect("Escape").diagnostics(),
            history
        );
        assert_eq!(
            inspection_scope_gain(&host.app_state(), scope_id, processor_id),
            -18.4
        );
        return;
    }
    for _ in 0..2 {
        numeric_text_menu_event(
            &mut host,
            &mut router,
            &context,
            key(KeyCode::Enter, Modifiers::none()),
        );
        assert_eq!(
            inspection_scope_gain(&host.app_state(), scope_id, processor_id),
            -20.125
        );
        assert_eq!(host.app_state().project_author_generation(), generation + 1);
        assert_eq!(
            host.app_state()
                .authoring_history()
                .expect("confirmed")
                .diagnostics()
                .undo_entries,
            history.undo_entries + 1
        );
    }
    numeric_text_menu_event(&mut host, &mut router, &context, key(KeyCode::Z, primary));
    assert!(
        host.app_state()
            .active_sequence()
            .expect("author Undo after Enter")
            .author_state_eq_ignoring_revision(&before),
        "confirmed numeric entry creates exactly one author Undo and retains the prior Clip edit"
    );
    assert_eq!(host.app_state().project_author_generation(), generation + 2);
    assert_eq!(
        host.app_state()
            .authoring_history()
            .expect("author Undo")
            .diagnostics()
            .undo_entries,
        history.undo_entries
    );
    assert_eq!(
        emitted.borrow().iter().filter(|action| matches!(action, Action::Undo)).count(),
        1
    );
}

#[test]
fn scope_rack_numeric_local_history_does_not_undo_clip_and_enter_releases_author_undo() {
    assert_numeric_local_history(NumericLocalHistoryScenario::ConfirmThenAuthorUndo);
}
#[test]
fn scope_rack_numeric_local_history_escape_discards_draft_without_author_history() {
    assert_numeric_local_history(NumericLocalHistoryScenario::Escape);
}
#[test]
fn scope_rack_numeric_local_history_survives_actual_locale_projection() {
    assert_numeric_local_history(NumericLocalHistoryScenario::LocaleRefresh);
}
#[test]
fn scope_rack_numeric_local_history_survives_actual_native_metadata_projection() {
    assert_numeric_local_history(NumericLocalHistoryScenario::MetadataRefresh);
}

#[test]
fn scope_rack_numeric_keyboard_unselected_clipboard_chords_own_draft_with_global_bindings() {
    use mondrian_ui_core::{shortcut::ShortcutBinding, widget::EditCommand, KeyCode};
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 1800.0);
    for customized in [false, true] {
        let (mut host, scope_id, processor_id) =
            inspection_host_fixture("numeric-unselected-clipboard");
        TreeWalker::layout(host.active_root_mut(), bounds);
        let entry = inspection_scope_numeric_entry_id(&mut host);
        let clip_id = host.app_state().selection.selected_clips[0].clip_id;
        let pending = PendingUiActions::default();
        let platform = NumericTextClipboardPlatform::default();
        let emitted = std::cell::RefCell::new(Vec::new());
        let context = NumericTextMenuContext {
            pending: &pending,
            platform: &platform,
            emitted: &emitted,
            bounds,
        };
        let primary = crate::app_ui::test_utils::primary_text_modifiers();
        let mut router = mondrian_ui_events::EventRouter::with_platform(
            host.active_root().id(),
            Box::new(platform.clone()),
        );
        for (key, action) in [(KeyCode::C, Action::Copy), (KeyCode::X, Action::Cut)] {
            let action = if customized {
                Action::NudgeClip { clip_id, delta_frames: 1 }
            } else {
                action
            };
            router
                .shortcut_manager_mut()
                .register_global(ShortcutBinding::new(key, primary), action);
        }
        inspection_focus_by_tab(&mut host, &mut router, entry, &pending);
        host.drain_pending_actions(&pending, bounds, &platform);
        let before = host.app_state().active_sequence().expect("before keyboard text copy").clone();
        let generation = host.app_state().project_author_generation();
        let history = host.app_state().authoring_history().expect("history").diagnostics();
        for event in [
            UiEvent::KeyDown { key: KeyCode::A, modifiers: primary },
            UiEvent::TextInput("-20.125".to_owned()),
        ] {
            numeric_text_menu_event(&mut host, &mut router, &context, event);
        }
        for key in [KeyCode::C, KeyCode::X] {
            assert_eq!(
                numeric_text_menu_event(
                    &mut host,
                    &mut router,
                    &context,
                    UiEvent::KeyDown { key, modifiers: primary }
                ),
                EventResult::Handled
            );
            assert!(host.app_state().active_sequence().expect("no-op text clipboard").author_state_eq_ignoring_revision(&before), "focused unselected text copy/cut must not confirm the draft or operate on the selected Clip, customized={customized}");
            assert_eq!(host.app_state().project_author_generation(), generation);
            assert_eq!(
                host.app_state().authoring_history().expect("no-op text command").diagnostics(),
                history
            );
            assert_eq!(
                inspection_scope_gain(&host.app_state(), scope_id, processor_id),
                -18.4
            );
            assert!(emitted.borrow().is_empty(), "the primitive must consume its exact text chord before any parent or global binding");
        }
        use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
        let tree = WidgetTreeView::new(host.active_root_mut());
        let input = tree.get(entry).expect("still focused numeric owner");
        assert_eq!(input.edit_command_available(EditCommand::Copy), Some(false));
        assert_eq!(input.edit_command_available(EditCommand::Cut), Some(false));
        assert!(platform.state.lock().expect("clipboard").writes.is_empty());
        assert_eq!(host.app_state().active_clipboard_kind(), None);
    }
}

#[test]
fn scope_rack_numeric_large_paste_history_exhaustion_keeps_draft_owned_until_confirmation() {
    use mondrian_ui_core::{shortcut::ShortcutBinding, KeyCode};
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 1800.0);
    let (mut host, scope_id, processor_id) = inspection_host_fixture("numeric-large-paste-history");
    let clip_id = host.app_state().selection.selected_clips[0].clip_id;
    host.app_state
        .borrow_mut()
        .dispatch_action(Action::NudgeClip { clip_id, delta_frames: 1 })
        .expect("seed real prior Clip Undo");
    host.mark_dirty();
    host.refresh_if_dirty(bounds);
    TreeWalker::layout(host.active_root_mut(), bounds);
    let entry = inspection_scope_numeric_entry_id(&mut host);
    let pending = PendingUiActions::default();
    let platform = NumericTextClipboardPlatform::default();
    let emitted = std::cell::RefCell::new(Vec::new());
    let context = NumericTextMenuContext {
        pending: &pending,
        platform: &platform,
        emitted: &emitted,
        bounds,
    };
    let primary = crate::app_ui::test_utils::primary_text_modifiers();
    let key = |key| UiEvent::KeyDown { key, modifiers: primary };
    let mut router = mondrian_ui_events::EventRouter::with_platform(
        host.active_root().id(),
        Box::new(platform.clone()),
    );
    router
        .shortcut_manager_mut()
        .register_global(ShortcutBinding::new(KeyCode::Z, primary), Action::Undo);
    inspection_focus_by_tab(&mut host, &mut router, entry, &pending);
    host.drain_pending_actions(&pending, bounds, &platform);
    let before = host.app_state().active_sequence().expect("before Paste").clone();
    let generation = host.app_state().project_author_generation();
    let history = host
        .app_state()
        .authoring_history()
        .expect("before Paste history")
        .diagnostics();
    // Twenty real 512 KiB replacement Pasts require more than 16 MiB of full
    // before/after history but keep the live text field itself only 512 KiB.
    let suffix = "x".repeat(512 * 1024);
    for index in 0..20 {
        let draft = format!("paste {index:02}:{suffix}");
        platform.state.lock().expect("clipboard").text = Some(draft.clone());
        numeric_text_menu_event(&mut host, &mut router, &context, key(KeyCode::A));
        numeric_text_menu_event(&mut host, &mut router, &context, key(KeyCode::V));
        assert_eq!(
            numeric_local_history_text(&mut host, entry),
            draft,
            "memory policy must not truncate the current text draft"
        );
    }
    {
        use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
        let tree = WidgetTreeView::new(host.active_root_mut());
        let retained = tree
            .get(entry)
            .expect("same enabled draft owner")
            .control_inspection_state()
            .expect("admitted draft");
        let numeric = retained.numeric_input.expect("numeric history");
        let history = &numeric.draft.history;
        assert!(
            history.entries.len() < 20,
            "the byte budget, independently of the 100-entry budget, evicts oldest snapshots"
        );
        assert!(history.entries.len() <= mondrian_ui_core::widget::TEXT_INPUT_HISTORY_MAX_ENTRIES);
        assert!(
            history
                .entries
                .iter()
                .map(|entry| entry.text_before.capacity() + entry.text_after.capacity())
                .sum::<usize>()
                <= mondrian_ui_core::widget::TEXT_INPUT_HISTORY_MAX_BYTES
        );
        assert!(
            history.owns_input,
            "history eviction must preserve local key ownership"
        );
    }
    for _ in 0..25 {
        numeric_text_menu_event(&mut host, &mut router, &context, key(KeyCode::Z));
        assert!(host
            .app_state()
            .active_sequence()
            .expect("owned Undo")
            .author_state_eq_ignoring_revision(&before));
        assert_eq!(host.app_state().project_author_generation(), generation);
        assert_eq!(
            host.app_state().authoring_history().expect("no author Undo").diagnostics(),
            history
        );
        assert!(
            emitted.borrow().is_empty(),
            "eviction/exhaustion cannot transfer local Undo to Clip history"
        );
    }
    numeric_text_menu_event(&mut host, &mut router, &context, key(KeyCode::A));
    numeric_text_menu_event(
        &mut host,
        &mut router,
        &context,
        UiEvent::TextInput("-20.125".to_owned()),
    );
    numeric_text_menu_event(
        &mut host,
        &mut router,
        &context,
        UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
    );
    assert_eq!(
        inspection_scope_gain(&host.app_state(), scope_id, processor_id),
        -20.125
    );
    assert_eq!(host.app_state().project_author_generation(), generation + 1);
    numeric_text_menu_event(&mut host, &mut router, &context, key(KeyCode::Z));
    assert!(host
        .app_state()
        .active_sequence()
        .expect("confirmed author Undo")
        .author_state_eq_ignoring_revision(&before));
    assert_eq!(host.app_state().project_author_generation(), generation + 2);
    assert_eq!(
        emitted.borrow().iter().filter(|action| matches!(action, Action::Undo)).count(),
        1
    );
}

fn rack_static_gesture_control_key(host: &mut AppUiHost, id: mondrian_ui_core::WidgetId) -> String {
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    WidgetTreeView::new(host.active_root_mut())
        .get(id)
        .expect("actual Rack slider")
        .control_inspection_state()
        .expect("explicit parameter owner")
        .key
}

fn rack_static_gesture_find_owner(
    widget: &dyn Widget,
    key: &str,
) -> Option<mondrian_ui_core::WidgetId> {
    if widget.control_inspection_state().is_some_and(|state| state.key == key) {
        return Some(widget.id());
    }
    (0..widget.child_count()).find_map(|index| {
        widget.child(index).and_then(|child| rack_static_gesture_find_owner(child, key))
    })
}

fn rack_static_gesture_pointer_positions(
    host: &mut AppUiHost,
    id: mondrian_ui_core::WidgetId,
    bounds: Rect,
) -> [Point; 3] {
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    let tree = WidgetTreeView::new(host.active_root_mut());
    let slider = tree.get(id).expect("actual laid out parameter slider");
    let first = (0..bounds.height as usize)
        .step_by(4)
        .find_map(|y| {
            (0..bounds.width as usize).step_by(4).find_map(|x| {
                let point = Point::new(bounds.x + x as f32, bounds.y + y as f32);
                (slider.hit_test(point)
                    && mondrian_ui_events::hit_test::hit_test_deepest(&tree, point) == Some(id))
                .then_some(point)
            })
        })
        .expect("actual root hit path must expose the Slider inside every ancestor hit-test clip");
    let xs = (0..bounds.width as usize)
        .filter_map(|x| {
            let point = Point::new(bounds.x + x as f32, first.y + 2.0);
            (slider.hit_test(point)
                && mondrian_ui_events::hit_test::hit_test_deepest(&tree, point) == Some(id))
            .then_some(point.x)
        })
        .collect::<Vec<_>>();
    let left = *xs.first().expect("left hit edge");
    let right = *xs.last().expect("right hit edge");
    assert!(right > left, "actual root-layout slider needs distinct hit positions: first={first:?}, left={left}, right={right}, root={bounds:?}");
    let positions =
        [0.25, 0.5, 0.75].map(|ratio| Point::new(left + (right - left) * ratio, first.y + 2.0));
    for position in positions {
        assert_eq!(mondrian_ui_events::hit_test::hit_test_deepest(&tree, position), Some(id),
                "actual root admits the intended pointer target through every ancestor clip, position={position:?}, first={first:?}, left={left}, right={right}, root={bounds:?}");
    }
    positions
}

#[test]
fn rack_static_gesture_live_drag_commits_one_undo_and_exact_redo_through_host() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 2560.0, 1800.0);
    let (mut host, scope_id, processor_id) = inspection_host_fixture("rack-static-drag-undo");
    TreeWalker::layout(host.active_root_mut(), bounds);
    let slider = inspection_control(
        host.active_root(),
        false,
        mondrian_ui_core::AccessibilityRole::Slider,
        None,
    )
    .expect("fixture Gain slider");
    let positions = rack_static_gesture_pointer_positions(&mut host, slider, bounds);
    let original = host.app_state().active_sequence().expect("origin").clone();
    let history = host.app_state().authoring_history().expect("history").diagnostics();
    let pending = PendingUiActions::default();
    let mut router = mondrian_ui_events::EventRouter::new(host.active_root().id());
    inspection_key_event(
        &mut host,
        &mut router,
        &pending,
        bounds,
        UiEvent::MouseDown {
            position: positions[0],
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
    );
    assert_eq!(
        router.captured(),
        Some(slider),
        "actual root owns pointer capture"
    );
    let first = inspection_scope_gain(&host.app_state(), scope_id, processor_id);
    assert_ne!(
        first.to_bits(),
        (-18.4_f64).to_bits(),
        "pointer down publishes a real canonical preview edit"
    );
    for position in [positions[1], positions[2]] {
        let before = inspection_scope_gain(&host.app_state(), scope_id, processor_id);
        inspection_key_event(
            &mut host,
            &mut router,
            &pending,
            bounds,
            UiEvent::MouseMove { position, modifiers: Modifiers::none() },
        );
        assert!(inspection_scope_gain(&host.app_state(),scope_id,processor_id)>before,"each pointer update reaches the canonical parameter, without losing capture on model dirtiness");
        assert_eq!(router.captured(), Some(slider));
    }
    inspection_key_event(
        &mut host,
        &mut router,
        &pending,
        bounds,
        UiEvent::MouseUp {
            position: positions[2],
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
    );
    assert!(router.captured().is_none());
    let completed = host.app_state().active_sequence().expect("completed drag").clone();
    assert_eq!(
        host.app_state()
            .authoring_history()
            .expect("history")
            .diagnostics()
            .undo_entries,
        history.undo_entries + 1,
        "one pointer gesture must create exactly one author Undo entry"
    );
    assert!(host.app_state.borrow_mut().undo_timeline().expect("Undo drag"));
    assert!(
        host.app_state()
            .active_sequence()
            .expect("Undo")
            .author_state_eq_ignoring_revision(&original),
        "one Undo restores the pointer-down baseline, not only the last move"
    );
    assert!(host.app_state.borrow_mut().redo_timeline().expect("Redo drag"));
    assert!(host
        .app_state()
        .active_sequence()
        .expect("Redo")
        .author_state_eq_ignoring_revision(&completed));
}

#[test]
fn rack_static_gesture_second_drag_escape_preserves_fresh_start_and_history() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 2560.0, 1800.0);
    let (mut host, scope_id, processor_id) = inspection_host_fixture("rack-static-drag-cancel");
    TreeWalker::layout(host.active_root_mut(), bounds);
    let slider = inspection_control(
        host.active_root(),
        false,
        mondrian_ui_core::AccessibilityRole::Slider,
        None,
    )
    .expect("fixture Gain slider");
    let key = rack_static_gesture_control_key(&mut host, slider);
    let positions = rack_static_gesture_pointer_positions(&mut host, slider, bounds);
    let original = host.app_state().active_sequence().expect("origin").clone();
    let pending = PendingUiActions::default();
    let mut router = mondrian_ui_events::EventRouter::new(host.active_root().id());
    for event in [
        UiEvent::MouseDown {
            position: positions[0],
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::MouseMove {
            position: positions[2],
            modifiers: Modifiers::none(),
        },
        UiEvent::MouseUp {
            position: positions[2],
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
    ] {
        inspection_key_event(&mut host, &mut router, &pending, bounds, event);
    }
    let first = host.app_state().active_sequence().expect("first commit").clone();
    let first_gain = inspection_scope_gain(&host.app_state(), scope_id, processor_id);
    let history = host
        .app_state()
        .authoring_history()
        .expect("history after first drag")
        .diagnostics();
    let next = rack_static_gesture_find_owner(host.active_root(), &key)
        .expect("fresh same semantic owner");
    let positions = rack_static_gesture_pointer_positions(&mut host, next, bounds);
    for event in [
        UiEvent::MouseDown {
            position: positions[0],
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::MouseMove {
            position: positions[1],
            modifiers: Modifiers::none(),
        },
    ] {
        inspection_key_event(&mut host, &mut router, &pending, bounds, event);
    }
    assert_ne!(
        inspection_scope_gain(&host.app_state(), scope_id, processor_id).to_bits(),
        first_gain.to_bits(),
        "second live draft really changes the parameter"
    );
    inspection_key_event(
        &mut host,
        &mut router,
        &pending,
        bounds,
        UiEvent::KeyDown {
            key: mondrian_ui_core::KeyCode::Escape,
            modifiers: Modifiers::none(),
        },
    );
    assert!(router.captured().is_none());
    assert!(host.app_state().active_sequence().expect("Escape").author_state_eq_ignoring_revision(&first),"Escape restores this drag's exact fresh author start, not the first widget construction value");
    assert_eq!(
        host.app_state().authoring_history().expect("Escape history").diagnostics(),
        history,
        "canceling the second drag creates no author history and preserves redo state"
    );
    assert!(host.app_state.borrow_mut().undo_timeline().expect("Undo only first drag"));
    assert!(host
        .app_state()
        .active_sequence()
        .expect("Undo")
        .author_state_eq_ignoring_revision(&original));
}

#[test]
fn rack_static_gesture_queued_begin_refuses_deleted_locked_rebound_schema_occurrence_or_session() {
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 2560.0, 3600.0);
    for boundary in 0..6 {
        let (mut host, query, _, _, _) =
            inspection_native_host_fixture("rack-static-queued-refusal");
        let mondrian_audio::AudioProcessorInputInspectionTarget::ProcessingScope {
            scope_id,
            occurrence,
        } = query.target
        else {
            panic!("Scope fixture")
        };
        let second_address = {
            let mut state = host.app_state.borrow_mut();
            let sequence = state.active_sequence_mut_uncommitted().expect("Sequence");
            let clip = sequence.find_clip_mut(occurrence.clip_id).expect("owning Clip");
            let second = mondrian_timeline::audio::AudioComponentEdit::media(
                mondrian_core::AudioSourceComponentId::new(),
                scope_id,
            );
            let address = mondrian_timeline::AudioComponentAddress {
                track_id: occurrence.track_id,
                clip_id: occurrence.clip_id,
                edit_id: second.id,
            };
            clip.audio_components.push(second);
            let sequence_id = sequence.id;
            state
                .selection
                .audio_scope_occurrences
                .insert((sequence_id, scope_id), occurrence);
            address
        };
        host.mark_dirty();
        host.refresh_if_dirty(bounds);
        let slider = inspection_control(
            host.active_root(),
            false,
            mondrian_ui_core::AccessibilityRole::Slider,
            None,
        )
        .expect("native Gain slider");
        let positions = rack_static_gesture_pointer_positions(&mut host, slider, bounds);
        let pending = PendingUiActions::default();
        let mut router = mondrian_ui_events::EventRouter::new(host.active_root().id());
        router.route(
            UiEvent::MouseDown {
                position: positions[0],
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut WidgetTreeView::new(host.active_root_mut()),
            &|action| pending.push(action),
        );
        assert_eq!(router.captured(), Some(slider));
        match boundary {
            0 => host
                .app_state
                .borrow_mut()
                .dispatch_action(crate::app::ui_actions::audio_processor_rack_edit_action(
                    mondrian_timeline::AudioProcessorRackEditRequest {
                        address: mondrian_timeline::AudioProcessorRackAddress::ProcessingScope {
                            scope_id,
                        },
                        edit: mondrian_timeline::AudioProcessorRackEdit::Remove {
                            processor_id: query.processor_id,
                        },
                    },
                ))
                .expect("delete"),
            1 => host
                .app_state
                .borrow_mut()
                .dispatch_action(crate::app::ui_actions::track_set_author_control_action(
                    crate::app::product_action::TrackSetAuthorControlPayload {
                        track_id: occurrence.track_id,
                        control: crate::app::product_action::TrackAuthorControl::Lock,
                        enabled: true,
                    },
                ))
                .expect("lock"),
            2 | 3 => {
                let mut state = host.app_state.borrow_mut();
                let processor = state
                    .active_sequence_mut_uncommitted()
                    .expect("Sequence")
                    .audio_program
                    .processing_scopes
                    .iter_mut()
                    .find(|scope| scope.id == scope_id)
                    .expect("Scope")
                    .processors
                    .processors
                    .iter_mut()
                    .find(|processor| processor.id == query.processor_id)
                    .expect("processor");
                if boundary == 2 {
                    let mondrian_timeline::audio::AudioProcessorDefinitionRef::Clap {
                        binary_sha256,
                        ..
                    } = &mut processor.definition
                    else {
                        panic!("CLAP fixture")
                    };
                    *binary_sha256 = Some([8; 32]);
                } else {
                    processor
                        .parameters
                        .get_mut(&mondrian_core::ParameterId::new_static(
                            mondrian_timeline::audio::GAIN_DB_PARAMETER_ID,
                        ))
                        .expect("parameter")
                        .schema
                        .schema_version += 1;
                }
            }
            4 => {
                let sequence_id = host.app_state().active_sequence().expect("Sequence").id;
                host.app_state
                    .borrow_mut()
                    .dispatch_action(
                        ProductAction::Audio(AudioProductAction::SelectScopeOccurrence(
                            crate::app::product_action::AudioScopeOccurrencePayload {
                                sequence_id,
                                scope_id,
                                address: second_address,
                            },
                        ))
                        .into_external_action(),
                    )
                    .expect(
                        "choose another materialization of the same Scope within the same Clip",
                    );
            }
            5 => {
                let mut state = host.app_state.borrow_mut();
                let same = state.active_sequence().expect("Sequence").clone();
                state.test_set_sequence(None);
                state.test_set_sequence(Some(same));
            }
            _ => unreachable!(),
        }
        let before = host.app_state().active_sequence().expect("new owner").clone();
        let history = host.app_state().authoring_history().expect("new history").diagnostics();
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        assert!(host.app_state().active_sequence().expect("refused stale begin").author_state_eq_ignoring_revision(&before),"boundary {boundary}: an already queued pointer down must not write the invalid or replacement owner");
        assert_eq!(
            host.app_state().authoring_history().expect("history").diagnostics(),
            history,
            "boundary {boundary}: stale begin creates no author history"
        );
        for event in [
            UiEvent::MouseMove {
                position: positions[2],
                modifiers: Modifiers::none(),
            },
            UiEvent::KeyDown {
                key: mondrian_ui_core::KeyCode::Escape,
                modifiers: Modifiers::none(),
            },
            UiEvent::MouseUp {
                position: positions[2],
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
        ] {
            inspection_key_event(&mut host, &mut router, &pending, bounds, event);
        }
        assert!(host.app_state().active_sequence().expect("late events").author_state_eq_ignoring_revision(&before),"boundary {boundary}: stale pointer/cancel events cannot transfer onto a replacement owner");
        assert_eq!(
            host.app_state().authoring_history().expect("history").diagnostics(),
            history
        );
        assert!(router.captured().is_none());
        assert!(WidgetTreeView::new(host.active_root_mut()).get(slider).is_none());
    }
}

fn numeric_peer_number_text(host: &mut AppUiHost, id: mondrian_ui_core::WidgetId) -> String {
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    let node = WidgetTreeView::new(host.active_root_mut())
        .get(id)
        .expect("live peer input belongs to the retained pair")
        .accessibility()
        .expect("numeric peer metadata");
    let Some(mondrian_ui_core::AccessibilityValue::Text(text)) = node.value else {
        panic!("numeric peer must expose the same raw text it paints");
    };
    text
}

#[test]
fn numeric_peer_rack_live_pointer_readout_tracks_exact_author_value_and_fresh_cancel_start() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 2560.0, 1800.0);
    let (mut host, scope_id, processor_id) = inspection_host_fixture("numeric-peer-live-readout");
    TreeWalker::layout(host.active_root_mut(), bounds);
    // Capture the numeric peer before any coordinate changes. The fixture's
    // initial gain finder is only valid for the initial canonical value.
    let input = inspection_scope_numeric_entry_id(&mut host);
    let input_key = rack_static_gesture_control_key(&mut host, input);
    let slider = inspection_control(
        host.active_root(),
        false,
        mondrian_ui_core::AccessibilityRole::Slider,
        None,
    )
    .expect("actual Gain slider");
    let slider_key = rack_static_gesture_control_key(&mut host, slider);
    assert_eq!(
        numeric_peer_number_text(&mut host, input)
            .parse::<f64>()
            .expect("initial numeric text")
            .to_bits(),
        inspection_scope_gain(&host.app_state(), scope_id, processor_id).to_bits()
    );
    let positions = rack_static_gesture_pointer_positions(&mut host, slider, bounds);
    let initial = host.app_state().active_sequence().expect("initial author state").clone();
    let history = host.app_state().authoring_history().expect("initial history").diagnostics();
    let pending = PendingUiActions::default();
    let mut router = mondrian_ui_events::EventRouter::new(host.active_root().id());
    for event in [
        UiEvent::MouseDown {
            position: positions[0],
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::MouseMove {
            position: positions[1],
            modifiers: Modifiers::none(),
        },
        UiEvent::MouseMove {
            position: positions[2],
            modifiers: Modifiers::none(),
        },
    ] {
        inspection_key_event(&mut host, &mut router, &pending, bounds, event);
        assert_eq!(
            router.captured(),
            Some(slider),
            "same product control retains real pointer capture"
        );
        let author = inspection_scope_gain(&host.app_state(), scope_id, processor_id);
        assert_ne!(
            author.to_bits(),
            (-18.4_f64).to_bits(),
            "real live author edit"
        );
        let text = numeric_peer_number_text(&mut host, input);
        assert_eq!(text.parse::<f64>().expect("peer displays a numeric value").to_bits(), author.to_bits(),
                "while dragging, the actual adjacent NumberInput must display the current exact authored scalar, text={text}");
    }
    inspection_key_event(
        &mut host,
        &mut router,
        &pending,
        bounds,
        UiEvent::MouseUp {
            position: positions[2],
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
    );
    let first = host.app_state().active_sequence().expect("first drag author state").clone();
    let first_gain = inspection_scope_gain(&host.app_state(), scope_id, processor_id);
    let committed_history =
        host.app_state().authoring_history().expect("first drag history").diagnostics();
    assert_eq!(committed_history.undo_entries, history.undo_entries + 1);
    let slider = rack_static_gesture_find_owner(host.active_root(), &slider_key)
        .expect("fresh same-owner slider");
    let input = rack_static_gesture_find_owner(host.active_root(), &input_key)
        .expect("fresh same-owner numeric peer");
    let positions = rack_static_gesture_pointer_positions(&mut host, slider, bounds);
    for event in [
        UiEvent::MouseDown {
            position: positions[0],
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::MouseMove {
            position: positions[1],
            modifiers: Modifiers::none(),
        },
    ] {
        inspection_key_event(&mut host, &mut router, &pending, bounds, event);
        assert_eq!(router.captured(), Some(slider));
        let author = inspection_scope_gain(&host.app_state(), scope_id, processor_id);
        assert_ne!(author.to_bits(), first_gain.to_bits());
        assert_eq!(
            numeric_peer_number_text(&mut host, input)
                .parse::<f64>()
                .expect("second live peer")
                .to_bits(),
            author.to_bits()
        );
    }
    inspection_key_event(
        &mut host,
        &mut router,
        &pending,
        bounds,
        UiEvent::KeyDown {
            key: mondrian_ui_core::KeyCode::Escape,
            modifiers: Modifiers::none(),
        },
    );
    assert!(router.captured().is_none());
    assert!(host
        .app_state()
        .active_sequence()
        .expect("canceled author state")
        .author_state_eq_ignoring_revision(&first));
    assert_eq!(
        host.app_state().authoring_history().expect("cancel history").diagnostics(),
        committed_history
    );
    let input = rack_static_gesture_find_owner(host.active_root(), &input_key)
        .expect("current canceled peer owner");
    assert_eq!(
        numeric_peer_number_text(&mut host, input)
            .parse::<f64>()
            .expect("canceled peer")
            .to_bits(),
        first_gain.to_bits(),
        "Escape restores the second drag start in both canonical state and the real input display"
    );
    assert!(host.app_state.borrow_mut().undo_timeline().expect("Undo first drag"));
    assert!(host
        .app_state()
        .active_sequence()
        .expect("undone author state")
        .author_state_eq_ignoring_revision(&initial));
}

#[track_caller]
fn numeric_accessibility_current_node(
    host: &mut AppUiHost,
    key: &str,
) -> mondrian_ui_core::AccessibilityNode {
    let id = rack_static_gesture_find_owner(host.active_root(), key).unwrap_or_else(|| {
        fn inspect_keys(widget: &dyn Widget, keys: &mut Vec<String>) {
            if let Some(state) = widget.control_inspection_state() {
                keys.push(state.key);
            }
            for index in 0..widget.child_count() {
                if let Some(child) = widget.child(index) {
                    inspect_keys(child, keys);
                }
            }
        }
        let mut keys = Vec::new();
        inspect_keys(host.active_root(), &mut keys);
        panic!("exact admitted control owner missing: {key}; current owners: {keys:?}")
    });
    numeric_accessibility_node(host, id)
}

#[track_caller]
fn numeric_accessibility_node(
    host: &mut AppUiHost,
    id: mondrian_ui_core::WidgetId,
) -> mondrian_ui_core::AccessibilityNode {
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    WidgetTreeView::new(host.active_root_mut())
        .get(id)
        .expect("live owner")
        .accessibility()
        .expect("numeric semantics")
}

fn numeric_accessibility_author_value(node: &mondrian_ui_core::AccessibilityNode) -> f64 {
    match node.value.as_ref().expect("readable value") {
        mondrian_ui_core::AccessibilityValue::Text(text) => {
            text.parse().expect("exact authored numeric text")
        }
        mondrian_ui_core::AccessibilityValue::Number { value, .. } => *value,
        other => panic!("unexpected numeric value: {other:?}"),
    }
}

#[test]
fn numeric_accessibility_rack_names_are_current_localized_parameter_labels_with_units() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 2560.0, 1800.0);
    let (mut host, _, _) = inspection_host_fixture("numeric-accessible-rack-names");
    TreeWalker::layout(host.active_root_mut(), bounds);
    let slider = inspection_control(
        host.active_root(),
        false,
        mondrian_ui_core::AccessibilityRole::Slider,
        None,
    )
    .expect("Gain");
    let input = inspection_scope_numeric_entry_id(&mut host);
    let slider_key = rack_static_gesture_control_key(&mut host, slider);
    let input_key = rack_static_gesture_control_key(&mut host, input);
    let pending = PendingUiActions::default();
    for (preference, locale) in [
        (
            crate::app_ui::localization::AppUiLocalePreference::EnUs,
            crate::app_ui::localization::AppUiLocale::EnUs,
        ),
        (
            crate::app_ui::localization::AppUiLocalePreference::Pseudo,
            crate::app_ui::localization::AppUiLocale::Pseudo,
        ),
        (
            crate::app_ui::localization::AppUiLocalePreference::ZhCn,
            crate::app_ui::localization::AppUiLocale::ZhCn,
        ),
    ] {
        let before = host.app_state().active_sequence().expect("before locale").clone();
        let history = host.app_state().authoring_history().expect("history").diagnostics();
        pending
            .push(crate::app::ui_actions::app_shell_preferences_locale_changed_action(preference));
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        // Built-in gain's declared decibel unit is a standard symbol. The
        // parameter's localized label is the same catalog authority as paint.
        let expected = format!(
            "{} (dB)",
            Localizer::new(locale).expect("catalog").text("audio-parameter-gain")
        );
        for key in [&slider_key, &input_key] {
            let node = numeric_accessibility_current_node(&mut host, key);
            assert_eq!(node.name.as_deref(), Some(expected.as_str()), "actual numeric control exposes its current parameter label and unit, not a generic or empty name");
            assert!(!node.state.disabled && node.state.focusable);
        }
        assert!(host
            .app_state()
            .active_sequence()
            .expect("after locale")
            .author_state_eq_ignoring_revision(&before));
        assert_eq!(
            host.app_state().authoring_history().expect("history").diagnostics(),
            history
        );
    }
}

#[test]
fn numeric_accessibility_rack_slider_announces_exact_scalar_after_keyboard_and_pointer_updates() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 2560.0, 1800.0);
    let (mut host, scope_id, processor_id) =
        inspection_host_fixture("numeric-accessible-live-scalar");
    TreeWalker::layout(host.active_root_mut(), bounds);
    let slider = inspection_control(
        host.active_root(),
        false,
        mondrian_ui_core::AccessibilityRole::Slider,
        None,
    )
    .expect("Gain");
    let input = inspection_scope_numeric_entry_id(&mut host);
    let slider_key = rack_static_gesture_control_key(&mut host, slider);
    let input_key = rack_static_gesture_control_key(&mut host, input);
    let pending = PendingUiActions::default();
    let mut router = mondrian_ui_events::EventRouter::new(host.active_root().id());
    inspection_focus_by_tab(&mut host, &mut router, slider, &pending);
    for event in [
        UiEvent::KeyDown {
            key: mondrian_ui_core::KeyCode::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::KeyDown {
            key: mondrian_ui_core::KeyCode::Right,
            modifiers: Modifiers::none(),
        },
    ] {
        inspection_key_event(&mut host, &mut router, &pending, bounds, event);
        let author = inspection_scope_gain(&host.app_state(), scope_id, processor_id);
        for key in [&slider_key, &input_key] {
            let node = numeric_accessibility_current_node(&mut host, key);
            assert_eq!(numeric_accessibility_author_value(&node).to_bits(), author.to_bits(), "numeric semantics must report the actual declared scalar, never Slider's 0..1 coordinate");
        }
    }
    let slider = rack_static_gesture_find_owner(host.active_root(), &slider_key)
        .expect("fresh same-owner slider");
    let input = rack_static_gesture_find_owner(host.active_root(), &input_key)
        .expect("fresh same-owner numeric entry");
    let positions = rack_static_gesture_pointer_positions(&mut host, slider, bounds);
    for event in [
        UiEvent::MouseDown {
            position: positions[0],
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::MouseMove {
            position: positions[2],
            modifiers: Modifiers::none(),
        },
    ] {
        inspection_key_event(&mut host, &mut router, &pending, bounds, event);
        assert_eq!(router.captured(), Some(slider));
        let author = inspection_scope_gain(&host.app_state(), scope_id, processor_id);
        // A captured Slider deliberately refuses restoration snapshots.
        // Its live ID and capture prove ownership during the interaction;
        // exact semantic keys are verified before capture and after Cancel.
        for id in [slider, input] {
            assert_eq!(
                numeric_accessibility_author_value(&numeric_accessibility_node(&mut host, id))
                    .to_bits(),
                author.to_bits()
            );
        }
    }
    inspection_key_event(
        &mut host,
        &mut router,
        &pending,
        bounds,
        UiEvent::KeyDown {
            key: mondrian_ui_core::KeyCode::Escape,
            modifiers: Modifiers::none(),
        },
    );
    let author = inspection_scope_gain(&host.app_state(), scope_id, processor_id);
    for key in [&slider_key, &input_key] {
        assert_eq!(
            numeric_accessibility_author_value(&numeric_accessibility_current_node(&mut host, key))
                .to_bits(),
            author.to_bits()
        );
    }
    assert!(router.captured().is_none());
}

#[derive(Clone, Copy)]
enum AudioScalarDragField {
    Sidechain,
    Trim,
    Fader,
    Route,
}

struct AudioScalarDragFixture {
    host: Box<AppUiHost>,
    track_id: mondrian_core::TrackId,
    route_id: mondrian_core::AudioRouteId,
    panel: PanelKind,
    field: AudioScalarDragField,
}

impl AudioScalarDragFixture {
    fn value(&self) -> f64 {
        if matches!(self.field, AudioScalarDragField::Sidechain) {
            return self
                .host
                .app_state()
                .active_sequence()
                .expect("Sequence")
                .audio_program
                .sidechain_routes
                .iter()
                .find(|route| route.id == self.route_id)
                .expect("same exact sidechain route")
                .gain_db;
        }
        let state = self.host.app_state();
        let model = crate::app_ui::audio_mixer::AudioMixerPanelModel::from_app_state(
            &state,
            &Localizer::new(crate::app_ui::localization::AppUiLocale::EnUs).expect("catalog"),
        );
        let channel = model
            .channels
            .iter()
            .find(|channel| {
                channel.owner
                    == mondrian_timeline::AudioChannelStripOwner::Track { track_id: self.track_id }
            })
            .expect("same exact Track channel");
        if matches!(self.field, AudioScalarDragField::Trim) {
            return channel.input_trim_db;
        }
        let gain = if matches!(self.field, AudioScalarDragField::Fader) {
            channel.fader
        } else {
            channel
                .outbound_routes
                .iter()
                .find(|route| route.route_id == self.route_id)
                .expect("same exact ordinary route")
                .gain
        };
        let crate::app_ui::audio_mixer::AudioMixerGainModel::Static { value_db } = gain else {
            panic!("static scalar fixture")
        };
        value_db
    }

    fn new(field: AudioScalarDragField, bounds: Rect) -> Self {
        if matches!(field, AudioScalarDragField::Sidechain) {
            return Self::new_sidechain();
        }
        let mut fixture = Self::new_mixer(field);
        if matches!(
            field,
            AudioScalarDragField::Trim | AudioScalarDragField::Route
        ) {
            expand_first_mixer_strip(&mut fixture.host, bounds);
        }
        fixture
    }

    fn new_sidechain() -> Self {
        let (host, _, route_id) = inspection_sidechain_host_fixture("audio-scalar-sidechain-drag");
        let track_id = host.app_state().active_sequence().expect("Sequence").audio_tracks[0].id;
        Self {
            host,
            track_id,
            route_id,
            panel: PanelKind::Inspector,
            field: AudioScalarDragField::Sidechain,
        }
    }

    fn new_mixer(field: AudioScalarDragField) -> Self {
        let mut state = workspace_app_state_with_timed_solid();
        let track_id = state.active_sequence().expect("Sequence").audio_tracks[0].id;
        let localizer =
            Localizer::new(crate::app_ui::localization::AppUiLocale::EnUs).expect("catalog");
        let model =
            crate::app_ui::audio_mixer::AudioMixerPanelModel::from_app_state(&state, &localizer);
        let channel = model
            .channels
            .iter()
            .find(|channel| {
                channel.owner == mondrian_timeline::AudioChannelStripOwner::Track { track_id }
            })
            .expect("real Mixer channel");
        let route = channel.outbound_routes.first().expect("Sequence principal route");
        let route_id = route.route_id;
        let action = match field {
            AudioScalarDragField::Trim => crate::app_ui::audio_mixer::input_trim_target(channel)
                .and_then(|target| target.set_action(-18.4)),
            AudioScalarDragField::Fader => crate::app_ui::audio_mixer::fader_target(channel)
                .and_then(|target| target.set_action(-23.6)),
            AudioScalarDragField::Route => crate::app_ui::audio_mixer::route_gain_target(route)
                .and_then(|target| target.set_action(-29.2)),
            AudioScalarDragField::Sidechain => unreachable!(),
        }
        .expect("fresh canonical scalar action");
        state.dispatch_action(action).expect("canonical fixture gain");
        let mut host = Box::new(AppUiHost::new_with_preferences_path(
            state,
            AppUiPreferences {
                workspace_preset: WorkspacePreset::Audio,
                locale_preference: crate::app_ui::localization::AppUiLocalePreference::EnUs,
                ..AppUiPreferences::default()
            },
            temp_preferences_path("audio-scalar-mixer-drag"),
        ));
        host.preview_service.shutdown();
        host.preview_service = Box::new(WindowPreviewAdapter::new_without_workers_for_test());
        Self {
            host,
            track_id,
            route_id,
            panel: PanelKind::Mixer,
            field,
        }
    }

    fn drag(
        &mut self,
        router: &mut mondrian_ui_events::EventRouter,
        pending: &PendingUiActions,
        bounds: Rect,
        finish: bool,
    ) -> mondrian_ui_core::WidgetId {
        TreeWalker::layout(self.host.active_root_mut(), bounds);
        let initial = self.value();
        let id = audio_scalar_drag_slider(self.host.active_root(), self.panel, false, initial)
            .expect("actual numeric pair with exact canonical baseline");
        let positions = if matches!(self.field, AudioScalarDragField::Fader) {
            use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
            let tree = WidgetTreeView::new(self.host.active_root_mut());
            let rect = tree
                .get(id)
                .and_then(|slider| slider.accessibility_bounds())
                .expect("vertical fader bounds");
            [0.75, 0.5, 0.25].map(|ratio| {
                let point = Point::new(rect.center().x, rect.y + rect.height * ratio);
                assert_eq!(
                    mondrian_ui_events::hit_test::hit_test_deepest(&tree, point),
                    Some(id)
                );
                point
            })
        } else {
            rack_static_gesture_pointer_positions(&mut self.host, id, bounds)
        };
        for (index, position) in positions.into_iter().enumerate() {
            let before = self.value();
            inspection_key_event(
                &mut self.host,
                router,
                pending,
                bounds,
                if index == 0 {
                    UiEvent::MouseDown {
                        position,
                        button: MouseButton::Left,
                        modifiers: Modifiers::none(),
                    }
                } else {
                    UiEvent::MouseMove { position, modifiers: Modifiers::none() }
                },
            );
            assert_eq!(
                router.captured(),
                Some(id),
                "root route and every ancestor clip own this live scalar drag"
            );
            let current = self.value();
            if index == 0 {
                assert_ne!(
                    current.to_bits(),
                    initial.to_bits(),
                    "Down creates a real canonical edit"
                );
            } else {
                assert!(
                    current > before,
                    "each actual pointer update reaches the same scalar author owner"
                );
            }
        }
        if finish {
            inspection_key_event(
                &mut self.host,
                router,
                pending,
                bounds,
                UiEvent::MouseUp {
                    position: positions[2],
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
            );
            assert!(router.captured().is_none());
        }
        id
    }
}

fn audio_scalar_drag_slider(
    widget: &dyn Widget,
    panel: PanelKind,
    in_panel: bool,
    scalar: f64,
) -> Option<mondrian_ui_core::WidgetId> {
    let in_panel = in_panel || widget.panel_kind() == Some(panel);
    if in_panel && widget.child_count() == 2 {
        let slider = widget.child(0)?;
        let input = widget.child(1)?;
        if slider.accessibility().is_some_and(|node| node.role == mondrian_ui_core::AccessibilityRole::Slider)
                && input.accessibility().is_some_and(|node| matches!(node.value, Some(mondrian_ui_core::AccessibilityValue::Text(ref text)) if text.parse::<f64>().is_ok_and(|value| value.to_bits() == scalar.to_bits()))) {
                return Some(slider.id());
            }
    }
    (0..widget.child_count()).find_map(|index| {
        widget
            .child(index)
            .and_then(|child| audio_scalar_drag_slider(child, panel, in_panel, scalar))
    })
}

fn assert_audio_scalar_drag_one_undo(field: AudioScalarDragField) {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 2560.0, 3600.0);
    let mut fixture = AudioScalarDragFixture::new(field, bounds);
    let original = fixture.host.app_state().active_sequence().expect("origin").clone();
    let history = fixture.host.app_state().authoring_history().expect("history").diagnostics();
    let pending = PendingUiActions::default();
    let mut router = mondrian_ui_events::EventRouter::new(fixture.host.active_root().id());
    fixture.drag(&mut router, &pending, bounds, true);
    let committed = fixture.host.app_state().active_sequence().expect("committed").clone();
    assert_eq!(
        fixture
            .host
            .app_state()
            .authoring_history()
            .expect("history")
            .diagnostics()
            .undo_entries,
        history.undo_entries + 1,
        "one complete scalar drag must commit exactly one canonical Undo entry"
    );
    assert!(fixture.host.app_state.borrow_mut().undo_timeline().expect("single Undo"));
    assert!(fixture
        .host
        .app_state()
        .active_sequence()
        .expect("restored")
        .author_state_eq_ignoring_revision(&original));
    assert!(fixture.host.app_state.borrow_mut().redo_timeline().expect("single Redo"));
    assert!(fixture
        .host
        .app_state()
        .active_sequence()
        .expect("redone")
        .author_state_eq_ignoring_revision(&committed));
}

fn assert_audio_scalar_second_drag_escape(field: AudioScalarDragField) {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 2560.0, 3600.0);
    let mut fixture = AudioScalarDragFixture::new(field, bounds);
    let pending = PendingUiActions::default();
    let mut router = mondrian_ui_events::EventRouter::new(fixture.host.active_root().id());
    fixture.drag(&mut router, &pending, bounds, true);
    let origin = fixture.host.app_state().active_sequence().expect("second drag origin").clone();
    let history = fixture
        .host
        .app_state()
        .authoring_history()
        .expect("first committed history")
        .diagnostics();
    fixture.drag(&mut router, &pending, bounds, false);
    inspection_key_event(
        &mut fixture.host,
        &mut router,
        &pending,
        bounds,
        UiEvent::KeyDown {
            key: mondrian_ui_core::KeyCode::Escape,
            modifiers: Modifiers::none(),
        },
    );
    assert!(router.captured().is_none());
    assert!(
        fixture
            .host
            .app_state()
            .active_sequence()
            .expect("cancelled")
            .author_state_eq_ignoring_revision(&origin),
        "Escape restores this drag's exact parameter origin"
    );
    assert_eq!(
        fixture
            .host
            .app_state()
            .authoring_history()
            .expect("cancelled history")
            .diagnostics(),
        history,
        "cancelled scalar drag must create no canonical author history"
    );
}

#[test]
fn audio_scalar_sidechain_live_drag_has_one_undo_through_actual_host() {
    assert_audio_scalar_drag_one_undo(AudioScalarDragField::Sidechain);
}
#[test]
fn audio_scalar_trim_live_drag_has_one_undo_through_actual_host() {
    assert_audio_scalar_drag_one_undo(AudioScalarDragField::Trim);
}
#[test]
fn audio_scalar_fader_live_drag_has_one_undo_through_actual_host() {
    assert_audio_scalar_drag_one_undo(AudioScalarDragField::Fader);
}
#[test]
fn audio_scalar_route_live_drag_has_one_undo_through_actual_host() {
    assert_audio_scalar_drag_one_undo(AudioScalarDragField::Route);
}
#[test]
fn audio_scalar_sidechain_second_drag_escape_preserves_origin_and_history() {
    assert_audio_scalar_second_drag_escape(AudioScalarDragField::Sidechain);
}
#[test]
fn audio_scalar_trim_second_drag_escape_preserves_origin_and_history() {
    assert_audio_scalar_second_drag_escape(AudioScalarDragField::Trim);
}
#[test]
fn audio_scalar_fader_second_drag_escape_preserves_origin_and_history() {
    assert_audio_scalar_second_drag_escape(AudioScalarDragField::Fader);
}
#[test]
fn audio_scalar_route_second_drag_escape_preserves_origin_and_history() {
    assert_audio_scalar_second_drag_escape(AudioScalarDragField::Route);
}

fn assert_audio_scalar_keyboard_stays_discrete(field: AudioScalarDragField) {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 2560.0, 3600.0);
    let mut fixture = AudioScalarDragFixture::new(field, bounds);
    TreeWalker::layout(fixture.host.active_root_mut(), bounds);
    let initial = fixture.value();
    let original = fixture.host.app_state().active_sequence().expect("origin").clone();
    let history = fixture.host.app_state().authoring_history().expect("history").diagnostics();
    let id = audio_scalar_drag_slider(fixture.host.active_root(), fixture.panel, false, initial)
        .expect("current scalar control");
    let pending = PendingUiActions::default();
    let mut router = mondrian_ui_events::EventRouter::new(fixture.host.active_root().id());
    inspection_focus_by_tab(&mut fixture.host, &mut router, id, &pending);
    for _ in 0..2 {
        let before = fixture.value();
        inspection_key_event(
            &mut fixture.host,
            &mut router,
            &pending,
            bounds,
            UiEvent::KeyDown {
                key: mondrian_ui_core::KeyCode::Left,
                modifiers: Modifiers::none(),
            },
        );
        assert!(
            fixture.value() < before,
            "each actual key reaches its fresh canonical scalar owner"
        );
        assert!(router.captured().is_none());
        assert!(
            !fixture.host.app_state().parameter_gesture_is_current(),
            "keyboard steps remain independent author commands"
        );
    }
    assert_eq!(
        fixture
            .host
            .app_state()
            .authoring_history()
            .expect("history")
            .diagnostics()
            .undo_entries,
        history.undo_entries + 2
    );
    for _ in 0..2 {
        assert!(fixture.host.app_state.borrow_mut().undo_timeline().expect("Undo keyboard step"));
    }
    assert!(fixture
        .host
        .app_state()
        .active_sequence()
        .expect("origin")
        .author_state_eq_ignoring_revision(&original));
}

#[test]
fn typed_audio_scalar_trim_keyboard_steps_keep_two_canonical_undo_entries() {
    assert_audio_scalar_keyboard_stays_discrete(AudioScalarDragField::Trim);
}
#[test]
fn typed_audio_scalar_fader_keyboard_steps_keep_two_canonical_undo_entries() {
    assert_audio_scalar_keyboard_stays_discrete(AudioScalarDragField::Fader);
}
#[test]
fn typed_audio_scalar_route_keyboard_steps_keep_two_canonical_undo_entries() {
    assert_audio_scalar_keyboard_stays_discrete(AudioScalarDragField::Route);
}

fn numeric_keyboard_inspector_pair(
    widget: &dyn Widget,
    in_inspector: bool,
    scalar: &mondrian_core::PropertyValue,
) -> Option<(mondrian_ui_core::WidgetId, mondrian_ui_core::WidgetId)> {
    use mondrian_core::PropertyValue;
    use mondrian_ui_core::{AccessibilityRole, AccessibilityValue};
    let in_inspector = in_inspector || widget.panel_kind() == Some(PanelKind::Inspector);
    if in_inspector && widget.child_count() == 2 {
        let slider = widget.child(0)?;
        let input = widget.child(1)?;
        let matches = slider.accessibility().is_some_and(|node| {
            node.role == AccessibilityRole::Slider
                && match (node.value.as_ref(), scalar) {
                    (
                        Some(AccessibilityValue::Number { value, .. }),
                        PropertyValue::Double(expected),
                    ) => value.to_bits() == expected.to_bits(),
                    (
                        Some(AccessibilityValue::Integer { value, .. }),
                        PropertyValue::Int(expected),
                    ) => value == expected,
                    _ => false,
                }
        });
        if matches
            && input
                .accessibility()
                .is_some_and(|node| node.role == AccessibilityRole::TextInput)
        {
            return Some((slider.id(), input.id()));
        }
    }
    (0..widget.child_count()).find_map(|index| {
        widget
            .child(index)
            .and_then(|child| numeric_keyboard_inspector_pair(child, in_inspector, scalar))
    })
}

#[test]
fn numeric_keyboard_gain_steps_outside_soft_range_in_real_host() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 2560.0, 3600.0);
    let (mut host, scope_id, processor_id) =
        inspection_host_fixture("numeric-keyboard-outside-soft");
    // Fixture preparation only: establish a valid hard-range author baseline
    // before the first user operation, without a setup Undo entry.
    {
        let mut state = host.app_state.borrow_mut();
        let scope = state
            .active_sequence_mut_uncommitted()
            .expect("Sequence")
            .audio_program
            .processing_scopes
            .iter_mut()
            .find(|scope| scope.id == scope_id)
            .expect("Scope");
        let processor = scope
            .processors
            .processors
            .iter_mut()
            .find(|processor| processor.id == processor_id)
            .expect("Processor");
        processor
            .parameters
            .get_mut(&mondrian_core::ParameterId::new_static(
                mondrian_timeline::audio::GAIN_DB_PARAMETER_ID,
            ))
            .expect("Gain")
            .automation
            .as_mut()
            .expect("bound host curve")
            .default_value = -100.0;
    }
    host.refresh_root_models();
    TreeWalker::layout(host.active_root_mut(), bounds);
    let (slider, input) = numeric_keyboard_inspector_pair(
        host.active_root(),
        false,
        &mondrian_core::PropertyValue::Double(-100.0),
    )
    .expect("real valid hard-range Gain pair");
    let slider_key = rack_static_gesture_control_key(&mut host, slider);
    let input_key = rack_static_gesture_control_key(&mut host, input);
    let pending = PendingUiActions::default();
    let mut router = mondrian_ui_events::EventRouter::new(host.active_root().id());
    inspection_focus_by_tab(&mut host, &mut router, slider, &pending);
    let original = host.app_state().active_sequence().expect("origin").clone();
    let history = host.app_state().authoring_history().expect("history").diagnostics();
    let mut snapshots = Vec::new();
    for (key, expected) in [
        (mondrian_ui_core::KeyCode::Right, -99.9_f64),
        (mondrian_ui_core::KeyCode::Left, -100.0_f64),
    ] {
        inspection_key_event(
            &mut host,
            &mut router,
            &pending,
            bounds,
            UiEvent::KeyDown { key, modifiers: Modifiers::none() },
        );
        let actual = inspection_scope_gain(&host.app_state(), scope_id, processor_id);
        assert!((actual - expected).abs() <= 1e-10, "keyboard must step the current hard-range scalar in author units, independently of pointer soft coordinates; expected={expected}, actual={actual}");
        for key in [&slider_key, &input_key] {
            let node = numeric_accessibility_current_node(&mut host, key);
            assert_eq!(
                numeric_accessibility_author_value(&node).to_bits(),
                actual.to_bits(),
                "both live peers expose the actual author scalar after each keyboard command"
            );
        }
        assert!(router.captured().is_none());
        assert!(!host.app_state().parameter_gesture_is_current());
        snapshots.push(host.app_state().active_sequence().expect("step").clone());
    }
    assert_eq!(
        host.app_state()
            .authoring_history()
            .expect("history")
            .diagnostics()
            .undo_entries,
        history.undo_entries + 2,
        "each domain step is one discrete canonical author command"
    );
    assert!(host.app_state.borrow_mut().undo_timeline().expect("Undo second"));
    assert!(host
        .app_state()
        .active_sequence()
        .expect("Undo second")
        .author_state_eq_ignoring_revision(&snapshots[0]));
    assert!(host.app_state.borrow_mut().undo_timeline().expect("Undo first"));
    assert!(host
        .app_state()
        .active_sequence()
        .expect("Undo first")
        .author_state_eq_ignoring_revision(&original));
    assert!(host.app_state.borrow_mut().redo_timeline().expect("Redo first"));
    assert!(host.app_state.borrow_mut().redo_timeline().expect("Redo second"));
    assert!(host
        .app_state()
        .active_sequence()
        .expect("Redo all")
        .author_state_eq_ignoring_revision(&snapshots[1]));
}

fn numeric_keyboard_integer_host_fixture() -> (AppUiHost, mondrian_core::ClipId, String) {
    use mondrian_core::automation::PropertyDescriptor;
    use mondrian_core::{
        ParameterInvalidValuePolicy, ParameterNumericContract, ParameterNumericRange,
        ParameterUnit, PropertyValue,
    };
    use mondrian_effects::{
        instantiate_effect_node, register_effect_definition, EffectColorDomainContract,
        EffectDeterminism, EffectExecutionContract, EffectExecutionModes,
        EffectExtensionDefinitionBuilder, EffectGraphTopology, EffectRenderOp,
        EffectResourceLifetime, EffectRoiPropagation, EffectStateModel, EffectTemporalInputExtent,
        EffectType,
    };
    let kind = EffectType::External("plugin.test.numeric_keyboard_wide_integer_host".to_owned());
    let path = "plugin.test.numeric_keyboard_wide_integer_host.integer".to_owned();
    let range = ParameterNumericRange { min: i64::MIN as f64, max: i64::MAX as f64 };
    let property = PropertyDescriptor::new(
        path.clone(),
        "Exact integer",
        PropertyValue::Int(9_007_199_254_740_993),
    )
    .with_parameter_id(kind.parameter_id("integer").expect("ParameterId"))
    .with_numeric_contract(
        ParameterUnit::Unitless,
        ParameterNumericContract {
            hard_range: range,
            soft_range: range,
            step: Some(1.0),
            invalid_value_policy: ParameterInvalidValuePolicy::Reject,
        },
    );
    let builder = EffectExtensionDefinitionBuilder::new(
        kind.key(),
        "Exact keyboard integer",
        EffectColorDomainContract::SCENE_LINEAR,
    )
    .with_execution_contract(EffectExecutionContract {
        execution_modes: EffectExecutionModes::CPU_F32,
        determinism: EffectDeterminism::Deterministic,
        state_model: EffectStateModel::Stateless,
        temporal_input: EffectTemporalInputExtent::CURRENT_FRAME,
        roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
        resource_lifetime: EffectResourceLifetime::Frame,
        topology: EffectGraphTopology::LinearChain,
    })
    .with_branching_graph(|_, _, graph| {
        graph.apply(EffectRenderOp::Sharpen { amount: 0.0 });
    })
    .property(property);
    register_effect_definition(builder.build()).expect("valid exact-integer definition");
    let mut state = workspace_app_state();
    let sequence = state.active_sequence_mut_uncommitted().expect("Sequence");
    let track_id = sequence.video_tracks[0].id;
    let mut clip = Clip::new(AssetId::new(), TimelineTime::ZERO, TimelineTime::ONE).expect("Clip");
    let clip_id = clip.id;
    let parameter_id = kind.parameter_id("integer").expect("ParameterId");
    clip.add_effect_node(instantiate_effect_node(kind).expect("Effect"));
    let path = clip.effects[0]
        .properties
        .iter()
        .find(|(_, property)| property.descriptor.parameter_id() == &parameter_id)
        .map(|(path, _)| path.to_owned())
        .expect("materialized exact integer property alias");
    sequence.video_tracks[0].add_clip(clip).expect("install effect Clip");
    state.selection.selected_clips =
        vec![crate::app::SelectedClipRef { track_id, clip_id, is_video_track: true }];
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        temp_preferences_path("numeric-keyboard-wide-integer"),
    );
    host.preview_service.shutdown();
    host.preview_service = Box::new(WindowPreviewAdapter::new_without_workers_for_test());
    (host, clip_id, path)
}

fn numeric_keyboard_integer_author(
    host: &AppUiHost,
    clip_id: mondrian_core::ClipId,
    path: &str,
) -> i64 {
    let state = host.app_state();
    let property = state
        .active_sequence()
        .expect("Sequence")
        .find_clip(clip_id)
        .expect("Clip")
        .effects[0]
        .properties
        .property(path)
        .expect("exact integer property");
    let mondrian_core::PropertyValue::Int(value) = property.static_value() else {
        panic!("declared i64 author storage")
    };
    *value
}

#[test]
fn numeric_keyboard_integer_slider_preserves_unit_steps_in_real_host() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 2560.0, 3600.0);
    let (mut host, clip_id, path) = numeric_keyboard_integer_host_fixture();
    TreeWalker::layout(host.active_root_mut(), bounds);
    let pending = PendingUiActions::default();
    let mut router = mondrian_ui_events::EventRouter::new(host.active_root().id());
    let original = host.app_state().active_sequence().expect("origin").clone();
    let history = host.app_state().authoring_history().expect("history").diagnostics();
    let initial = 9_007_199_254_740_993_i64;
    let mut snapshots = Vec::new();
    for (key, modifiers, expected) in [
        (
            mondrian_ui_core::KeyCode::Right,
            Modifiers::none(),
            initial + 1,
        ),
        (mondrian_ui_core::KeyCode::Left, Modifiers::none(), initial),
        (
            mondrian_ui_core::KeyCode::Right,
            Modifiers::shift(),
            initial + 10,
        ),
        (
            mondrian_ui_core::KeyCode::PageDown,
            Modifiers::none(),
            initial,
        ),
    ] {
        let current = numeric_keyboard_integer_author(&host, clip_id, &path);
        let (slider, _) = numeric_keyboard_inspector_pair(
            host.active_root(),
            false,
            &mondrian_core::PropertyValue::Int(current),
        )
        .expect("real exact integer Slider");
        // General Inspector controls do not yet adopt Rack's retained focus
        // keys. Re-focus the freshly projected control through actual Tab;
        // this regression isolates domain stepping, not focus retention.
        inspection_focus_by_tab(&mut host, &mut router, slider, &pending);
        inspection_key_event(
            &mut host,
            &mut router,
            &pending,
            bounds,
            UiEvent::KeyDown { key, modifiers },
        );
        let actual = numeric_keyboard_integer_author(&host, clip_id, &path);
        assert_eq!(
            actual, expected,
            "keyboard must preserve exact integer unit steps without a floating slider roundtrip"
        );
        let (slider, input) = numeric_keyboard_inspector_pair(
            host.active_root(),
            false,
            &mondrian_core::PropertyValue::Int(actual),
        )
        .expect("fresh current integer pair");
        assert!(
            matches!(numeric_accessibility_node(&mut host, slider).value, Some(mondrian_ui_core::AccessibilityValue::Integer { value, .. }) if value == actual)
        );
        let Some(mondrian_ui_core::AccessibilityValue::Text(text)) =
            numeric_accessibility_node(&mut host, input).value
        else {
            panic!("numeric entry")
        };
        assert_eq!(text.parse::<i64>().expect("exact entry"), actual);
        assert!(router.captured().is_none());
        assert!(!host.app_state().parameter_gesture_is_current());
        snapshots.push(host.app_state().active_sequence().expect("step").clone());
    }
    assert_eq!(
        host.app_state()
            .authoring_history()
            .expect("history")
            .diagnostics()
            .undo_entries,
        history.undo_entries + 4
    );
    for expected in snapshots[..3].iter().rev().chain(std::iter::once(&original)) {
        assert!(host.app_state.borrow_mut().undo_timeline().expect("Undo exact keyboard step"));
        assert!(host
            .app_state()
            .active_sequence()
            .expect("Undo exact step")
            .author_state_eq_ignoring_revision(expected));
    }
    for expected in &snapshots {
        assert!(host.app_state.borrow_mut().redo_timeline().expect("Redo exact keyboard step"));
        assert!(host
            .app_state()
            .active_sequence()
            .expect("Redo exact step")
            .author_state_eq_ignoring_revision(expected));
    }
}

#[test]
fn numeric_keyboard_hard_bound_noop_locale_and_coarse_keys_keep_author_ownership() {
    use mondrian_ui_core::tree::WidgetTreeView;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 2560.0, 3600.0);
    let (mut host, scope_id, processor_id) = inspection_host_fixture("numeric-keyboard-bounds");
    {
        let mut state = host.app_state.borrow_mut();
        let scope = state
            .active_sequence_mut_uncommitted()
            .expect("Sequence")
            .audio_program
            .processing_scopes
            .iter_mut()
            .find(|scope| scope.id == scope_id)
            .expect("Scope");
        scope
            .processors
            .processors
            .iter_mut()
            .find(|processor| processor.id == processor_id)
            .expect("Processor")
            .parameters
            .get_mut(&mondrian_core::ParameterId::new_static(
                mondrian_timeline::audio::GAIN_DB_PARAMETER_ID,
            ))
            .expect("Gain")
            .automation
            .as_mut()
            .expect("bound host curve")
            .default_value = -120.0;
    }
    host.refresh_root_models();
    TreeWalker::layout(host.active_root_mut(), bounds);
    let (slider, _) = numeric_keyboard_inspector_pair(
        host.active_root(),
        false,
        &mondrian_core::PropertyValue::Double(-120.0),
    )
    .expect("Gain pair");
    let pending = PendingUiActions::default();
    let mut router = mondrian_ui_events::EventRouter::new(host.active_root().id());
    inspection_focus_by_tab(&mut host, &mut router, slider, &pending);
    let history = host.app_state().authoring_history().expect("history").diagnostics();
    assert_eq!(
        router.route(
            UiEvent::KeyDown {
                key: mondrian_ui_core::KeyCode::Left,
                modifiers: Modifiers::none()
            },
            &mut WidgetTreeView::new(host.active_root_mut()),
            &|action| pending.push(action)
        ),
        mondrian_ui_core::EventResult::Handled
    );
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert_eq!(
        inspection_scope_gain(&host.app_state(), scope_id, processor_id),
        -120.0
    );
    assert_eq!(
        host.app_state().authoring_history().expect("history").diagnostics(),
        history
    );
    pending.push(
        crate::app::ui_actions::app_shell_preferences_locale_changed_action(
            crate::app_ui::localization::AppUiLocalePreference::EnUs,
        ),
    );
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    for (key, modifiers, expected) in [
        (mondrian_ui_core::KeyCode::Right, Modifiers::shift(), -119.0),
        (mondrian_ui_core::KeyCode::PageUp, Modifiers::none(), -118.0),
        (mondrian_ui_core::KeyCode::Home, Modifiers::none(), -120.0),
        (mondrian_ui_core::KeyCode::End, Modifiers::none(), 24.0),
    ] {
        inspection_key_event(
            &mut host,
            &mut router,
            &pending,
            bounds,
            UiEvent::KeyDown { key, modifiers },
        );
        assert_eq!(
            inspection_scope_gain(&host.app_state(), scope_id, processor_id),
            expected,
            "locale refresh retains the exact typed keyboard owner and hard endpoint"
        );
    }
    assert_eq!(
        host.app_state()
            .authoring_history()
            .expect("history")
            .diagnostics()
            .undo_entries,
        history.undo_entries + 4
    );
}

#[test]
fn numeric_keyboard_seals_live_pointer_gesture_before_discrete_domain_step() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 2560.0, 3600.0);
    let (mut host, scope_id, processor_id) =
        inspection_host_fixture("numeric-keyboard-pointer-boundary");
    TreeWalker::layout(host.active_root_mut(), bounds);
    let (slider, _) = numeric_keyboard_inspector_pair(
        host.active_root(),
        false,
        &mondrian_core::PropertyValue::Double(-18.4),
    )
    .expect("Gain pair");
    let positions = rack_static_gesture_pointer_positions(&mut host, slider, bounds);
    let pending = PendingUiActions::default();
    let mut router = mondrian_ui_events::EventRouter::new(host.active_root().id());
    let original = host.app_state().active_sequence().expect("origin").clone();
    let history = host.app_state().authoring_history().expect("history").diagnostics();
    for event in [
        UiEvent::MouseDown {
            position: positions[0],
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::MouseMove {
            position: positions[1],
            modifiers: Modifiers::none(),
        },
    ] {
        inspection_key_event(&mut host, &mut router, &pending, bounds, event);
        assert_eq!(router.captured(), Some(slider));
    }
    let pointer_value = inspection_scope_gain(&host.app_state(), scope_id, processor_id);
    let pointer_state = host.app_state().active_sequence().expect("pointer state").clone();
    inspection_key_event(
        &mut host,
        &mut router,
        &pending,
        bounds,
        UiEvent::KeyDown {
            key: mondrian_ui_core::KeyCode::Right,
            modifiers: Modifiers::none(),
        },
    );
    let stepped = inspection_scope_gain(&host.app_state(), scope_id, processor_id);
    assert!(
        (stepped - (pointer_value + 0.1)).abs() <= 1e-10,
        "the separate keyboard edit starts at the actual pointer endpoint in domain units"
    );
    assert!(router.captured().is_none());
    assert!(!host.app_state().parameter_gesture_is_current());
    assert_eq!(
        host.app_state()
            .authoring_history()
            .expect("history")
            .diagnostics()
            .undo_entries,
        history.undo_entries + 2,
        "one sealed drag and one discrete key are two author history entries"
    );
    inspection_key_event(
        &mut host,
        &mut router,
        &pending,
        bounds,
        UiEvent::KeyDown {
            key: mondrian_ui_core::KeyCode::Escape,
            modifiers: Modifiers::none(),
        },
    );
    assert_eq!(
        inspection_scope_gain(&host.app_state(), scope_id, processor_id).to_bits(),
        stepped.to_bits(),
        "Escape after the sealed boundary cannot cancel a past drag"
    );
    assert_eq!(
        host.app_state()
            .authoring_history()
            .expect("history")
            .diagnostics()
            .undo_entries,
        history.undo_entries + 2
    );
    assert!(host.app_state.borrow_mut().undo_timeline().expect("Undo key"));
    assert!(host
        .app_state()
        .active_sequence()
        .expect("Undo key")
        .author_state_eq_ignoring_revision(&pointer_state));
    assert!(host.app_state.borrow_mut().undo_timeline().expect("Undo drag"));
    assert!(host
        .app_state()
        .active_sequence()
        .expect("Undo drag")
        .author_state_eq_ignoring_revision(&original));
}

#[test]
fn numeric_keyboard_queued_scalar_refuses_locked_author_then_projects_disabled_baseline() {
    use mondrian_ui_core::tree::WidgetTreeView;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let bounds = Rect::new(0.0, 0.0, 2560.0, 3600.0);
    let (mut host, scope_id, processor_id) = inspection_host_fixture("numeric-keyboard-stale-lock");
    TreeWalker::layout(host.active_root_mut(), bounds);
    let (slider, _) = numeric_keyboard_inspector_pair(
        host.active_root(),
        false,
        &mondrian_core::PropertyValue::Double(-18.4),
    )
    .expect("Gain pair");
    let pending = PendingUiActions::default();
    let mut router = mondrian_ui_events::EventRouter::new(host.active_root().id());
    inspection_focus_by_tab(&mut host, &mut router, slider, &pending);
    let history = host.app_state().authoring_history().expect("history").diagnostics();
    router.route(
        UiEvent::KeyDown {
            key: mondrian_ui_core::KeyCode::Right,
            modifiers: Modifiers::none(),
        },
        &mut WidgetTreeView::new(host.active_root_mut()),
        &|action| pending.push(action),
    );
    host.app_state
        .borrow_mut()
        .active_sequence_mut_uncommitted()
        .expect("Sequence")
        .audio_tracks[0]
        .is_locked = true;
    let locked = host.app_state().active_sequence().expect("locked author").clone();
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert_eq!(
        inspection_scope_gain(&host.app_state(), scope_id, processor_id).to_bits(),
        (-18.4_f64).to_bits(),
        "stale queued keyboard target cannot write through a newly locked binding"
    );
    assert!(host
        .app_state()
        .active_sequence()
        .expect("after refusal")
        .author_state_eq_ignoring_revision(&locked));
    assert_eq!(
        host.app_state().authoring_history().expect("history").diagnostics(),
        history
    );
    let (slider, input) = numeric_keyboard_inspector_pair(
        host.active_root(),
        false,
        &mondrian_core::PropertyValue::Double(-18.4),
    )
    .expect("fresh canonical disabled pair");
    for id in [slider, input] {
        let node = numeric_accessibility_node(&mut host, id);
        assert!(
            node.state.disabled && !node.state.focusable,
            "the fresh disabled projection cannot advertise an editable stale scalar"
        );
        assert_eq!(
            numeric_accessibility_author_value(&node).to_bits(),
            (-18.4_f64).to_bits()
        );
    }
}

#[test]
fn cpu_fallback_preroll_requires_the_exact_immediate_raster() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let mut state = workspace_app_state_with_timed_solid();
    let sequence = state.active_sequence_mut_uncommitted().unwrap();
    sequence.settings = sequence.settings.clone().with_resolution(160, 90);
    sequence.video_tracks[0].clips[0].is_disabled = false;
    state.seek(0).unwrap();
    let host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        temp_preferences_path("raster-preroll"),
    );
    host.request_viewer_cpu_fallback("exercise display raster preparation");

    // Pin the contract between current delivery and successor admission.
    // Advancing the whole window clock while waiting for a worker can also
    // finish priming, in which case the raster belongs to running playback.
    let transport = {
        let mut state = host.app_state.borrow_mut();
        state.play().unwrap();
        assert!(!state.observe_viewer_frame_delivery(mondrian_playback::FrameDeliveryKind::Ready));
        assert!(state.pending_playback_frame_demand_identity().is_none());
        state.preview_transport_intent()
    };
    host.preview_service.synchronize_transport_intent(transport);
    let deadline = Instant::now() + Duration::from_secs(10);
    let intent = loop {
        use crate::app::playback_preview::PlaybackPreviewAdapter;
        assert!(Instant::now() < deadline, "no prepared successor");
        let _ = host.preview_service.poll_playback_work(None, transport);
        match host.gpu_preview_successor_for_current_state() {
            PreviewGpuFrameState::PreparedRaster(intent) => break intent,
            PreviewGpuFrameState::Loading => std::thread::sleep(Duration::from_millis(2)),
            _ => panic!("expected a display raster for the immediate successor"),
        }
    };
    assert!(host.app_state().is_playback_priming());
    assert_eq!(host.viewer_gpu_successor_intent(), Some(intent));
    let mut wrong = intent;
    wrong.frame += 1;
    assert!(!host.observe_prepared_raster_preroll(wrong));
    wrong = intent;
    wrong.quality_revision += 1;
    assert!(!host.observe_prepared_raster_preroll(wrong));
    assert!(host.app_state().is_playback_priming());
    assert!(host.observe_prepared_raster_preroll(intent));
    assert!(!host.app_state().is_playback_priming());
    assert!(!host.observe_prepared_raster_preroll(intent));
    host.app_state.borrow_mut().pause().unwrap();
}
