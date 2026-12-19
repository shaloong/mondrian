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
    let deadline = Instant::now() + Duration::from_secs(5);
    while !host.app_state().status_hint().is_some_and(|(_, error)| *error)
        && Instant::now() < deadline
    {
        host.poll_background_tasks(Rect::new(0.0, 0.0, 1280.0, 720.0));
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(host.app_state().status_hint().is_some_and(|(_, error)| *error));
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
    let mut host = AppUiHost::new_with_preferences_path(
        workspace_app_state(),
        AppUiPreferences::default(),
        temp_preferences_path(name),
    );
    host.preview_service.shutdown();
    host.preview_service = Box::new(WindowPreviewAdapter::new_without_workers_for_test());
    let transport_intent = host.app_state.borrow().preview_transport_intent();
    host.preview_service.synchronize_transport_intent(transport_intent);
    host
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
    host.ui_dirty.set(false);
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

#[test]
#[ignore = "requires the native ViewerOverlayProbe and built product"]
fn native_overlay_parameter_batch_is_atomic_and_reversible() {
    use mondrian_core::automation::{ParameterValueWrite, PropertyValue};
    use mondrian_core::{
        ColorFrameAlpha, ImageSampling, Rational, SampleAspectRatio, TimelineTimeRange,
        WorkingColorSpace,
    };
    use mondrian_effects::{
        apply_compiled_effect_graph_rgba_f32, EffectColorDomain, EffectFloatFrameView,
        EffectFrameContext, EffectFrameExtent, EffectProjectGeometry, EffectValueFormat,
        EffectWorkingPrecision, LutPreparationCache, PreparedEffectProgram,
    };

    const EXTENT: u32 = 32;
    let (mut state, clip_id, effect_id, _) = authored_overlay_fixture(false, EXTENT);
    let original = state.active_sequence().unwrap().find_clip(clip_id).unwrap();
    let effect = original.effects.iter().find(|effect| effect.id == effect_id).unwrap();
    let property = |label: &str| {
        effect
            .properties
            .iter()
            .find(|(_, property)| property.descriptor.display_name == label)
            .unwrap_or_else(|| panic!("missing fixture parameter {label}"))
            .1
    };
    let amount = property("Amount");
    let PropertyValue::Double(initial) = *amount.static_value() else {
        panic!("fixture Amount must be a Double");
    };
    let pattern = property("Spatial Pattern");
    let PropertyValue::Bool(initial_pattern) = *pattern.static_value() else {
        panic!("fixture Spatial Pattern must be a Bool");
    };
    let level = if initial == 0.375 { 0.5 } else { 0.375 };
    let amount_write = ParameterValueWrite::Value {
        parameter: amount.address(),
        value: PropertyValue::Double(level),
    };
    let pattern_write = ParameterValueWrite::Value {
        parameter: pattern.address(),
        value: PropertyValue::Bool(!initial_pattern),
    };
    let mut stale_address = pattern.address();
    stale_address.animation_track_id = mondrian_core::AnimationTrackId::new();
    let stale_write = ParameterValueWrite::Value {
        parameter: stale_address,
        value: PropertyValue::Bool(!initial_pattern),
    };

    let render = |state: &AppState| {
        let clip = state.active_sequence().unwrap().find_clip(clip_id).unwrap();
        let context = EffectFrameContext::new(
            Rational::FPS_24,
            EffectProjectGeometry::new(EXTENT, EXTENT, SampleAspectRatio::SQUARE).unwrap(),
            TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::ONE).unwrap(),
        )
        .unwrap();
        let graph = PreparedEffectProgram::prepare_hierarchical_with_frame_context(
            &clip.effects,
            &[],
            &[],
            &[],
            WorkingColorSpace::LinearRec709,
            context,
            &LutPreparationCache::uncached(),
        )
        .unwrap()
        .evaluate(TimelineTime::ZERO)
        .unwrap();
        apply_compiled_effect_graph_rgba_f32(
            EffectFloatFrameView::new(
                EffectFrameExtent::new(EXTENT, EXTENT),
                EffectValueFormat::new(
                    EffectWorkingPrecision::Float32,
                    EffectColorDomain::SceneLinearRgb,
                    ColorFrameAlpha::StraightCoverage,
                ),
                ImageSampling::UNIT_SQUARE,
                &[[0.0; 4]; (EXTENT * EXTENT) as usize],
            ),
            &graph,
            0,
        )
        .expect("render actual native Generator")
        .pixels()
        .to_vec()
    };

    let undo_entries =
        |state: &AppState| state.authoring_history().unwrap().diagnostics().undo_entries;
    let previous_entries = undo_entries(&state);
    let before = render(&state);
    let generation = state.project_author_generation();
    assert!(state
        .set_effect_parameter_values(clip_id, effect_id, &[amount_write.clone(), stale_write])
        .is_err());
    assert!(state
        .set_effect_parameter_values(
            clip_id,
            effect_id,
            &[amount_write.clone(), amount_write.clone()]
        )
        .is_err());
    assert_eq!(state.project_author_generation(), generation);
    assert_eq!(undo_entries(&state), previous_entries);

    let writes = [amount_write, pattern_write];
    assert!(state.set_effect_parameter_values(clip_id, effect_id, &writes).unwrap());
    let after = render(&state);
    assert!(after.iter().any(|pixel| pixel[1] == level as f32));
    let patterned = after.iter().any(|pixel| pixel[0] != after[0][0]);
    assert_eq!(patterned, !initial_pattern);
    assert_ne!(before, after);
    assert!(!state.set_effect_parameter_values(clip_id, effect_id, &writes).unwrap());
    assert_eq!(undo_entries(&state), previous_entries + 1);
    assert!(state.undo_timeline().unwrap());
    assert_eq!(undo_entries(&state), previous_entries);
    assert_eq!(render(&state), before);
    assert!(state.redo_timeline().unwrap());
    assert_eq!(render(&state), after);
}

#[test]
#[ignore = "requires the native ViewerOverlayProbe and built product"]
fn native_overlay_draw_uses_the_current_cpu_raster_picture() {
    qualify_native_cpu_raster_overlay(false, false);
}

#[test]
#[ignore = "requires the native ViewerOverlayProbe, built product, and a wgpu adapter"]
fn native_overlay_changes_only_the_current_cpu_raster_viewer_pixels() {
    qualify_native_cpu_raster_overlay(true, false);
}

#[test]
#[ignore = "requires official SDK Custom, the normal Product, and a wgpu adapter"]
fn native_legacy_overlay_changes_only_the_current_viewer_pixels() {
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_test_writer()
        .try_init();
    qualify_native_cpu_raster_overlay(true, true);
}

fn legacy_overlay_fixture(
    compare: bool,
    extent: [u32; 2],
) -> (
    AppState,
    mondrian_core::ClipId,
    mondrian_core::EffectId,
    Option<mondrian_core::GalleryStillId>,
) {
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_PRODUCT_BINARY").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_CUSTOM_BINARY").unwrap());
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let kind = crate::openfx_effect::register_selected_openfx_filter(
        &helper,
        &inspection,
        "uk.co.thefoundry.CustomParamPlugin",
    )
    .unwrap();
    prepare_overlay_fixture(kind, compare, extent)
}

#[test]
#[ignore = "requires official SDK Custom and the normal Product"]
fn native_legacy_overlay_commits_one_reversible_project_gesture() {
    use super::super::openfx_pointer::OpenFxPointer;
    use mondrian_core::PropertyValue;

    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_test_writer()
        .try_init();
    let extent = [160, 48];
    let (mut state, clip_id, effect_id, _) = legacy_overlay_fixture(false, extent);
    state.select_effect_by_id(clip_id, effect_id).unwrap();
    let path = mondrian_core::effect_data::namespaced_effect_path(
        effect_id,
        &crate::openfx_effect::openfx_parameter_path("point"),
    );
    let point = |state: &AppState| {
        let clip = state.active_sequence().unwrap().find_clip(clip_id).unwrap();
        let effect = clip.effects.iter().find(|effect| effect.id == effect_id).unwrap();
        match effect.properties.property(&path).unwrap().static_value() {
            PropertyValue::Bytes(value) => {
                std::str::from_utf8(value.as_slice()).unwrap().to_owned()
            }
            value => panic!("SDK Custom stored unexpected point {value:?}"),
        }
    };
    let normalized = |point: &str| -> [f64; 2] {
        point
            .split_ascii_whitespace()
            .map(|axis| axis.parse().unwrap())
            .collect::<Vec<_>>()
            .try_into()
            .unwrap()
    };
    let history = |state: &AppState| state.authoring_history().unwrap().diagnostics();
    let original = point(&state);
    let history_before = history(&state);
    assert_eq!(history_before.pending_entries, 0);
    let original_position = normalized(&original);

    let bounds = Rect::new(0.0, 0.0, 1180.0, 680.0);
    let directory = tempfile::tempdir().unwrap();
    let mut host = native_choice_host(state, directory.path().join("legacy-overlay.toml"), bounds);
    let mut pointer = OpenFxPointer::default();
    let theme = mondrian_ui_theme::current_theme();
    let density = 2.0;
    let wait = |host: &mut AppUiHost,
                pointer: &mut OpenFxPointer,
                stage: &str,
                ready: &dyn Fn(&AppUiHost, &OpenFxPointer) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready(host, pointer) {
            host.refresh_if_dirty(bounds);
            host.poll_background_tasks(bounds);
            host.update_selected_openfx_overlay(&theme, density);
            let (replayed, _) = host.poll_openfx_pointer(pointer, density, false);
            assert!(
                replayed.is_empty(),
                "SDK Custom should claim its visible point"
            );
            assert!(
                Instant::now() < deadline,
                "SDK Custom Viewer did not settle: {stage}"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    wait(&mut host, &mut pointer, "initial Draw", &|host, _| {
        host.openfx_pointer_target(density).is_some()
    });
    let (binding, projection) = host.openfx_pointer_target(density).unwrap();
    let owner = binding.frame.origin();
    let serial = host.selected_openfx_overlay_raster().unwrap().serial;
    let in_layout = |[x, y]: [f64; 2]| {
        let [x, y] = projection
            .map_point([x * f64::from(extent[0]), y * f64::from(extent[1])])
            .unwrap();
        Point::new(x as f32, y as f32)
    };
    let target = original_position.map(|axis| if axis > 0.5 { 0.25 } else { 0.75 });
    let position = in_layout(target);
    let modifiers = Modifiers::none();
    let press = UiEvent::MouseDown {
        position: in_layout(original_position),
        button: MouseButton::Left,
        modifiers,
    };
    assert!(pointer.press_live(
        &press,
        binding,
        projection,
        host.openfx_pointer_author_target(),
        &mut |binding, input| host.submit_openfx_pointer_input(binding, input)
    ));
    assert!(pointer.buffer(&UiEvent::MouseMove { position, modifiers }));
    wait(&mut host, &mut pointer, "draft Draw", &|host, _| {
        host.selected_openfx_overlay_raster()
            .is_some_and(|upload| upload.serial != serial)
    });
    let draft = point(&host.app_state());
    assert_ne!(draft, original);
    let during = history(&host.app_state());
    assert_eq!(during.pending_entries, 1);
    assert_eq!(during.undo_entries, history_before.undo_entries + 1);
    assert!(host.app_state().native_viewer_parameter_gesture().is_some());
    assert!(host
        .presented_openfx_frame(effect_id.into())
        .is_some_and(|frame| owner.same_instance(frame.origin())));

    assert!(pointer.buffer(&UiEvent::MouseUp { position, button: MouseButton::Left, modifiers }));
    wait(&mut host, &mut pointer, "PenUp", &|_, pointer| {
        pointer.binding().is_none()
    });
    let changed = point(&host.app_state());
    assert_eq!(changed, draft);
    for (actual, expected) in normalized(&changed).into_iter().zip(target) {
        assert!(
            (actual - expected).abs() < 1e-5,
            "actual={actual}, expected={expected}"
        );
    }
    let after = history(&host.app_state());
    assert_eq!(after.pending_entries, 0);
    assert_eq!(after.undo_entries, during.undo_entries);
    assert!(host.app_state().native_viewer_parameter_gesture().is_none());
    host.dispatch_editor_action(Action::Undo).unwrap();
    assert_eq!(point(&host.app_state()), original);
    host.dispatch_editor_action(Action::Redo).unwrap();
    assert_eq!(point(&host.app_state()), changed);
}

#[test]
#[ignore = "requires the native ViewerOverlayProbe and normal Product"]
fn focused_openfx_keyboard_replays_declined_keys_and_rebinds_accepted_edits() {
    qualify_focused_openfx_keyboard(false);
}

#[test]
#[ignore = "requires the native ViewerOverlayProbe and normal Product"]
fn focused_openfx_keyboard_groups_edits_and_restores_interrupted_draft() {
    qualify_focused_openfx_keyboard(true);
}

fn qualify_focused_openfx_keyboard(grouped: bool) {
    use super::super::openfx_input::{KeyAction, OpenFxViewerInput, ViewerFallback};
    use super::super::runtime::keyboard_route_plan;
    use crate::openfx_host::OverlayKeyPhase;
    use mondrian_core::PropertyValue;
    use winit::keyboard::{Key, KeyCode as WinitCode, NamedKey, PhysicalKey};

    let (test, env) = if grouped {
        (
                "app_ui::host::tests::focused_openfx_keyboard_groups_edits_and_restores_interrupted_draft",
                &[("MONDRIAN_OPENFX_VIEWER_DESKTOP_KEYS", "1"), ("MONDRIAN_OPENFX_VIEWER_GROUPED_KEYS", "1")][..],
            )
    } else {
        (
                "app_ui::host::tests::focused_openfx_keyboard_replays_declined_keys_and_rebinds_accepted_edits",
                &[("MONDRIAN_OPENFX_VIEWER_DESKTOP_KEYS", "1")][..],
            )
    };
    if !crate::openfx_host::shared_frame_tests::qualification_child(test, env) {
        return;
    }
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_test_writer()
        .try_init();
    let extent = mondrian_timeline::SequenceSettings::MIN_WIDTH
        .max(mondrian_timeline::SequenceSettings::MIN_HEIGHT);
    let (mut state, clip_id, effect_id, _) = authored_overlay_fixture(false, extent);
    state.select_effect_by_id(clip_id, effect_id).unwrap();
    let path = mondrian_core::effect_data::namespaced_effect_path(
        effect_id,
        &crate::openfx_effect::openfx_parameter_path("Amount"),
    );
    let amount = |state: &AppState| {
        let clip = state.active_sequence().unwrap().find_clip(clip_id).unwrap();
        let effect = clip.effects.iter().find(|effect| effect.id == effect_id).unwrap();
        match effect.properties.property(&path).unwrap().static_value() {
            PropertyValue::Double(amount) => *amount,
            value => panic!("unexpected probe Amount {value:?}"),
        }
    };
    let authored = amount(&state);
    let bounds = Rect::new(0.0, 0.0, 1180.0, 680.0);
    let directory = tempfile::tempdir().unwrap();
    let mut host = native_choice_host(state, directory.path().join("keyboard-viewer.toml"), bounds);
    let mut keyboard = OpenFxViewerInput::default();
    let theme = mondrian_ui_theme::current_theme();
    let focus = Some(super::super::shell::find_viewer_surface(host.active_root()).unwrap().id());
    let plan = |key: &str, phase| {
        let pressed = !matches!(phase, OverlayKeyPhase::Up);
        keyboard_route_plan(
            &Key::Character(key.into()),
            pressed.then_some(key),
            pressed,
            Modifiers::none(),
        )
    };
    let action = |key: &str, phase, code| KeyAction {
        physical: PhysicalKey::Code(code),
        phase,
        symbol: if key == " " { 0x20 } else { 0 },
        text: key.to_owned(),
        fallback: Some(plan(key, phase)),
    };
    let shift = |phase| KeyAction {
        physical: PhysicalKey::Code(WinitCode::ShiftLeft),
        phase,
        symbol: 0xffe1,
        text: String::new(),
        fallback: Some(keyboard_route_plan(
            &Key::Named(NamedKey::Shift),
            None,
            !matches!(phase, OverlayKeyPhase::Up),
            Modifiers::none(),
        )),
    };
    let wait = |host: &mut AppUiHost,
                keyboard: &mut OpenFxViewerInput,
                stage: &str,
                ready: &dyn Fn(&AppUiHost, &OpenFxViewerInput) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut replay = Vec::new();
        while !ready(host, keyboard) {
            host.refresh_if_dirty(bounds);
            host.poll_background_tasks(bounds);
            host.update_selected_openfx_overlay(&theme, 1.0);
            let actual = super::super::shell::find_viewer_surface(host.active_root()).unwrap().id();
            assert_eq!(
                Some(actual),
                focus,
                "same Viewer panel must retain its routing identity on refresh"
            );
            replay.extend(
                keyboard.poll(host, focus, 1.0, false).replay.into_iter().map(|event| {
                    let ViewerFallback::Key(plan) = event else {
                        panic!("unexpected pointer fallback")
                    };
                    plan
                }),
            );
            assert!(
                Instant::now() < deadline,
                "OpenFX keyboard did not settle: {stage}"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        replay
    };

    wait(&mut host, &mut keyboard, "first Draw", &|host, _| {
        host.openfx_pointer_target(1.0).is_some()
    });
    assert!(!keyboard.offer_action(
        &host,
        None,
        1.0,
        action("β", OverlayKeyPhase::Down, WinitCode::KeyB)
    ));
    assert!(keyboard.offer_action(
        &host,
        focus,
        1.0,
        action(" ", OverlayKeyPhase::Down, WinitCode::Space)
    ));
    assert!(keyboard.offer_action(
        &host,
        focus,
        1.0,
        action(" ", OverlayKeyPhase::Up, WinitCode::Space)
    ));
    assert_eq!(
        wait(&mut host, &mut keyboard, "declined key", &|_, keys| !keys
            .owns_input()),
        [
            plan(" ", OverlayKeyPhase::Down),
            plan(" ", OverlayKeyPhase::Up)
        ]
    );
    assert_eq!(amount(&host.app_state()), authored);
    let log = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_VIEWER_OVERLAY_LOG").unwrap());
    assert_eq!(
        std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .filter(|entry| *entry == "key-declined")
            .count(),
        1
    );

    let owner = host.openfx_pointer_target(1.0).unwrap().0.frame.origin();
    use OverlayKeyPhase::{Down, Repeat, Up};
    for key in [shift(Down), action("β", Down, WinitCode::KeyB)] {
        assert!(keyboard.offer_action(&host, focus, 1.0, key));
    }
    let mut replay = Vec::new();
    if grouped {
        replay.extend(wait(
            &mut host,
            &mut keyboard,
            "first grouped update",
            &|host, _| amount(&host.app_state()) == 0.625,
        ));
        assert!(host.app_state().native_viewer_parameter_gesture().is_some());
        let mut pointer = super::super::openfx_pointer::OpenFxPointer::default();
        host.poll_openfx_pointer(&mut pointer, 1.0, false);
        assert!(host.app_state().native_viewer_parameter_gesture().is_some());
    }
    for key in [
        action("β", Repeat, WinitCode::KeyB),
        shift(Up),
        action("β", Up, WinitCode::KeyB),
    ] {
        assert!(keyboard.offer_action(&host, focus, 1.0, key));
    }
    replay.extend(wait(
        &mut host,
        &mut keyboard,
        "accepted overlapping keys",
        &|_, keys| !keys.owns_input(),
    ));
    assert_eq!(
        replay,
        [shift(Down).fallback.unwrap(), shift(Up).fallback.unwrap()]
    );
    assert!(host.app_state().native_viewer_parameter_gesture().is_none());
    assert_eq!(amount(&host.app_state()), 0.75);
    let actions = std::fs::read_to_string(&log).unwrap();
    assert_eq!(
        actions
            .lines()
            .filter(|entry| matches!(
                *entry,
                "shift-down" | "key-down" | "key-repeat" | "shift-up" | "key-up"
            ))
            .collect::<Vec<_>>(),
        ["shift-down", "key-down", "key-repeat", "shift-up", "key-up"],
    );
    wait(&mut host, &mut keyboard, "final Draw", &|host, _| {
        host.openfx_pointer_target(1.0).is_some()
    });
    assert!(owner.same_instance(host.openfx_pointer_target(1.0).unwrap().0.frame.origin()));

    if grouped {
        assert!(keyboard.offer_action(&host, focus, 1.0, shift(Down)));
    }
    assert!(keyboard.offer_action(&host, focus, 1.0, action("β", Down, WinitCode::KeyB)));
    if grouped {
        assert_eq!(
            wait(
                &mut host,
                &mut keyboard,
                "live draft before focus loss",
                &|host, _| { amount(&host.app_state()) == 0.625 }
            ),
            [shift(Down).fallback.unwrap()],
        );
        assert!(host.app_state().native_viewer_parameter_gesture().is_some());
    }
    assert!(keyboard.offer_action(&host, None, 1.0, action("β", Up, WinitCode::KeyB)));
    assert!(
        wait(&mut host, &mut keyboard, "focus loss", &|_, keys| !keys
            .owns_input())
        .is_empty()
    );
    assert_eq!(
        std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .filter(|entry| *entry == "key-down")
            .count(),
        if grouped { 2 } else { 1 }
    );
    assert!(host.app_state().native_viewer_parameter_gesture().is_none());
    assert_eq!(amount(&host.app_state()), 0.75);

    host.dispatch_editor_action(Action::Undo).unwrap();
    if !grouped {
        assert_eq!(amount(&host.app_state()), 0.625);
        host.dispatch_editor_action(Action::Undo).unwrap();
    }
    assert_eq!(amount(&host.app_state()), authored);
    if grouped {
        host.dispatch_editor_action(Action::Redo).unwrap();
        assert_eq!(amount(&host.app_state()), 0.75);
    }
}

#[test]
#[ignore = "requires native ViewerOverlayProbe and matching Product"]
fn openfx_viewer_interleaves_shift_and_pen_in_one_native_focus() {
    check_openfx_viewer_mixed_input(
        "app_ui::host::tests::openfx_viewer_interleaves_shift_and_pen_in_one_native_focus",
        false,
    );
}

#[test]
#[ignore = "requires native OpenFX Viewer fixture and normal Product"]
fn openfx_viewer_inherits_a_modifier_held_before_focus() {
    check_openfx_viewer_mixed_input(
        "app_ui::host::tests::openfx_viewer_inherits_a_modifier_held_before_focus",
        true,
    );
}

fn check_openfx_viewer_mixed_input(test: &str, preheld: bool) {
    use super::super::openfx_input::{KeyAction, OpenFxViewerInput, ViewerFallback};
    use super::super::runtime::keyboard_route_plan;
    use crate::openfx_host::OverlayKeyPhase;
    use mondrian_core::PropertyValue;
    use winit::keyboard::{Key, KeyCode, NamedKey, PhysicalKey};

    if !crate::openfx_host::shared_frame_tests::qualification_child(
        test,
        &[
            ("MONDRIAN_OPENFX_VIEWER_DESKTOP_KEYS", "1"),
            ("MONDRIAN_OPENFX_VIEWER_MIXED_INPUT", "1"),
        ],
    ) {
        return;
    }
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_test_writer()
        .try_init();
    let extent = mondrian_timeline::SequenceSettings::MIN_WIDTH
        .max(mondrian_timeline::SequenceSettings::MIN_HEIGHT);
    let (mut state, clip_id, effect_id, _) = authored_overlay_fixture(false, extent);
    state.select_effect_by_id(clip_id, effect_id).unwrap();
    let path = mondrian_core::effect_data::namespaced_effect_path(
        effect_id,
        &crate::openfx_effect::openfx_parameter_path("Amount"),
    );
    let amount = |state: &AppState| {
        let clip = state.active_sequence().unwrap().find_clip(clip_id).unwrap();
        let effect = clip.effects.iter().find(|effect| effect.id == effect_id).unwrap();
        match effect.properties.property(&path).unwrap().static_value() {
            PropertyValue::Double(amount) => *amount,
            value => panic!("unexpected probe Amount {value:?}"),
        }
    };
    let bounds = Rect::new(0.0, 0.0, 1180.0, 680.0);
    let directory = tempfile::tempdir().unwrap();
    let original = amount(&state);
    let mut host = native_choice_host(state, directory.path().join("mixed-viewer.toml"), bounds);
    let initial_history = host.app_state().authoring_history().unwrap().diagnostics();
    let mut input = OpenFxViewerInput::default();
    let theme = mondrian_ui_theme::current_theme();
    let viewer = Some(super::super::shell::find_viewer_surface(host.active_root()).unwrap().id());
    let wait = |host: &mut AppUiHost,
                input: &mut OpenFxViewerInput,
                ready: &dyn Fn(&AppUiHost, &OpenFxViewerInput) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut replay = Vec::new();
        while !ready(host, input) {
            host.refresh_if_dirty(bounds);
            host.poll_background_tasks(bounds);
            host.update_selected_openfx_overlay(&theme, 1.0);
            replay.extend(
                input.poll(host, viewer, 1.0, false).replay.into_iter().map(|event| {
                    let ViewerFallback::Key(plan) = event else {
                        panic!("native drag escaped to widget")
                    };
                    plan
                }),
            );
            assert!(
                Instant::now() < deadline,
                "mixed OpenFX Viewer input did not settle"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        replay
    };
    wait(&mut host, &mut input, &|host, _| {
        host.openfx_pointer_target(1.0).is_some()
    });
    let (binding, projection) = host.openfx_pointer_target(1.0).unwrap();
    let position = |fraction: f64| {
        let [x, y] = projection
            .map_point([fraction * f64::from(extent), 0.5 * f64::from(extent)])
            .unwrap();
        Point::new(x as f32, y as f32)
    };
    let shift = |phase| KeyAction {
        physical: PhysicalKey::Code(KeyCode::ShiftLeft),
        phase,
        symbol: 0xffe1,
        text: String::new(),
        fallback: Some(keyboard_route_plan(
            &Key::Named(NamedKey::Shift),
            None,
            matches!(phase, OverlayKeyPhase::Down),
            Modifiers::none(),
        )),
    };
    let modifiers = Modifiers::none();
    let initial_focus = viewer.filter(|_| !preheld);
    assert_eq!(
        input.offer_action(&host, initial_focus, 1.0, shift(OverlayKeyPhase::Down)),
        !preheld
    );
    assert!(input.offer_pointer(
        &host,
        viewer,
        1.0,
        &UiEvent::MouseDown {
            position: position(0.5),
            button: MouseButton::Left,
            modifiers,
        }
    ));
    assert!(input.offer_pointer(
        &host,
        None,
        1.0,
        &UiEvent::MouseMove { position: position(0.6), modifiers }
    ));
    assert!(input.offer_action(&host, viewer, 1.0, shift(OverlayKeyPhase::Up)));
    assert!(input.offer_pointer(
        &host,
        None,
        1.0,
        &UiEvent::MouseMove { position: position(0.7), modifiers }
    ));
    assert!(input.offer_pointer(
        &host,
        None,
        1.0,
        &UiEvent::MouseUp {
            position: position(0.75),
            button: MouseButton::Left,
            modifiers,
        }
    ));
    let replay = wait(&mut host, &mut input, &|_, input| !input.owns_input());
    let mut expected = Vec::new();
    if !preheld {
        expected.push(shift(OverlayKeyPhase::Down).fallback.unwrap());
    }
    expected.push(shift(OverlayKeyPhase::Up).fallback.unwrap());
    assert_eq!(replay, expected);
    let log = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_VIEWER_OVERLAY_LOG").unwrap());
    let actions = std::fs::read_to_string(log).unwrap();
    assert_eq!(
        actions
            .lines()
            .filter(|line| matches!(*line, "focus-gain" | "focus-loss")
                || line.starts_with("mixed-")
                || line.starts_with("shift-"))
            .collect::<Vec<_>>(),
        [
            "focus-gain",
            "shift-down",
            "mixed-down",
            "mixed-constrained",
            "shift-up",
            "mixed-free",
            "mixed-up",
            "focus-loss",
        ]
    );
    assert_eq!(amount(&host.app_state()), 0.75);
    assert!(host.app_state().native_viewer_parameter_gesture().is_none());
    assert_eq!(
        host.app_state().authoring_history().unwrap().diagnostics().undo_entries,
        initial_history.undo_entries + 1
    );
    wait(&mut host, &mut input, &|host, _| {
        host.openfx_pointer_target(1.0).is_some()
    });
    assert!(binding
        .frame
        .origin()
        .same_instance(host.openfx_pointer_target(1.0).unwrap().0.frame.origin()));
    host.dispatch_editor_action(Action::Undo).unwrap();
    assert_eq!(amount(&host.app_state()), original);
    host.dispatch_editor_action(Action::Redo).unwrap();
    assert_eq!(amount(&host.app_state()), 0.75);
}

#[test]
#[ignore = "requires published Natron Misc Transform 1.0, normal Product, and legacy GL"]
fn published_openfx_transform_constrains_and_releases_viewer_drag() {
    check_published_openfx_transform_drag(
        "app_ui::host::tests::published_openfx_transform_constrains_and_releases_viewer_drag",
        0,
        false,
    );
}

#[test]
#[ignore = "requires published Natron Misc Transform 1.0, normal Product, and legacy GL"]
fn published_openfx_transform_inherits_held_shift_during_viewer_drag() {
    check_published_openfx_transform_drag(
        "app_ui::host::tests::published_openfx_transform_inherits_held_shift_during_viewer_drag",
        0,
        true,
    );
}

#[test]
#[ignore = "requires upstream Natron Misc Transform 1.1 with DrawSuite and normal Product"]
fn upstream_openfx_transform_drawsuite_viewer_drag() {
    check_published_openfx_transform_drag(
        "app_ui::host::tests::upstream_openfx_transform_drawsuite_viewer_drag",
        1,
        true,
    );
}

fn check_published_openfx_transform_drag(test: &str, minor: u32, preheld: bool) {
    use super::super::openfx_input::{KeyAction, OpenFxViewerInput, ViewerFallback};
    use super::super::runtime::keyboard_route_plan;
    use crate::openfx_host::OverlayKeyPhase;
    use mondrian_core::{automation::ParameterValueWrite, PropertyValue};
    use winit::keyboard::{Key, KeyCode, NamedKey, PhysicalKey};

    if !crate::openfx_host::shared_frame_tests::qualification_child(test, &[]) {
        return;
    }
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_test_writer()
        .try_init();
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_PRODUCT_BINARY").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TRANSFORM_BINARY").unwrap());
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let identifier = "net.sf.openfx.TransformPlugin";
    let descriptor = inspection
        .plugins
        .iter()
        .find(|plugin| plugin.identifier == identifier)
        .unwrap();
    assert_eq!(
        (descriptor.version_major, descriptor.version_minor),
        (1, minor)
    );
    let effect =
        crate::openfx_effect::register_selected_openfx_filter(&helper, &inspection, identifier)
            .unwrap();
    let extent = 256;
    let (mut state, clip_id, effect_id, _) = prepare_overlay_fixture(effect, false, [extent; 2]);
    state.select_effect_by_id(clip_id, effect_id).unwrap();
    let path = |parameter| {
        mondrian_core::effect_data::namespaced_effect_path(
            effect_id,
            &crate::openfx_effect::openfx_parameter_path(parameter),
        )
    };
    let effect_data = |state: &AppState| {
        let clip = state.active_sequence().unwrap().find_clip(clip_id).unwrap();
        clip.effects
            .iter()
            .find(|effect| effect.id == effect_id)
            .unwrap()
            .properties
            .clone()
    };
    let base = f64::from(extent);
    let translate = path("translate");
    let set = |name, value| ParameterValueWrite::Value {
        parameter: effect_data(&state).property(&path(name)).unwrap().address(),
        value,
    };
    let center = [base / 2.0; 2];
    let original = [base / 16.0, 0.0];
    let writes = [
        set("center", PropertyValue::DoubleVec2(center)),
        set("translate", PropertyValue::DoubleVec2(original)),
        set("interactive", PropertyValue::Bool(true)),
    ];
    assert!(state.set_effect_parameter_values(clip_id, effect_id, &writes).unwrap());
    let read = |state: &AppState| {
        let PropertyValue::DoubleVec2(value) =
            *effect_data(state).property(&translate).unwrap().static_value()
        else {
            panic!("Natron Transform Translate must be a Double2");
        };
        value
    };
    let bounds = Rect::new(0.0, 0.0, 1180.0, 680.0);
    let directory = tempfile::tempdir().unwrap();
    let mut host = native_choice_host(
        state,
        directory.path().join("natron-transform.toml"),
        bounds,
    );
    let history = host.app_state().authoring_history().unwrap().diagnostics();
    let mut input = OpenFxViewerInput::default();
    let theme = mondrian_ui_theme::current_theme();
    let viewer = Some(super::super::shell::find_viewer_surface(host.active_root()).unwrap().id());
    let wait = |host: &mut AppUiHost,
                input: &mut OpenFxViewerInput,
                label: &str,
                ready: &dyn Fn(&AppUiHost, &OpenFxViewerInput) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut replay = Vec::new();
        while !ready(host, input) {
            host.refresh_if_dirty(bounds);
            host.poll_background_tasks(bounds);
            host.update_selected_openfx_overlay(&theme, 1.0);
            replay.extend(
                input.poll(host, viewer, 1.0, false).replay.into_iter().map(|event| {
                    let ViewerFallback::Key(plan) = event else {
                        panic!("Natron did not claim its center handle at {label}")
                    };
                    plan
                }),
            );
            assert!(
                    Instant::now() < deadline,
                    "Natron Transform did not settle at {label}; frame={:?}, requested_overlay={}, Translate={:?}",
                    host.presented_openfx_frame(effect_id.into()),
                    host.openfx_overlay_selection.is_some(),
                    read(&host.app_state()),
                );
            std::thread::sleep(Duration::from_millis(2));
        }
        replay
    };
    wait(&mut host, &mut input, "Draw", &|host, _| {
        host.openfx_pointer_target(1.0).is_some()
    });
    let expects_raster = minor == 0;
    assert_eq!(
        host.selected_openfx_overlay_raster().is_some(),
        expects_raster
    );
    let (binding, projection) = host.openfx_pointer_target(1.0).unwrap();
    let position = |dx, dy| {
        let [x, y] = projection.map_point([center[0] + original[0] + dx, center[1] + dy]).unwrap();
        Point::new(x as f32, y as f32)
    };
    let shift = |phase| KeyAction {
        physical: PhysicalKey::Code(KeyCode::ShiftLeft),
        phase,
        symbol: 0xffe1,
        text: String::new(),
        fallback: Some(keyboard_route_plan(
            &Key::Named(NamedKey::Shift),
            None,
            matches!(phase, OverlayKeyPhase::Down),
            Modifiers::none(),
        )),
    };
    let modifiers = Modifiers::none();
    let dx = base / 8.0;
    let dy = base / 16.0;
    let initial_focus = viewer.filter(|_| !preheld);
    assert_eq!(
        input.offer_action(&host, initial_focus, 1.0, shift(OverlayKeyPhase::Down)),
        !preheld
    );
    assert!(input.offer_pointer(
        &host,
        viewer,
        1.0,
        &UiEvent::MouseDown {
            position: position(0.0, 0.0),
            button: MouseButton::Left,
            modifiers,
        }
    ));
    assert!(input.offer_pointer(
        &host,
        None,
        1.0,
        &UiEvent::MouseMove { position: position(dx, dy), modifiers }
    ));
    let expected_down = (!preheld).then(|| shift(OverlayKeyPhase::Down).fallback.unwrap());
    assert_eq!(
        wait(
            &mut host,
            &mut input,
            "constrained motion",
            &|host, _| read(&host.app_state())[0] != original[0]
        ),
        expected_down.into_iter().collect::<Vec<_>>(),
    );
    let horizontal = read(&host.app_state());
    assert!(
        (horizontal[0] - original[0] - dx).abs() < 1.0 && (horizontal[1] - original[1]).abs() < 1.0,
        "Shift did not constrain Translate: {horizontal:?}"
    );
    assert!(input.offer_action(&host, viewer, 1.0, shift(OverlayKeyPhase::Up)));
    let end = position(2.0 * dx, 2.0 * dy);
    assert!(input.offer_pointer(
        &host,
        None,
        1.0,
        &UiEvent::MouseMove { position: end, modifiers }
    ));
    assert!(input.offer_pointer(
        &host,
        None,
        1.0,
        &UiEvent::MouseUp {
            position: end,
            button: MouseButton::Left,
            modifiers,
        }
    ));
    assert_eq!(
        wait(
            &mut host,
            &mut input,
            "unconstrained motion and release",
            &|_, input| !input.owns_input()
        ),
        [shift(OverlayKeyPhase::Up).fallback.unwrap()]
    );
    let settled = read(&host.app_state());
    assert!(
        (settled[0] - original[0] - 2.0 * dx).abs() < 1.0
            && (settled[1] - original[1] - dy).abs() < 1.0,
        "releasing Shift did not restore both axes: {settled:?}"
    );
    assert!(host.app_state().native_viewer_parameter_gesture().is_none());
    assert_eq!(
        host.app_state().authoring_history().unwrap().diagnostics().undo_entries,
        history.undo_entries + 1
    );
    wait(&mut host, &mut input, "final Draw", &|host, _| {
        host.openfx_pointer_target(1.0).is_some()
    });
    assert_eq!(
        host.selected_openfx_overlay_raster().is_some(),
        expects_raster
    );
    assert!(binding
        .frame
        .origin()
        .same_instance(host.openfx_pointer_target(1.0).unwrap().0.frame.origin()));
    host.dispatch_editor_action(Action::Undo).unwrap();
    assert_eq!(read(&host.app_state()), original);
    host.dispatch_editor_action(Action::Redo).unwrap();
    assert_eq!(read(&host.app_state()), settled);
}

fn qualify_native_cpu_raster_overlay(verify_pixels: bool, legacy: bool) {
    use crate::app::preview_viewer_overlay::ViewerOverlayWorker;
    let (state, clip_id, effect_id, comparison_still) = if legacy {
        legacy_overlay_fixture(verify_pixels, [160, 48])
    } else {
        authored_overlay_fixture(verify_pixels, 16)
    };
    let occurrence = effect_id.into();

    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        temp_preferences_path("native-raster-overlay"),
    );
    let (layout_width, layout_height, density) = if legacy {
        (2048, 900, 2)
    } else {
        (1472, 900, 1)
    };
    let framebuffer_size = (layout_width * density, layout_height * density);
    let density = density as f32;
    let bounds = Rect::new(0.0, 0.0, layout_width as f32, layout_height as f32);
    TreeWalker::layout(host.active_root_mut(), bounds);
    host.request_viewer_cpu_fallback("exercise the Window's real CPU raster fallback");
    host.refresh_window_preview_state();
    let wait_until = |host: &mut AppUiHost,
                      stage: &str,
                      condition: &mut dyn FnMut(&AppUiHost) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            host.poll_background_tasks(bounds);
            if condition(host) {
                break;
            }
            if Instant::now() >= deadline {
                let preview = host.preview_service.diagnostics();
                let presentation = host.window_preview_state.borrow();
                let state = match &*presentation {
                    ViewerPreviewState::Ready(_) => "ready",
                    ViewerPreviewState::Stale(_) => "stale",
                    _ => "no visible frame",
                };
                panic!("{stage} did not settle: {state}, selected={}, composited={}, last_failure={:?}",
                        host.openfx_overlay_selection.is_some(),
                        preview.composite_color_path_summary().composite_plans(),
                        preview.last_gpu_loading_reason);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    wait_until(&mut host, "CPU raster publication", &mut |host| {
        host.presented_openfx_frame(occurrence).is_some()
    });
    if verify_pixels {
        // Selecting through the real route installs the native Inspector
        // section. A refresh must bind a replacement still ticket after
        // the initial raster's ticket has already been consumed.
        use crate::app::product_action::{VisualEffectProductAction, VisualEffectTargetPayload};
        let actions = PendingUiActions::default();
        actions.push(
            ProductAction::VisualEffect(VisualEffectProductAction::Select(
                VisualEffectTargetPayload { clip_id, effect_id },
            ))
            .into_external_action(),
        );
        let before = host.presented_openfx_frame(occurrence).unwrap();
        assert!(host.app_state.borrow().pending_playback_frame_demand_identity().is_none());
        host.drain_pending_actions(&actions, bounds, &mondrian_platform::SystemPlatformService);
        host.sync_native_visual_gui_presence();
        assert!(host.app_state.borrow().pending_playback_frame_demand_identity().is_some());
        host.refresh_if_dirty(bounds);
        wait_until(
            &mut host,
            "CPU raster after Inspector activation",
            &mut |host| {
                host.presented_openfx_frame(occurrence).is_some_and(|frame| frame != before)
            },
        );
    } else {
        host.app_state.borrow_mut().select_effect_by_id(clip_id, effect_id).unwrap();
        TreeWalker::layout(host.active_root_mut(), bounds);
    }

    let frame = host.presented_openfx_frame(occurrence).unwrap();
    assert_eq!(frame.worker(), ViewerOverlayWorker::CpuFallback);
    assert!(matches!(
        *host.window_preview_state.borrow(),
        ViewerPreviewState::Ready(ViewerFrameContent::Raster(_))
    ));
    let theme = mondrian_ui_theme::current_theme();
    let mut framebuffer =
        verify_pixels.then(|| crate::app_ui::rendering::TestUiFramebuffer::new(framebuffer_size));
    let mut capture = |host: &AppUiHost| {
        framebuffer.as_mut().map(|framebuffer| {
            framebuffer.sync_openfx_overlay_texture(host.selected_openfx_overlay_raster());
            let mut encoder = mondrian_ui_renderer::DrawEncoder::new();
            TreeWalker::paint_clipped(host.active_root(), &mut encoder, &theme, bounds, density);
            framebuffer.render(encoder.finish_scaled(density))
        })
    };
    host.update_selected_openfx_overlay(&theme, density);
    let binding = host
        .openfx_overlay_selection
        .as_ref()
        .expect("selected raster overlay")
        .binding
        .clone();
    if verify_pixels {
        wait_until(&mut host, "CPU raster Draw", &mut |host| {
            host.preview_service.has_viewer_overlay_draw()
        });
        // Capture both sides of the paint-turn consumer without polling
        // unrelated UI background tasks between framebuffer snapshots.
        let before = capture(&host).unwrap();
        host.update_selected_openfx_overlay(&theme, density);
        assert!(
            host.openfx_pointer_target(density).is_some(),
            "the actual Draw must install a Viewer overlay"
        );
        if legacy {
            let extent = host.selected_openfx_overlay_raster().unwrap().raster.extent;
            assert!(
                extent[0] > 2048,
                "exercise a real overlay wider than the UI atlas: {extent:?}"
            );
        }
        let with_overlay = capture(&host).unwrap();
        let viewer = host.viewer_presentation_geometry(density).unwrap().visible_rect;
        let set_comparison = |host: &mut AppUiHost, still_id| {
            use crate::app::product_action::{
                GalleryComparisonLayout, GallerySetComparisonPayload,
            };
            let actions = PendingUiActions::default();
            actions.push(crate::app::ui_actions::gallery_set_comparison_action(
                GallerySetComparisonPayload {
                    still_id,
                    layout: GalleryComparisonLayout::WipeVertical { position: 0.25 },
                },
            ));
            host.drain_pending_actions(&actions, bounds, &mondrian_platform::SystemPlatformService);
            assert_eq!(
                host.app_state.borrow().gallery_comparison().map(|reference| reference.still_id),
                still_id,
            );
            assert!(host.app_state.borrow().primary_selected_effect().is_some());
            assert_eq!(host.presented_openfx_frame(occurrence), Some(frame));
            host.update_selected_openfx_overlay(&theme, density);
        };
        set_comparison(&mut host, comparison_still);
        assert!(host.openfx_overlay_selection.is_none());
        assert!(!host.preview_service.has_viewer_overlay_draw());
        let compared = capture(&host).unwrap();
        // Inspect well inside the frozen side, away from the split marker.
        let x = ((viewer.x + viewer.width / 8.0) * density) as usize;
        let y = ((viewer.y + viewer.height / 2.0) * density) as usize;
        let sample = (y * framebuffer_size.0 as usize + x) * 4;
        assert_ne!(compared[sample..sample + 4], before[sample..sample + 4]);
        drop(compared);

        set_comparison(&mut host, None);
        assert!(host.openfx_overlay_selection.is_some());
        wait_until(&mut host, "CPU raster Draw after comparison", &mut |host| {
            host.preview_service.has_viewer_overlay_draw()
        });
        host.update_selected_openfx_overlay(&theme, density);
        let restored = capture(&host).unwrap();
        host.app_state.borrow_mut().clear_selection();
        host.update_selected_openfx_overlay(&theme, density);
        assert!(host.openfx_overlay_selection.is_none());
        let cleared = capture(&host).unwrap();
        let differs = |a: &[u8], b: &[u8]| a.iter().zip(b).any(|(a, b)| a.abs_diff(*b) > 1);
        // The renderer's conservative GPU scissor includes pixels whose
        // cells intersect the fractional Viewer bounds.
        let left = (viewer.x * density).floor() as u32;
        let right = ((viewer.x + viewer.width) * density).ceil() as u32;
        let top = (viewer.y * density).floor() as u32;
        let bottom = ((viewer.y + viewer.height) * density).ceil() as u32;
        let mut changed_pixels = 0;
        for (index, (((before, drawn), cleared), restored)) in before
            .chunks_exact(4)
            .zip(with_overlay.chunks_exact(4))
            .zip(cleared.chunks_exact(4))
            .zip(restored.chunks_exact(4))
            .enumerate()
        {
            let x = index as u32 % framebuffer_size.0;
            let y = index as u32 / framebuffer_size.0;
            let inside = (left..right).contains(&x) && (top..bottom).contains(&y);
            if differs(before, drawn) {
                assert!(inside, "overlay painted outside Viewer {viewer:?} at ({x}, {y}): {before:?} -> {drawn:?}");
                changed_pixels += 1;
            }
            if inside {
                assert!(
                    !differs(before, cleared),
                    "overlay survived deselection at ({x}, {y})"
                );
                assert!(
                    !differs(drawn, restored),
                    "overlay failed to return at ({x}, {y})"
                );
            }
        }
        assert!(
            changed_pixels > 0,
            "native Draw never reached the Viewer framebuffer"
        );
    } else {
        let mut drawn = None;
        wait_until(&mut host, "CPU raster Draw", &mut |host| {
            drawn = host.preview_service.take_viewer_overlay_draw(&binding);
            drawn.is_some()
        });
        let draw = drawn.unwrap();
        assert!(matches!(
            draw.completion.result,
            crate::openfx_host::OverlayResult::Drawn { .. }
        ));
        assert!(draw.projection.is_some());
    }

    let visible = host.window_preview_state.replace(test_window_raster("different-picture"));
    assert!(host.presented_openfx_frame(occurrence).is_none());
    host.window_preview_state.replace(visible);
    let mut state = host.app_state.borrow_mut();
    let next = state.current_frame() + 1;
    state.seek(next).unwrap();
    drop(state);
    assert!(host.presented_openfx_frame(occurrence).is_none());
}

#[test]
#[ignore = "requires the native ViewerOverlayProbe, built product, and a Viewer GPU adapter"]
fn native_overlay_draw_matches_the_registered_gpu_viewer_texture() {
    qualify_native_gpu_viewer(false);
}

#[test]
#[ignore = "requires the native ViewerOverlayProbe, built product, and a Viewer GPU adapter"]
fn native_live_viewer_gesture_updates_pixels_and_restores_or_seals_once() {
    qualify_native_gpu_viewer(true);
}

#[test]
#[ignore = "requires ViewerOverlayProbe with private sync app mode, built Product, and a GPU adapter"]
fn native_viewer_private_sync_joins_save_and_undo() {
    assert_eq!(
        std::env::var("MONDRIAN_OPENFX_VIEWER_PRIVATE_SYNC").as_deref(),
        Ok("app")
    );
    qualify_native_gpu_viewer(true);
}

#[test]
#[ignore = "requires ViewerOverlayProbe command fixture, built Product, and a Viewer GPU adapter"]
fn native_private_sync_precedes_explicit_project_and_clip_snapshots() {
    let mode = std::env::var("MONDRIAN_OPENFX_VIEWER_PRIVATE_SYNC").unwrap();
    assert!(mode.starts_with("command-ui-"));
    qualify_native_gpu_viewer(false);
}

fn qualify_explicit_openfx_persistence(
    host: &mut AppUiHost,
    bounds: Rect,
    clip_id: mondrian_core::ClipId,
    effect_id: mondrian_core::EffectId,
    mode: &str,
) {
    use mondrian_core::PropertyValue;
    let author = host.openfx_pointer_author_target().expect("selected native author");
    let frame = host.presented_openfx_frame(effect_id.into()).expect("published native owner");
    assert!(host
        .root
        .native_visual_gui_registry()
        .owns_open_editor(&author.view, frame.origin().processor_owner(),));
    if matches!(mode, "command-ui-text" | "command-ui-text-unbound") {
        qualify_explicit_openfx_text_save(
            host,
            bounds,
            clip_id,
            effect_id,
            mode == "command-ui-text",
        );
        return;
    }
    let numeric = mode == "command-ui-numeric";
    let parameter = if numeric { "Amount" } else { "Private State" };
    let initial = if numeric {
        PropertyValue::Double(0.25)
    } else {
        PropertyValue::Text("committed".into())
    };
    let value = |state: &AppState, clip_id| {
        let clip = state.active_sequence().unwrap().find_clip(clip_id).unwrap();
        let effect = &clip.effects[0];
        let path = mondrian_core::effect_data::namespaced_effect_path(
            effect.id,
            &crate::openfx_effect::openfx_parameter_path(parameter),
        );
        let property = effect.properties.property(&path).unwrap();
        assert!(property.descriptor.ui_metadata.hidden_in_inspector);
        property.static_value().clone()
    };
    assert_eq!(value(&host.app_state(), clip_id), initial);
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("explicit-private.mdp");
    let action = if mode == "command-ui-copy" {
        Action::Copy
    } else {
        Action::SaveProjectAs(target.clone())
    };
    host.dispatch_editor_action(action).unwrap();
    assert!(host.pending_openfx_state_command.is_some());
    assert_eq!(value(&host.app_state(), clip_id), initial);
    assert!(!target.exists());
    if mode == "command-ui-race" {
        std::fs::write(&target, b"created after confirmation").unwrap();
    }
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        host.poll_background_tasks(bounds);
        let state = host.app_state();
        if host.pending_openfx_state_command.is_none() {
            let finished = match mode {
                "command-ui-copy" => state.has_clip_clipboard(),
                "command-ui-fail" | "command-ui-race" => {
                    state.status_hint().is_some_and(|(_, is_error)| *is_error)
                }
                _ => state.current_project_path() == Some(target.as_path()),
            };
            if finished {
                break;
            }
        }
        assert!(
            Instant::now() < deadline,
            "explicit persistence did not settle"
        );
        drop(state);
        std::thread::sleep(Duration::from_millis(3));
    }
    if mode == "command-ui-fail" {
        assert!(!target.exists());
        assert_eq!(
            value(&host.app_state(), clip_id),
            PropertyValue::Text("committed".into())
        );
        return;
    }
    let synced = if numeric {
        PropertyValue::Double(0.6250000000000001)
    } else {
        PropertyValue::Text("opaque-β\nline 2".into())
    };
    assert_eq!(value(&host.app_state(), clip_id), synced);
    if mode == "command-ui-copy" {
        let mut state = host.app_state.borrow_mut();
        assert_eq!(state.paste_clip_clipboard_at_frame(96).unwrap(), 1);
        let pasted = state.primary_selected_clip().unwrap().clip_id;
        assert_ne!(pasted, clip_id);
        assert_eq!(value(&state, pasted), synced);
    } else if mode == "command-ui-race" {
        assert_eq!(
            std::fs::read(&target).unwrap(),
            b"created after confirmation"
        );
    } else {
        let mut reopened = AppState::new();
        reopened.open_project_file(target).unwrap();
        assert_eq!(value(&reopened, clip_id), synced);
        reopened.close_project().unwrap();
    }
}

fn qualify_explicit_openfx_text_save(
    host: &mut AppUiHost,
    bounds: Rect,
    clip_id: mondrian_core::ClipId,
    effect_id: mondrian_core::EffectId,
    already_saved: bool,
) {
    use mondrian_core::{ParameterResourceReference, PropertyValue};
    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("plugin-state.mdp");
    let resource = directory.path().join("sync-resource.dat");
    std::fs::write(&resource, b"OpenFX state resource fixture").unwrap();
    let project_before = host.app_state().current_project_path().map(Path::to_path_buf);
    let archived_before = if already_saved {
        host.app_state.borrow_mut().save_project_file_as(target.clone()).unwrap();
        Some(std::fs::read(&target).unwrap())
    } else {
        assert!(project_before
            .as_deref()
            .and_then(Path::parent)
            .is_none_or(|parent| !parent.is_absolute()));
        None
    };
    let state_values = |state: &AppState| {
        let clip = state.active_sequence().unwrap().find_clip(clip_id).unwrap();
        let effect = clip.effects.iter().find(|effect| effect.id == effect_id).unwrap();
        ["Private Text", "Private Resource"].map(|name| {
            let path = mondrian_core::effect_data::namespaced_effect_path(
                effect.id,
                &crate::openfx_effect::openfx_parameter_path(name),
            );
            let property = effect.properties.property(&path).unwrap();
            assert!(property.descriptor.ui_metadata.hidden_in_inspector);
            property.static_value().clone()
        })
    };
    let initial = [
        PropertyValue::Text(String::new()),
        PropertyValue::Resource(ParameterResourceReference::Unbound),
    ];
    assert_eq!(state_values(&host.app_state()), initial);
    host.dispatch_editor_action(if already_saved {
        Action::SaveProject
    } else {
        Action::SaveProjectAs(target.clone())
    })
    .unwrap();
    assert!(host.pending_openfx_state_command.is_some());
    assert_eq!(state_values(&host.app_state()), initial);
    let deadline = Instant::now() + Duration::from_secs(8);
    let Some(before) = archived_before else {
        // Observe the status at the synchronization boundary, before
        // unrelated background producers publish their next status.
        while !host.poll_openfx_state_command() {
            assert!(Instant::now() < deadline, "OpenFX rejection did not settle");
            std::thread::sleep(Duration::from_millis(3));
        }
        let state = host.app_state();
        assert!(state.status_hint().is_some_and(|(_, error)| *error));
        assert_eq!(state.current_project_path(), project_before.as_deref());
        assert!(
            !target.exists(),
            "a relative path needs an absolute project directory"
        );
        assert_eq!(state_values(&state), initial);
        return;
    };
    assert_eq!(std::fs::read(&target).unwrap(), before);
    loop {
        host.poll_background_tasks(bounds);
        if host.pending_openfx_state_command.is_none()
            && std::fs::read(&target).is_ok_and(|after| after != before)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "OpenFX text synchronization did not settle"
        );
        std::thread::sleep(Duration::from_millis(3));
    }
    let synced = [
        PropertyValue::Text("staged-β\nsecond line".to_owned()),
        PropertyValue::Resource(ParameterResourceReference::ExternalFile { path: resource.into() }),
    ];
    assert_eq!(state_values(&host.app_state()), synced);
    let mut reopened = AppState::new();
    reopened.open_project_file(target).unwrap();
    assert_eq!(state_values(&reopened), synced);
    reopened.close_project().unwrap();
}

#[test]
#[ignore = "requires official SDK Custom, the normal Product, and a Viewer GPU adapter"]
fn legacy_overlay_rebinds_to_the_current_gpu_viewer_texture() {
    qualify_native_gpu_overlay(false, true);
}

fn qualify_native_gpu_viewer(live: bool) {
    qualify_native_gpu_overlay(live, false);
}

fn qualify_native_gpu_overlay(live: bool, legacy: bool) {
    use crate::app::preview_viewer_overlay::ViewerOverlayWorker;
    use crate::app_ui::rendering::TestUiFramebuffer;
    use mondrian_ui_renderer::{DrawEncoder, ExternalTextureKey};

    let (mut state, clip_id, effect_id, _) = if legacy {
        legacy_overlay_fixture(false, [160, 48])
    } else {
        authored_overlay_fixture(false, 64)
    };
    let sync_mode = if legacy {
        Err(std::env::VarError::NotPresent)
    } else {
        std::env::var("MONDRIAN_OPENFX_VIEWER_PRIVATE_SYNC")
    };
    if sync_mode.as_deref() == Ok("command-ui-text-unbound") {
        state.test_set_project_path(PathBuf::from("unbound-fixture.mdp"));
    }
    let equivalent_directory = (sync_mode.as_deref() == Ok("command-ui-text-equivalent"))
        .then(|| tempfile::tempdir().unwrap());
    let clip = state.active_sequence_mut_uncommitted().unwrap().find_clip_mut(clip_id).unwrap();
    let effect = clip.effects.iter_mut().find(|effect| effect.id == effect_id).unwrap();
    if !legacy {
        let pattern_path = effect
            .properties
            .iter()
            .find(|(_, property)| property.descriptor.display_name == "Spatial Pattern")
            .map(|(path, _)| path.to_owned())
            .expect("native pattern parameter");
        effect
            .properties
            .set_static_value(&pattern_path, mondrian_core::PropertyValue::Bool(true))
            .expect("enable asymmetric native picture");
    }
    if let Some(directory) = &equivalent_directory {
        use mondrian_core::{ParameterResourceReference, PropertyValue};
        let resource = directory.path().join("sync-resource.dat");
        std::fs::write(&resource, b"OpenFX equivalent resource fixture").unwrap();
        for (name, value) in [
            (
                "Private Text",
                PropertyValue::Text("staged-β\nsecond line".into()),
            ),
            (
                "Private Resource",
                PropertyValue::Resource(ParameterResourceReference::ExternalFile {
                    path: resource.into(),
                }),
            ),
        ] {
            let path = mondrian_core::effect_data::namespaced_effect_path(
                effect_id,
                &crate::openfx_effect::openfx_parameter_path(name),
            );
            effect.properties.set_static_value(&path, value).unwrap();
        }
        state.save_project_file_as(directory.path().join("existing.mdp")).unwrap();
    }
    if live {
        use crate::app::product_action::ViewerSetPreviewResolutionScalePayload;
        // Compare with Export at the same resolution regardless of the product default.
        state
            .dispatch_action(
                crate::app::ui_actions::viewer_set_preview_resolution_scale_action(
                    ViewerSetPreviewResolutionScalePayload { scale: 1.0 },
                ),
            )
            .unwrap();
    }
    state.select_effect_by_id(clip_id, effect_id).expect("select fixture effect");
    let occurrence = effect_id.into();
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        temp_preferences_path("native-gpu-overlay"),
    );
    let size = (1472, 900);
    let bounds = Rect::new(0.0, 0.0, size.0 as f32, size.1 as f32);
    TreeWalker::layout(host.active_root_mut(), bounds);
    let mut framebuffer = TestUiFramebuffer::new_with_viewer_gpu(size);
    let prepare_picture = |host: &mut AppUiHost| {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match host.gpu_preview_frame_for_current_state() {
                PreviewGpuFrameState::Ready(frame) => break frame,
                PreviewGpuFrameState::Loading => {}
                _ => panic!("native Generator could not prepare an ordinary GPU picture"),
            }
            host.poll_background_tasks(bounds);
            assert!(
                Instant::now() < deadline,
                "native GPU Viewer frame did not become ready"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    let register_picture = |host: &AppUiHost,
                            framebuffer: &mut TestUiFramebuffer,
                            frame: &mut PreviewGpuFrame,
                            spatial,
                            key| {
        if legacy {
            framebuffer.register_heterogeneous_viewer_frame(host, frame, spatial, key)
        } else {
            framebuffer.register_viewer_frame(frame, spatial, key)
        }
    };
    let mut frame = prepare_picture(&mut host);
    assert!(host.presented_openfx_frame(occurrence).is_none());
    assert!(host.preflight_viewer_gpu_presentation(frame.presentation_ticket()));
    let spatial = host.viewer_presentation_geometry(1.0).expect("laid-out Viewer").presentation;
    let key = ExternalTextureKey::new("native-overlay-gpu-texture").unwrap();
    let _output = register_picture(&host, &mut framebuffer, &mut frame, spatial, key.clone());
    assert!(matches!(
        host.set_external_viewer_frame(&frame, key.as_str(), spatial),
        FramePresentationDisposition::Presented(_)
    ));
    host.refresh_if_dirty(bounds);
    let visible = host.presented_openfx_frame(occurrence).expect("published native frame origin");
    if let Ok(mode) = sync_mode
        && mode.starts_with("command-ui-")
    {
        if mode == "command-ui-text-equivalent" {
            let author = host.openfx_pointer_author_target().unwrap();
            host.dispatch_editor_action(Action::Copy).unwrap();
            assert!(host.pending_openfx_state_command.is_some());
            let deadline = Instant::now() + Duration::from_secs(8);
            while !host.app_state().has_clip_clipboard() {
                host.poll_background_tasks(bounds);
                assert!(
                    Instant::now() < deadline,
                    "OpenFX equivalent resource Copy did not finish"
                );
                std::thread::sleep(Duration::from_millis(3));
            }
            assert!(host.pending_openfx_state_command.is_none());
            assert!(host.app_state().native_visual_author_view_is_current(&author.view));
        } else {
            qualify_explicit_openfx_persistence(&mut host, bounds, clip_id, effect_id, &mode);
        }
        if matches!(
            mode.as_str(),
            "command-ui-text" | "command-ui-text-equivalent"
        ) {
            let frame = prepare_picture(&mut host);
            assert!(host.preflight_viewer_gpu_presentation(frame.presentation_ticket()));
            let spatial = host.viewer_presentation_geometry(1.0).unwrap().presentation;
            let key = ExternalTextureKey::new("native-openfx-restored-resources").unwrap();
            let _output = framebuffer.register_viewer_frame(&frame, spatial, key.clone());
            assert!(matches!(
                host.set_external_viewer_frame(&frame, key.as_str(), spatial),
                FramePresentationDisposition::Presented(_)
            ));
            let restored = host.presented_openfx_frame(occurrence).unwrap();
            assert!(!restored.origin().same_instance(visible.origin()));
            let log = std::env::var_os("MONDRIAN_OPENFX_VIEWER_OVERLAY_LOG").unwrap();
            assert!(std::fs::read_to_string(log)
                .unwrap()
                .lines()
                .any(|line| line == "private-resource-ready"));
        }
        return;
    }
    // The filter uses the visual execution worker and keeps its owner
    // across the CPU-prefix → GPU-suffix hand-off.
    let worker = if legacy {
        ViewerOverlayWorker::VisualExecution
    } else {
        ViewerOverlayWorker::CpuFallback
    };
    assert_eq!(visible.worker(), worker);

    let theme = mondrian_ui_theme::current_theme();
    let capture = |host: &AppUiHost, framebuffer: &mut TestUiFramebuffer| {
        framebuffer.sync_openfx_overlay_texture(host.selected_openfx_overlay_raster());
        let mut encoder = DrawEncoder::new();
        TreeWalker::paint_clipped(host.active_root(), &mut encoder, &theme, bounds, 1.0);
        framebuffer.render(encoder.finish_scaled(1.0))
    };
    let picture_pixel = |pixels: &[u8], viewer: Rect, [u, v]: [f32; 2]| {
        let x = (viewer.x + viewer.width * u).floor() as usize;
        let y = (viewer.y + viewer.height * v).floor() as usize;
        let index = (y * size.0 as usize + x) * 4;
        <[u8; 4]>::try_from(&pixels[index..index + 4]).unwrap()
    };
    let before = capture(&host, &mut framebuffer);
    let viewer = host.viewer_presentation_geometry(1.0).unwrap().visible_rect;
    let top_left = picture_pixel(&before, viewer, [0.25, 0.25]);
    let top_right = picture_pixel(&before, viewer, [0.75, 0.25]);
    let bottom_left = picture_pixel(&before, viewer, [0.25, 0.75]);
    assert_eq!(top_left[3], 255);
    if !legacy {
        assert!(
            top_right[0] > top_left[0],
            "fixture has a horizontal red step"
        );
        assert!(
            bottom_left[1] > top_left[1],
            "fixture has a vertical green step"
        );
    }

    host.update_selected_openfx_overlay(&theme, 1.0);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !host.preview_service.has_viewer_overlay_draw() {
        host.poll_background_tasks(bounds);
        assert!(
            Instant::now() < deadline,
            "native GPU Viewer Draw did not arrive"
        );
        std::thread::sleep(Duration::from_millis(1));
    }

    // Stall the consumer through a whole native execution budget after
    // the worker has replied. The same texture and geometry still own it.
    std::thread::sleep(crate::app::preview_viewer_overlay::VIEWER_OVERLAY_DRAW_BUDGET);
    assert!(host.preview_service.has_viewer_overlay_draw());
    host.update_selected_openfx_overlay(&theme, 1.0);
    let after = capture(&host, &mut framebuffer);
    let assert_clipped_pixels = |before: &[u8], after: &[u8], viewer: Rect| {
        let mut changed = false;
        for (index, (a, b)) in before.chunks_exact(4).zip(after.chunks_exact(4)).enumerate() {
            if a.iter().zip(b).any(|(a, b)| a.abs_diff(*b) > 1) {
                let point = Point::new(
                    (index % size.0 as usize) as f32 + 0.5,
                    (index / size.0 as usize) as f32 + 0.5,
                );
                assert!(
                    viewer.contains(point),
                    "native overlay painted outside {viewer:?} at {point:?}"
                );
                changed = true;
            }
        }
        assert!(changed, "GPU Viewer lost the native Draw");
    };
    assert_clipped_pixels(&before, &after, viewer);

    // The widget no longer samples the old spatial texture at the new
    // display density. Draw authority must disappear on the same turn.
    assert_ne!(
        host.viewer_presentation_geometry(2.0).unwrap().presentation,
        spatial
    );
    host.update_selected_openfx_overlay(&theme, 2.0);
    assert!(host.openfx_overlay_selection.is_none());
    assert!(!host.preview_service.has_viewer_overlay_draw());
    host.update_selected_openfx_overlay(&theme, 1.0);
    assert!(host.openfx_overlay_selection.is_some());

    let actions = PendingUiActions::default();
    actions.push(crate::app::ui_actions::viewer_set_zoom_scale_action(
        crate::app::ui_actions::ViewerSetZoomScalePayload { scale: Some(16.0) },
    ));
    host.drain_pending_actions(&actions, bounds, &mondrian_platform::SystemPlatformService);
    let cropped = host.viewer_presentation_geometry(1.0).unwrap();
    assert_ne!(cropped.presentation, spatial);
    let source = cropped.presentation.normalized_source_rect();
    assert!(source.width < 1.0 && source.height < 1.0);
    assert_eq!(host.presented_openfx_frame(occurrence), Some(visible));
    host.update_selected_openfx_overlay(&theme, 1.0);
    assert!(host.openfx_overlay_selection.is_none());
    assert!(!host.preview_service.has_viewer_overlay_draw());

    host.clear_external_viewer_frame();
    host.update_selected_openfx_overlay(&theme, 1.0);
    assert!(host.presented_openfx_frame(occurrence).is_none());
    assert!(host.openfx_overlay_selection.is_none());
    assert!(framebuffer.unregister_viewer_frame(&key));
    drop(_output);

    // The Window retires the old spatial carrier before asking the same
    // Playback authority to renew the still. The replacement has its own
    // texture and must re-establish an actual native origin.
    host.renew_still_frame_demand_after_output_retirement().unwrap();
    let mut replacement = prepare_picture(&mut host);
    let key = ExternalTextureKey::new("cropped-native-overlay-gpu-texture").unwrap();
    let _output = register_picture(
        &host,
        &mut framebuffer,
        &mut replacement,
        cropped.presentation,
        key.clone(),
    );
    assert!(matches!(
        host.set_external_viewer_frame(&replacement, key.as_str(), cropped.presentation),
        FramePresentationDisposition::Presented(_)
    ));
    host.refresh_if_dirty(bounds);
    let replacement_origin = host.presented_openfx_frame(occurrence).unwrap();
    assert_eq!(replacement_origin.worker(), worker);
    let pixels = capture(&host, &mut framebuffer);
    for [u, v] in [[0.25, 0.25], [0.75, 0.25], [0.25, 0.75], [0.75, 0.75]] {
        let base = picture_pixel(
            &before,
            viewer,
            [source.x + source.width * u, source.y + source.height * v],
        );
        let sample = picture_pixel(&pixels, cropped.visible_rect, [u, v]);
        assert!(
            base.iter()
                .zip(sample)
                .all(|(reference, actual)| reference.abs_diff(actual) <= 1),
            "cropped sample at {u}, {v}: expected {base:?}, got {sample:?}",
        );
    }

    host.update_selected_openfx_overlay(&theme, 1.0);
    let binding = host
        .openfx_overlay_selection
        .as_ref()
        .expect("cropped texture can Draw")
        .binding
        .clone();
    assert_eq!(binding.frame, replacement_origin);
    assert_eq!(binding.texture_key, key.as_str());
    let deadline = Instant::now() + Duration::from_secs(5);
    if legacy {
        while !host.preview_service.has_viewer_overlay_draw() {
            host.poll_background_tasks(bounds);
            assert!(
                Instant::now() < deadline,
                "legacy cropped Viewer Draw did not arrive"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        host.update_selected_openfx_overlay(&theme, 1.0);
        let (presented, projection) = host.openfx_pointer_target(1.0).unwrap();
        assert_eq!(presented, binding);
        assert_eq!(projection.clip(), cropped.visible_rect);
        let upload = host.selected_openfx_overlay_raster().unwrap();
        assert_eq!(
            upload.raster.extent,
            [
                cropped.presentation.output_width,
                cropped.presentation.output_height,
            ]
        );
        assert_clipped_pixels(
            &pixels,
            &capture(&host, &mut framebuffer),
            cropped.visible_rect,
        );
        return;
    }
    let draw = loop {
        if let Some(draw) = host.preview_service.take_viewer_overlay_draw(&binding) {
            break draw;
        }
        host.poll_background_tasks(bounds);
        assert!(
            Instant::now() < deadline,
            "native cropped Viewer Draw did not arrive"
        );
        std::thread::sleep(Duration::from_millis(1));
    };
    assert!(matches!(
        draw.completion.result,
        crate::openfx_host::OverlayResult::Drawn { .. }
    ));
    let projection = draw.projection.unwrap();
    assert_eq!(projection.clip(), cropped.visible_rect);

    use crate::openfx_host::{OverlayInput, OverlayResult};
    let focus = host
        .preview_service
        .submit_viewer_overlay_input(binding.clone(), OverlayInput::GainFocus)
        .expect("admit input on the accepted frame's worker");
    host.preview_service.cancel_viewer_overlay_draw();
    let result = focus.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
    assert_eq!(
        result.result,
        OverlayResult::Input {
            status: 14,
            redraw: false,
            edits: Vec::new(),
            edit_label: None,
            key_edit_group: None
        }
    );
    let loss = host
        .preview_service
        .submit_viewer_overlay_input(binding.clone(), OverlayInput::LoseFocus)
        .expect("admit matching focus loss");
    let result = loss.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
    assert_eq!(
        result.result,
        OverlayResult::Input {
            status: 0,
            redraw: false,
            edits: Vec::new(),
            edit_label: None,
            key_edit_group: None
        }
    );

    use crate::app_ui::openfx_pointer::OpenFxPointer;
    use mondrian_ui_core::types::{Modifiers, MouseButton, UiEvent};
    for (fraction, claimed, cancelled) in [
        (0.25, false, false),
        (0.75, true, false),
        (0.75, false, true),
    ] {
        let point = Point::new(
            cropped.visible_rect.x + cropped.visible_rect.width * fraction,
            cropped.visible_rect.y + cropped.visible_rect.height * 0.5,
        );
        let press = UiEvent::MouseDown {
            position: point,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        };
        let release = UiEvent::MouseUp {
            position: point,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        };
        let mut pointer = OpenFxPointer::default();
        let mut submit = |binding: &crate::app::preview_viewer_overlay::ViewerOverlayBinding,
                          input| {
            host.submit_openfx_pointer_input(binding, input)
        };
        assert!(pointer.press(&press, binding.clone(), projection, None, &mut submit));
        if claimed {
            assert!(pointer
                .buffer(&UiEvent::MouseMove { position: point, modifiers: Modifiers::none() }));
        }
        if cancelled {
            pointer.window_blur();
            assert!(!pointer.buffer(&release));
        } else {
            assert!(
                pointer.buffer(&release),
                "hold release before asynchronous native claim"
            );
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut replay = Vec::new();
        let mut statuses = Vec::new();
        while pointer.binding().is_some() {
            let turn = pointer.poll(&mut submit);
            replay.extend(turn.replay);
            if let Some((_, result, _)) = turn.completion {
                let OverlayResult::Input { status, .. } = result.result else {
                    panic!("expected actual native input receipt: {:?}", result.result);
                };
                statuses.push(status);
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        if cancelled {
            assert!(replay.is_empty());
            assert_eq!(statuses, [14, 0]); // Focus and compensating LoseFocus
        } else if claimed {
            assert!(replay.is_empty());
            assert_eq!(statuses, [14, 0, 14, 0, 0]); // Focus, Down, Move, Up, LoseFocus
        } else {
            assert_eq!(replay.len(), 2);
            assert!(matches!(replay[0], UiEvent::MouseDown { position, .. } if position == point));
            assert!(matches!(replay[1], UiEvent::MouseUp { position, .. } if position == point));
            assert_eq!(statuses, [14, 14, 0]); // Focus, unclaimed Down, LoseFocus
        }
    }

    use crate::app_ui::openfx_pointer::DeferredPointerEvent;
    let button = |fraction: f32| {
        let position = Point::new(
            cropped.visible_rect.x + cropped.visible_rect.width * fraction,
            cropped.visible_rect.y + cropped.visible_rect.height * 0.5,
        );
        (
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
        )
    };
    let (left_down, left_up) = button(0.25);
    let (right_down, right_up) = button(0.75);
    let mut pointer = OpenFxPointer::default();
    let mut submit = |binding: &crate::app::preview_viewer_overlay::ViewerOverlayBinding, input| {
        host.submit_openfx_pointer_input(binding, input)
    };
    assert!(pointer.press(&left_down, binding.clone(), projection, None, &mut submit));
    assert!(pointer.buffer(&left_up));
    assert!(matches!(
        pointer.defer_live(&right_down),
        DeferredPointerEvent::Waiting
    ));
    assert!(matches!(
        pointer.defer_live(&right_up),
        DeferredPointerEvent::Waiting
    ));
    assert!(pointer.take_ready_deferred().is_none());

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut replay = Vec::new();
    let mut statuses = Vec::new();
    loop {
        let turn = pointer.poll(&mut submit);
        replay.extend(turn.replay);
        if let Some((_, result, _)) = turn.completion {
            let OverlayResult::Input { status, .. } = result.result else {
                panic!("expected actual native input receipt: {:?}", result.result);
            };
            statuses.push(status);
        }
        if let Some(event) = pointer.take_ready_deferred() {
            if matches!(event, UiEvent::MouseDown { .. }) {
                assert_eq!(
                    replay.len(),
                    2,
                    "first click must be replayed before the next claim"
                );
                assert!(pointer.press(&event, binding.clone(), projection, None, &mut submit));
            } else {
                assert!(pointer.buffer(&event));
            }
        } else if pointer.binding().is_none() {
            break;
        }
        assert!(Instant::now() < deadline, "deferred click must settle");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(statuses, [14, 14, 0, 14, 0, 0, 0]);
    assert!(matches!((&replay[0], &left_down),
            (UiEvent::MouseDown { position, .. }, UiEvent::MouseDown { position: original, .. }) if position == original));
    assert!(matches!((&replay[1], &left_up),
            (UiEvent::MouseUp { position, .. }, UiEvent::MouseUp { position: original, .. }) if position == original));

    // The previous checks use the read-only route. Deliberately exercise
    // the app's actual edit admission and completion on the accepted frame.
    assert!(host.preview_service.submit_viewer_overlay_draw(binding.clone()));
    let deadline = Instant::now() + Duration::from_secs(5);
    while host.openfx_pointer_target(1.0).is_none() {
        host.update_selected_openfx_overlay(&theme, 1.0);
        host.poll_background_tasks(bounds);
        assert!(
            Instant::now() < deadline,
            "the native Draw must install a pointer target"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    host.preview_service.cancel_viewer_overlay_draw();
    let parameter_values = |state: &AppState| {
        let effect = state
            .active_sequence()
            .unwrap()
            .find_clip(clip_id)
            .unwrap()
            .effects
            .iter()
            .find(|effect| effect.id == effect_id)
            .unwrap();
        [
            "Amount",
            "Spatial Pattern",
            "Position",
            "Radius",
            "Shape",
            "Tint",
            "Offset",
            "Color",
            "Shift",
            "Direction",
            "Variant",
        ]
        .map(|label| {
            effect
                .properties
                .iter()
                .find(|(_, property)| property.descriptor.display_name == label)
                .unwrap()
                .1
                .static_value()
                .clone()
        })
    };
    let before_edits = parameter_values(&host.app_state());
    assert_eq!(
        before_edits[2],
        mondrian_core::PropertyValue::DoubleVec2([16.0, 48.0])
    );
    let undo_count = |host: &AppUiHost| {
        host.app_state.borrow().authoring_history().unwrap().diagnostics().undo_entries
    };
    let before_undo = undo_count(&host);

    if live {
        let mut texture = key;
        let mut output_lease = Some(_output);
        let mut index = 0;
        let mut republish = |host: &mut AppUiHost,
                             framebuffer: &mut TestUiFramebuffer,
                             record_working_frame| {
            use crate::app::preview_execution::PreviewGpuWorkingInput;
            use mondrian_renderer::{ViewerGpuExecutionLayer, ViewerGpuSourceLayer};

            host.clear_external_viewer_frame();
            assert!(framebuffer.unregister_viewer_frame(&texture));
            drop(output_lease.take());
            // The Window can request its next frame before RedrawRequested.
            host.sync_native_visual_gui_presence();
            let registry = host.root.native_visual_gui_registry();
            let author = host.openfx_pointer_author_target().expect("current effect author view");
            assert!(registry.controller(&author.view).is_some());
            let revision = registry.revision();
            host.refresh_if_dirty(bounds);
            assert_eq!(
                registry.revision(),
                revision,
                "widget rebuild must keep the current GUI authority"
            );
            let frame = prepare_picture(host);
            assert!(host.preflight_viewer_gpu_presentation(frame.presentation_ticket()));
            let spatial = host.viewer_presentation_geometry(1.0).unwrap().presentation;
            index += 1;
            texture = ExternalTextureKey::new(format!("live-viewer-{index}")).unwrap();
            output_lease =
                Some(framebuffer.register_viewer_frame(&frame, spatial, texture.clone()));
            assert!(matches!(
                host.set_external_viewer_frame(&frame, texture.as_str(), spatial),
                FramePresentationDisposition::Presented(_)
            ));
            host.refresh_if_dirty(bounds);
            let deadline = Instant::now() + Duration::from_secs(5);
            while host.openfx_pointer_target(1.0).is_none() {
                host.update_selected_openfx_overlay(&theme, 1.0);
                host.poll_background_tasks(bounds);
                assert!(
                    Instant::now() < deadline,
                    "replacement Viewer target must arrive"
                );
                std::thread::sleep(Duration::from_millis(1));
            }
            let frame_pixels = capture(host, framebuffer);
            let display_pixel = picture_pixel(&frame_pixels, cropped.visible_rect, [0.25, 0.75]);
            let working_frame = if record_working_frame {
                let PreviewGpuWorkingInput::GpuComposite { layers } = &frame.working_input;
                let [ViewerGpuExecutionLayer::Source(source)] = layers.as_slice() else {
                    panic!("expected one working layer from the native Generator");
                };
                let ViewerGpuSourceLayer::Media { frame: Some(working), .. } = source.as_ref()
                else {
                    panic!("expected the actual Float32 frame submitted to the Viewer");
                };
                Some(working.clone())
            } else {
                None
            };
            (display_pixel, working_frame)
        };
        let initial_pixel = picture_pixel(&pixels, cropped.visible_rect, [0.25, 0.75]);
        let poll_until =
            |host: &mut AppUiHost,
             pointer: &mut OpenFxPointer,
             condition: &dyn Fn(&AppUiHost, &OpenFxPointer) -> bool| {
                let deadline = Instant::now() + Duration::from_secs(5);
                while !condition(host, pointer) {
                    let (replay, _) = host.poll_openfx_pointer(pointer, 1.0, false);
                    assert!(replay.is_empty(), "editable right press is captured");
                    assert!(
                        Instant::now() < deadline,
                        "native live gesture did not settle"
                    );
                    std::thread::sleep(Duration::from_millis(1));
                }
            };
        let directory = tempfile::tempdir().unwrap();
        let export_path = directory.path().join("viewer-gesture.exrseq");
        let test_private_sync =
            std::env::var("MONDRIAN_OPENFX_VIEWER_PRIVATE_SYNC").as_deref() == Ok("app");
        let private_value = |state: &AppState| {
            let effect = state
                .active_sequence()
                .unwrap()
                .find_clip(clip_id)
                .unwrap()
                .effects
                .iter()
                .find(|effect| effect.id == effect_id)
                .unwrap();
            let path = mondrian_core::effect_data::namespaced_effect_path(
                effect_id,
                &crate::openfx_effect::openfx_parameter_path("Private State"),
            );
            effect.properties.property(&path).unwrap().static_value().clone()
        };
        let initial_private = mondrian_core::PropertyValue::Text("committed".into());
        let synced_private = mondrian_core::PropertyValue::Text("opaque-β\nline 2".into());
        if test_private_sync {
            assert_eq!(private_value(&host.app_state()), initial_private);
        }
        let mut pointer = OpenFxPointer::default();
        for cancel in [true, false] {
            let (binding, projection) = host.openfx_pointer_target(1.0).unwrap();
            assert!(pointer.press_live(
                &right_down,
                binding,
                projection,
                host.openfx_pointer_author_target(),
                &mut |binding, input| host.submit_openfx_pointer_input(binding, input),
            ));
            poll_until(&mut host, &mut pointer, &|host, _| {
                parameter_values(&host.app_state())[0]
                    == mondrian_core::PropertyValue::Double(0.375)
            });
            {
                use mondrian_core::PropertyValue;
                let staged = parameter_values(&host.app_state());
                assert_eq!(staged[3], PropertyValue::Int(-7));
                assert_eq!(staged[4], PropertyValue::Enum("1".into()));
                assert_eq!(
                    staged[5],
                    PropertyValue::DoubleColor([0.125, 0.25, 0.375, 0.625])
                );
                assert_eq!(staged[6], PropertyValue::IntVec3([-3, 4, 5]));
                assert_eq!(staged[7], PropertyValue::DoubleRgb([0.125, 0.625, 0.25]));
                assert_eq!(staged[8], PropertyValue::IntVec2([-2, 7]));
                assert_eq!(staged[9], PropertyValue::DoubleVec3([1.125, -2.25, 3.5]));
                assert_eq!(staged[10], PropertyValue::Enum("variant.β".into()));
            }
            {
                let mut state = host.app_state.borrow_mut();
                let request = viewer_frame_export_request(&state, export_path.clone());
                let error = state.enqueue_timeline_export(request).unwrap_err();
                assert!(error.to_string().contains("OpenFX 监视器参数编辑"));
                assert!(state.export_jobs_snapshot().is_empty() && !export_path.exists());
            }
            let autosave = host.app_state.borrow_mut().write_autosave_snapshot(1, 1);
            assert!(autosave.unwrap_err().to_string().contains("provisional OpenFX Viewer edit"));
            let (down_pixel, _) = republish(&mut host, &mut framebuffer, false);
            assert!(
                down_pixel[1] > initial_pixel[1],
                "Down edits real Viewer pixels before release"
            );
            assert!(
                down_pixel[2] > initial_pixel[2],
                "the native render reads the revised Integer and Choice values"
            );
            assert!(
                down_pixel[0] > initial_pixel[0],
                "the native render reads the compound parameter edits"
            );
            let UiEvent::MouseDown { position, .. } = right_down else {
                unreachable!()
            };
            assert!(pointer.buffer(&UiEvent::MouseMove { position, modifiers: Modifiers::none() }));
            poll_until(&mut host, &mut pointer, &|host, _| {
                parameter_values(&host.app_state())[0] == mondrian_core::PropertyValue::Double(0.5)
            });
            let (move_pixel, _) = republish(&mut host, &mut framebuffer, false);
            assert!(
                move_pixel[1] > down_pixel[1],
                "Motion on the replacement updates real pixels"
            );
            if cancel {
                pointer.window_blur();
                poll_until(&mut host, &mut pointer, &|_, pointer| {
                    pointer.binding().is_none()
                });
                assert_eq!(parameter_values(&host.app_state()), before_edits);
                assert_eq!(undo_count(&host), before_undo);
                let (restored_pixel, _) = republish(&mut host, &mut framebuffer, false);
                assert!(initial_pixel[0].abs_diff(restored_pixel[0]) <= 1);
                assert!(initial_pixel[1].abs_diff(restored_pixel[1]) <= 1);
                assert!(initial_pixel[2].abs_diff(restored_pixel[2]) <= 1);
                if test_private_sync {
                    assert_eq!(private_value(&host.app_state()), initial_private);
                }
            } else {
                assert!(pointer.buffer(&right_up));
                poll_until(&mut host, &mut pointer, &|_, pointer| {
                    pointer.binding().is_none()
                });
                assert_eq!(
                    parameter_values(&host.app_state())[0],
                    mondrian_core::PropertyValue::Double(0.625)
                );
                let settled = parameter_values(&host.app_state());
                assert_eq!(settled[3], mondrian_core::PropertyValue::Int(9));
                assert_eq!(settled[4], mondrian_core::PropertyValue::Enum("1".into()));
                assert_eq!(undo_count(&host), before_undo + 1);
                assert_eq!(
                    host.app_state().authoring_history().unwrap().undo_description(),
                    Some("Move Viewer Position"),
                );
                let (display_pixel, preview) = republish(&mut host, &mut framebuffer, true);
                let preview = preview.expect("published working frame");
                let pixels = &preview.rgba_f32().data;
                assert!(
                        pixels.iter().all(|pixel| *pixel == [0.25, 0.625, 0.5, 1.0]),
                        "settled working sample {:?}, Viewer pixel {display_pixel:?}, Motion pixel {move_pixel:?}",
                        pixels.first()
                    );
                let mut state = host.app_state.borrow_mut();
                if test_private_sync {
                    assert_eq!(private_value(&state), synced_private);
                    let archive = directory.path().join("private-viewer.mdp");
                    state.save_project_file_as(archive.clone()).unwrap();
                    let mut reopened = AppState::new();
                    reopened.open_project_file(archive).unwrap();
                    assert_eq!(private_value(&reopened), synced_private);
                    reopened.close_project().unwrap();
                }

                let request = viewer_frame_export_request(&state, export_path.clone());
                let job = state.enqueue_timeline_export(request).unwrap();
                // Undo after admission. The queued delivery owns the
                // settled snapshot and must still publish the edited frame.
                assert!(state.undo_timeline().unwrap());
                assert_eq!(parameter_values(&state), before_edits);
                if test_private_sync {
                    assert_eq!(private_value(&state), initial_private);
                    assert!(state.redo_timeline().unwrap());
                    assert_eq!(private_value(&state), synced_private);
                    assert!(state.undo_timeline().unwrap());
                }
                assert_viewer_export_pixels(
                    &mut state,
                    job,
                    &export_path,
                    &preview.rgba_f32().data,
                );
            }
        }
        host.clear_external_viewer_frame();
        assert!(framebuffer.unregister_viewer_frame(&texture));
        drop(output_lease);
        return;
    }

    let draft_position = |host: &mut AppUiHost, binding: &_| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(draw) = host.preview_service.take_viewer_overlay_draw(binding) {
                let OverlayResult::Drawn { commands, .. } = draw.completion.result else {
                    panic!("expected native Draw: {:?}", draw.completion.result);
                };
                return commands
                    .iter()
                    .find(|command| command.text.as_deref() == Some("draft"))
                    .map(|command| command.points[0]);
            }
            host.poll_background_tasks(bounds);
            assert!(
                Instant::now() < deadline,
                "native draft Draw did not arrive"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    };

    let stale_target = host.openfx_pointer_author_target().expect("current editable owner");
    let mut completed_edits = Vec::new();
    for (down, up, should_commit, cancel) in [
        (&left_down, &left_up, false, false),
        (&right_down, &right_up, false, true),
        (&right_down, &right_up, true, false),
    ] {
        let target = host.openfx_pointer_author_target().expect("current editable owner");
        let mut pointer = OpenFxPointer::default();
        assert!(pointer.press(
            down,
            binding.clone(),
            projection,
            Some(target),
            &mut |binding, input| host.submit_openfx_pointer_input(binding, input)
        ));
        if should_commit {
            let UiEvent::MouseDown { position, .. } = *down else {
                unreachable!()
            };
            assert!(pointer.buffer(&UiEvent::MouseMove { position, modifiers: Modifiers::none() }));
        }
        if !cancel {
            assert!(pointer.buffer(up));
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut observed_drafts = 0;
        let mut committed = false;
        let mut observed_claim = false;
        while pointer.binding().is_some() {
            let turn = pointer
                .poll(&mut |binding, input| host.submit_openfx_pointer_input(binding, input));
            if let Some((binding, completion, author)) = turn.completion {
                if let OverlayResult::Input { ref edits, status, redraw, .. } = completion.result {
                    if status == 0 && redraw {
                        observed_claim = true;
                    }
                    if should_commit && !edits.is_empty() {
                        assert!(author.is_some());
                        assert_eq!(edits.len(), 11);
                        completed_edits = edits.clone();
                        assert_eq!(parameter_values(&host.app_state()), before_edits);
                        committed = true;
                    }
                }
                if cancel && matches!(completion.result, OverlayResult::Input { redraw: true, .. })
                {
                    assert!(host.finish_openfx_pointer_input(binding.clone(), completion, author));
                    let expected = [Some([11.25, -2.5]), Some([14.5, -3.25]), None];
                    assert_eq!(
                        draft_position(&mut host, &binding),
                        expected[observed_drafts]
                    );
                    assert_eq!(parameter_values(&host.app_state()), before_edits);
                    observed_drafts += 1;
                    if observed_drafts == 1 {
                        let UiEvent::MouseDown { position, .. } = *down else {
                            unreachable!()
                        };
                        assert!(pointer.buffer(&UiEvent::MouseMove {
                            position,
                            modifiers: Modifiers::none()
                        }));
                    } else if observed_drafts == 2 {
                        pointer.window_blur();
                    }
                } else if committed && author.is_some() {
                    assert!(host.finish_openfx_pointer_input(binding, completion, author));
                }
            }
            assert!(
                Instant::now() < deadline,
                "editable pointer gesture must settle"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(observed_claim, should_commit || cancel);
        assert_eq!(committed, should_commit);
        assert_eq!(observed_drafts, if cancel { 3 } else { 0 });
        assert_eq!(undo_count(&host), before_undo + usize::from(should_commit));
        if !should_commit {
            assert_eq!(parameter_values(&host.app_state()), before_edits);
        }
    }
    assert_eq!(
        parameter_values(&host.app_state()),
        [
            mondrian_core::PropertyValue::Double(0.625),
            mondrian_core::PropertyValue::Bool(false),
            mondrian_core::PropertyValue::DoubleVec2([37.25, -8.5]),
            mondrian_core::PropertyValue::Int(9),
            mondrian_core::PropertyValue::Enum("1".into()),
            mondrian_core::PropertyValue::DoubleColor([0.25, 0.375, 0.625, 0.75]),
            mondrian_core::PropertyValue::IntVec3([-7, 8, 9]),
            mondrian_core::PropertyValue::DoubleRgb([0.75, 0.375, 0.5]),
            mondrian_core::PropertyValue::IntVec2([9, -5]),
            mondrian_core::PropertyValue::DoubleVec3([-3.75, 2.125, 1.5]),
            mondrian_core::PropertyValue::Enum("variant.final".into()),
        ]
    );
    let edited = parameter_values(&host.app_state());
    assert!(host.app_state.borrow_mut().undo_timeline().unwrap());
    assert_eq!(parameter_values(&host.app_state()), before_edits);
    assert_eq!(undo_count(&host), before_undo);
    assert!(!host.commit_openfx_pointer_edits(stale_target, completed_edits).unwrap());
    assert_eq!(parameter_values(&host.app_state()), before_edits);
    assert_eq!(undo_count(&host), before_undo);
    assert!(host.app_state.borrow_mut().redo_timeline().unwrap());
    assert_eq!(parameter_values(&host.app_state()), edited);
    let directory = tempfile::tempdir().expect("OpenFX project archive");
    let path = directory.path().join("Viewer Position.mdp");
    host.app_state
        .borrow_mut()
        .save_project_file_as(path.clone())
        .expect("save Viewer edit");
    let mut reopened = AppState::new();
    reopened.open_project_file(path).expect("reopen Viewer edit");
    assert_eq!(parameter_values(&reopened), edited);
    assert!(!reopened.can_undo_action());

    host.clear_external_viewer_frame();
    host.update_selected_openfx_overlay(&theme, 1.0);
    assert!(framebuffer.unregister_viewer_frame(&key));
}

fn native_choice_project(
    extent: u32,
) -> (AppState, mondrian_core::ClipId, mondrian_core::EffectId) {
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_SESSION_PROBE_BINARY").unwrap());
    native_filter_project(extent, &binary)
}

fn native_filter_project(
    extent: u32,
    binary: &std::path::Path,
) -> (AppState, mondrian_core::ClipId, mondrian_core::EffectId) {
    native_filter_project_with_identifier(extent, binary, None)
}

fn native_filter_project_with_identifier(
    extent: u32,
    binary: &std::path::Path,
    identifier: Option<&str>,
) -> (AppState, mondrian_core::ClipId, mondrian_core::EffectId) {
    use crate::openfx_adapter::inspect_openfx_binary;
    use crate::openfx_effect::register_selected_openfx_filter;
    use mondrian_core::SampleAspectRatio;
    let product = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_PRODUCT_BINARY").unwrap());
    let inspection = inspect_openfx_binary(&product, binary).expect("native effect inspection");
    let kind = register_selected_openfx_filter(
        &product,
        &inspection,
        identifier.unwrap_or_else(|| inspection.plugins[0].identifier.as_str()),
    )
    .expect("register native Filter");
    let geometry =
        mondrian_effects::EffectProjectGeometry::new(extent, extent, SampleAspectRatio::SQUARE)
            .unwrap();
    let effect = mondrian_effects::instantiate_effect_node_with_project_geometry(kind, geometry)
        .expect("effect instance");
    let effect_id = effect.id;
    let mut state = workspace_app_state_with_timed_solid();
    let sequence = state.active_sequence_mut_uncommitted().unwrap();
    sequence.settings = sequence.settings.clone().with_resolution(extent, extent);
    let clip = &mut sequence.video_tracks[0].clips[0];
    let clip_id = clip.id;
    clip.is_disabled = false;
    clip.add_effect_node(effect);
    state.select_effect_by_id(clip_id, effect_id).unwrap();
    (state, clip_id, effect_id)
}

#[test]
#[ignore = "requires the unmodified official Custom bundle and a rebuilt product"]
fn official_custom_inspector_keys_share_the_project_undo_and_archive() {
    use crate::app::product_action::{
        VisualEffectPressButtonPayload, VisualEffectProductAction, VisualEffectTargetPayload,
    };
    use mondrian_core::automation::AnimationChannelValue;
    const TEST: &str = concat!(
        "app_ui::host::tests::",
        "official_custom_inspector_keys_share_the_project_undo_and_archive",
    );
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_CUSTOM_BINARY").unwrap());
    let extent = mondrian_timeline::SequenceSettings::MIN_WIDTH
        .max(mondrian_timeline::SequenceSettings::MIN_HEIGHT);
    let (mut state, clip_id, effect_id) = native_filter_project(extent, &binary);
    state.seek(4).unwrap();
    let read = |state: &AppState| {
        let effect = state
            .active_sequence()
            .unwrap()
            .find_clip(clip_id)
            .unwrap()
            .effects
            .iter()
            .find(|effect| effect.id == effect_id)
            .unwrap();
        let path = mondrian_core::effect_data::namespaced_effect_path(
            effect_id,
            &crate::openfx_effect::openfx_parameter_path("data"),
        );
        let property = effect.properties.property(&path).unwrap();
        assert!(property.descriptor.schema.is_animatable);
        property.channels()[0]
            .keyframes()
            .iter()
            .map(|key| {
                let AnimationChannelValue::Bytes(value) = &key.value else {
                    panic!("official Custom data must stay opaque Bytes");
                };
                (key.id, key.time, value.clone())
            })
            .collect::<Vec<_>>()
    };
    let clip_time = |state: &AppState| {
        let clip = state.active_sequence().unwrap().find_clip(clip_id).unwrap();
        clip.timeline_to_clip_time(state.current_timeline_time().unwrap().unwrap())
            .unwrap()
    };
    let payload_index = |value: &mondrian_core::ParameterBytes| {
        let [version, index] = value.as_slice().as_chunks::<4>().0 else {
            panic!("official Custom MyData must contain two native integers");
        };
        assert_eq!(value.as_slice().len(), 8);
        assert_eq!(i32::from_ne_bytes(*version), 1);
        i32::from_ne_bytes(*index)
    };
    let bounds = Rect::new(0.0, 0.0, 1180.0, 680.0);
    let dir = tempfile::tempdir().unwrap();
    let mut host = native_choice_host(state, dir.path().join("custom.toml"), bounds);
    let initial = native_choice_picture(&mut host, bounds, effect_id);
    let first_owner = host.presented_openfx_frame(effect_id.into()).unwrap().origin();
    assert!(read(&host.app_state()).is_empty());
    let time = clip_time(&host.app_state());
    let press = |host: &mut AppUiHost| {
        host.dispatch_editor_action(
            ProductAction::VisualEffect(VisualEffectProductAction::PressButton(
                VisualEffectPressButtonPayload {
                    target: VisualEffectTargetPayload { clip_id, effect_id },
                    name: "button".to_owned(),
                },
            ))
            .into_external_action(),
        )
        .unwrap();
        assert!(host.pending_openfx_state_command.is_some());
        settle_openfx_inspector_button(host, bounds);
        assert_eq!(native_choice_picture(host, bounds, effect_id), initial);
    };

    press(&mut host);
    let first = read(&host.app_state());
    assert_eq!(first.len(), 1, "{:?}", host.app_state().status_hint());
    assert_eq!(first[0].1, time);
    assert_eq!(payload_index(&first[0].2), 1);
    assert!(
        first_owner.same_instance(host.presented_openfx_frame(effect_id.into()).unwrap().origin())
    );

    press(&mut host);
    let updated = read(&host.app_state());
    assert_eq!(updated.len(), 1);
    assert_eq!(updated[0].0, first[0].0);
    assert_eq!(payload_index(&updated[0].2), 2);
    assert!(
        first_owner.same_instance(host.presented_openfx_frame(effect_id.into()).unwrap().origin())
    );

    host.app_state.borrow_mut().seek(7).unwrap();
    host.refresh_window_preview_state();
    native_choice_picture(&mut host, bounds, effect_id);
    let later = clip_time(&host.app_state());
    press(&mut host);
    let saved = read(&host.app_state());
    assert_eq!(saved.len(), 2);
    assert_eq!(saved[0], updated[0]);
    assert_eq!(saved[1].1, later);
    assert_eq!(payload_index(&saved[1].2), 3);
    host.dispatch_editor_action(Action::Undo).unwrap();
    assert_eq!(read(&host.app_state()), updated);
    host.dispatch_editor_action(Action::Redo).unwrap();
    assert_eq!(read(&host.app_state()), saved);

    let project = dir.path().join("custom-keys.mdp");
    host.dispatch_editor_action(Action::SaveProjectAs(project.clone())).unwrap();
    let deadline = Instant::now() + Duration::from_secs(12);
    while host.app_state().current_project_path() != Some(project.as_path()) {
        host.poll_background_tasks(bounds);
        assert!(
            Instant::now() < deadline,
            "{:?}",
            host.app_state().status_hint()
        );
        std::thread::sleep(Duration::from_millis(3));
    }
    host.preview_service.shutdown();
    drop(host);

    let mut reopened = AppState::new();
    reopened.open_project_file(project).unwrap();
    reopened.select_effect_by_id(clip_id, effect_id).unwrap();
    assert_eq!(read(&reopened), saved);
    let mut host = native_choice_host(reopened, dir.path().join("reopened.toml"), bounds);
    assert_eq!(native_choice_picture(&mut host, bounds, effect_id), initial);
}

#[test]
#[ignore = "requires ViewerOverlayProbe with MONDRIAN_PARAMETRIC_BACKGROUND_PROBE and matching Product"]
fn native_parametric_background_is_painted_only_for_the_current_inspector_view() {
    use mondrian_ui_renderer::{DrawCommand, DrawEncoder};
    const TEST: &str = concat!(
        "app_ui::host::tests::",
        "native_parametric_background_is_painted_only_for_the_current_inspector_view",
    );
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    assert!(std::env::var_os("MONDRIAN_OPENFX_VIEWER_BACKGROUND_INSPECTOR").is_some());
    let extent = mondrian_timeline::SequenceSettings::MIN_WIDTH
        .max(mondrian_timeline::SequenceSettings::MIN_HEIGHT);
    let (mut state, clip_id, effect_id, _) = authored_overlay_fixture(false, extent);
    state.select_effect_by_id(clip_id, effect_id).unwrap();
    let bounds = Rect::new(0.0, 0.0, 1440.0, 1600.0);
    let directory = tempfile::tempdir().unwrap();
    let mut host = native_choice_host(state, directory.path().join("background.toml"), bounds);
    native_choice_picture(&mut host, bounds, effect_id);
    let theme = mondrian_ui_theme::current_theme();
    let paint = |host: &mut AppUiHost, scale| {
        host.update_parametric_backgrounds(bounds, scale);
        let mut encoder = DrawEncoder::new();
        TreeWalker::paint_clipped(host.active_root(), &mut encoder, &theme, bounds, scale);
        encoder.finish_scaled(scale).into_iter().find_map(|command| match command {
            DrawCommand::RasterImage { key, width, height, rgba, .. }
                if key.starts_with("openfx-parametric-background-") =>
            {
                Some((key, width, height, rgba))
            }
            _ => None,
        })
    };
    let wait = |host: &mut AppUiHost, scale| {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            host.poll_background_tasks(bounds);
            if let Some(image) = paint(host, scale) {
                return image;
            }
            assert!(
                Instant::now() < deadline,
                "Inspector did not paint the native curve background"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    let (first, width, height, rgba) = wait(&mut host, 1.0);
    assert!(rgba.chunks_exact(4).any(|pixel| pixel == [128, 0, 192, 255]));
    assert!(
        paint(&mut host, 1.5).is_none(),
        "the previous density must not paint"
    );
    assert!(
        paint(&mut host, 2.0).is_none(),
        "the previous density must not paint"
    );
    let (second, new_width, new_height, rgba) = wait(&mut host, 2.0);
    assert_ne!(first, second);
    assert!(new_width > width && new_height > height);
    assert!(rgba.chunks_exact(4).any(|pixel| pixel == [128, 0, 192, 255]));
}

#[test]
#[ignore = "requires native ViewerOverlayProbe in Parametric mode and matching Product"]
fn native_viewer_parametric_gesture_replays_exact_curves_and_settles_once() {
    use super::super::openfx_pointer::OpenFxPointer;
    use mondrian_core::PropertyValue;

    const TEST: &str = concat!(
        "app_ui::host::tests::",
        "native_viewer_parametric_gesture_replays_exact_curves_and_settles_once",
    );
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    // Worker and authoring diagnostics are needed if a native reply is late or rejected.
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_test_writer()
        .try_init()
        .expect("the isolated qualification child has no tracing subscriber");
    assert!(std::env::var_os("MONDRIAN_OPENFX_VIEWER_PARAMETRIC").is_some());
    let extent = mondrian_timeline::SequenceSettings::MIN_WIDTH
        .max(mondrian_timeline::SequenceSettings::MIN_HEIGHT);
    let (mut state, clip_id, effect_id, _) = authored_overlay_fixture(false, extent);
    state.select_effect_by_id(clip_id, effect_id).unwrap();
    let path = mondrian_core::effect_data::namespaced_effect_path(
        effect_id,
        &crate::openfx_effect::openfx_parameter_path("Transfer"),
    );
    let author_time = state
        .active_sequence()
        .unwrap()
        .find_clip(clip_id)
        .unwrap()
        .timeline_to_clip_time(state.current_timeline_time().unwrap().unwrap())
        .unwrap();
    let key_id = if std::env::var_os("MONDRIAN_OPENFX_VIEWER_PARAMETRIC_TIMED").is_some() {
        use mondrian_core::automation::{InterpolationType, Keyframe};
        let clip = state.active_sequence_mut_uncommitted().unwrap().find_clip_mut(clip_id).unwrap();
        let effect = clip.effects.iter_mut().find(|effect| effect.id == effect_id).unwrap();
        let mut property = effect.properties.property(&path).unwrap().clone();
        let key = Keyframe::from_preset(
            author_time,
            property.static_value().clone(),
            InterpolationType::Hold,
        );
        let id = key.id;
        property.set_exact_keyframe(key).unwrap();
        effect.properties.upsert(property);
        Some(id)
    } else {
        None
    };
    let curves = |state: &AppState| {
        let sequence = state.active_sequence().unwrap();
        let clip = sequence.find_clip(clip_id).unwrap();
        let effect = clip.effects.iter().find(|effect| effect.id == effect_id).unwrap();
        let property = effect.properties.property(&path).unwrap();
        if let Some(id) = key_id {
            assert_eq!(property.keyframe_at(author_time).unwrap().id, id);
        }
        match property.evaluate(author_time) {
            PropertyValue::ParametricCurves(curves) => curves,
            value => panic!("Viewer edit changed the curve type to {value:?}"),
        }
    };
    let history = |state: &AppState| state.authoring_history().unwrap().diagnostics().undo_entries;
    let before = curves(&state);
    let undo_before = history(&state);
    let authored = |value| {
        use mondrian_core::automation::ParametricPointEdit;
        let from = before.channels()[0][1];
        before
            .edit_point(
                0,
                ParametricPointEdit::Move {
                    from,
                    to: mondrian_core::ParametricPoint { y: value, ..from },
                },
            )
            .unwrap()
    };
    let pressed = authored(0.375_f64.next_up());
    let dragged = authored(0.5);
    let released = authored(0.625);
    let trace = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_VIEWER_OVERLAY_LOG").unwrap());
    let no_op_actions = || {
        std::fs::read_to_string(&trace)
            .unwrap()
            .lines()
            .filter(|line| *line == "curve-noop")
            .count()
    };
    let bounds = Rect::new(0.0, 0.0, 1180.0, 680.0);
    let dir = tempfile::tempdir().unwrap();
    let theme = mondrian_ui_theme::current_theme();
    let mut host = native_choice_host(state, dir.path().join("parametric-viewer.toml"), bounds);
    let initial = native_choice_picture(&mut host, bounds, effect_id);
    let mut pointer = OpenFxPointer::default();
    let poll_until = |host: &mut AppUiHost,
                      pointer: &mut OpenFxPointer,
                      phase: &str,
                      ready: &dyn Fn(&AppUiHost, &OpenFxPointer) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(8);
        while !ready(host, pointer) {
            host.refresh_if_dirty(bounds);
            host.update_selected_openfx_overlay(&theme, 1.0);
            host.poll_background_tasks(bounds);
            let (replayed, _) = host.poll_openfx_pointer(pointer, 1.0, false);
            assert!(
                replayed.is_empty(),
                "the native curve Interact should claim the press"
            );
            assert!(
                Instant::now() < deadline,
                "native curve gesture did not settle during {phase}"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    };

    for cancel in [true, false] {
        poll_until(&mut host, &mut pointer, "target", &|host, _| {
            host.openfx_pointer_target(1.0).is_some()
        });
        let (binding, projection) = host.openfx_pointer_target(1.0).unwrap();
        let owner = binding.frame.origin();
        let rect = projection.clip();
        let position = Point::new(rect.x + rect.width / 2.0, rect.y + rect.height / 2.0);
        let press = UiEvent::MouseDown {
            position,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        };
        assert!(pointer.press_live(
            &press,
            binding,
            projection,
            host.openfx_pointer_author_target(),
            &mut |binding, input| host.submit_openfx_pointer_input(binding, input),
        ));
        poll_until(&mut host, &mut pointer, "press", &|host, _| {
            curves(&host.app_state()) == pressed
        });
        let pressed_green = native_choice_picture(&mut host, bounds, effect_id)[1];
        assert!(pressed_green < initial[1]);
        let gesture = host.app_state().native_viewer_parameter_gesture().unwrap();
        assert!(
            owner.same_instance(host.presented_openfx_frame(effect_id.into()).unwrap().origin())
        );

        let previous_no_ops = no_op_actions();
        assert!(pointer.buffer(&UiEvent::MouseMove { position, modifiers: Modifiers::none() }));
        poll_until(&mut host, &mut pointer, "net-zero motion", &|_, _| {
            no_op_actions() > previous_no_ops
        });
        assert_eq!(curves(&host.app_state()), pressed);

        // A Draw may retire independently of the bound frame. Only the
        // original gesture may finish applying its in-flight Pen reply.
        host.openfx_overlay_selection.as_mut().unwrap().projection = None;
        let (replayed, _) = host.poll_openfx_pointer(&mut pointer, 1.0, false);
        assert!(replayed.is_empty());
        assert!(!pointer.is_cancelled());
        assert_eq!(
            host.app_state().native_viewer_parameter_gesture(),
            Some(gesture)
        );

        let position = Point::new(position.x + 4.0, position.y);
        assert!(pointer.buffer(&UiEvent::MouseMove { position, modifiers: Modifiers::none() }));
        poll_until(&mut host, &mut pointer, "drag", &|host, _| {
            curves(&host.app_state()) == dragged
        });
        let dragged_green = native_choice_picture(&mut host, bounds, effect_id)[1];
        assert!(pressed_green < dragged_green && dragged_green < initial[1]);
        assert_eq!(
            host.app_state().native_viewer_parameter_gesture(),
            Some(gesture)
        );
        assert!(
            owner.same_instance(host.presented_openfx_frame(effect_id.into()).unwrap().origin())
        );

        if cancel {
            pointer.window_blur();
        } else {
            assert!(pointer.buffer(&UiEvent::MouseUp {
                position,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            }));
        }
        poll_until(&mut host, &mut pointer, "settlement", &|_, pointer| {
            pointer.binding().is_none()
        });
        assert!(host.app_state().native_viewer_parameter_gesture().is_none());
        if cancel {
            assert_eq!(curves(&host.app_state()), before);
            assert_eq!(history(&host.app_state()), undo_before);
            assert_eq!(native_choice_picture(&mut host, bounds, effect_id), initial);
        } else {
            assert_eq!(curves(&host.app_state()), released);
            assert_eq!(history(&host.app_state()), undo_before + 1);
            assert_eq!(
                host.app_state().authoring_history().unwrap().undo_description(),
                Some("Edit transfer curve")
            );
            let released_green = native_choice_picture(&mut host, bounds, effect_id)[1];
            assert!(dragged_green < released_green && released_green < initial[1]);
            assert!(owner
                .same_instance(host.presented_openfx_frame(effect_id.into()).unwrap().origin()));
        }
    }
    host.dispatch_editor_action(Action::Undo).unwrap();
    assert_eq!(curves(&host.app_state()), before);
    host.dispatch_editor_action(Action::Redo).unwrap();
    assert_eq!(curves(&host.app_state()), released);
}

#[test]
#[ignore = "requires the native BytesCurveProbe bundle and rebuilt Product"]
fn native_viewer_bytes_keys_follow_one_reversible_gesture() {
    use super::super::openfx_pointer::OpenFxPointer;
    use crate::openfx_host::OpenFxKeyEdit;
    use mondrian_core::automation::AnimationChannelValue;
    use mondrian_core::{ParameterBytes, PropertyValue};

    const TEST: &str = concat!(
        "app_ui::host::tests::",
        "native_viewer_bytes_keys_follow_one_reversible_gesture",
    );
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_BYTES_CURVE_BINARY").unwrap());
    let extent = mondrian_timeline::SequenceSettings::MIN_WIDTH
        .max(mondrian_timeline::SequenceSettings::MIN_HEIGHT);
    let (mut state, clip_id, effect_id) = native_filter_project(extent, &binary);
    state.seek(4).unwrap();
    let empty = ParameterBytes::new(Vec::new()).unwrap();
    let on = ParameterBytes::new(vec![1]).unwrap();
    state
        .set_effect_parameter_values_and_keys(
            clip_id,
            effect_id,
            &[],
            &[0.0, 2.0, 9.0].map(|frame| OpenFxKeyEdit::BytesKey {
                name: "payload".into(),
                frame,
                value: Some(empty.clone()),
            }),
            "Seed a held curve",
        )
        .unwrap();

    let inspect = |state: &AppState| {
        let sequence = state.active_sequence().unwrap();
        let effect = sequence
            .find_clip(clip_id)
            .unwrap()
            .effects
            .iter()
            .find(|effect| effect.id == effect_id)
            .unwrap();
        let property = |name| {
            effect
                .properties
                .property(&mondrian_core::effect_data::namespaced_effect_path(
                    effect_id,
                    &crate::openfx_effect::openfx_parameter_path(name),
                ))
                .unwrap()
        };
        let keys = property("payload").channels()[0]
            .keyframes()
            .iter()
            .map(|key| {
                let AnimationChannelValue::Bytes(value) = &key.value else {
                    panic!("Viewer edit changed the Bytes type");
                };
                (
                    key.id,
                    key.time.to_frame_coordinate(sequence.settings.frame_rate).unwrap(),
                    value.clone(),
                )
            })
            .collect::<Vec<_>>();
        (keys, property("empty").static_value().clone())
    };
    let history = |state: &AppState| state.authoring_history().unwrap().diagnostics().undo_entries;
    let before = inspect(&state);
    let undo_before = history(&state);
    let bounds = Rect::new(0.0, 0.0, 1180.0, 680.0);
    let dir = tempfile::tempdir().unwrap();
    let theme = mondrian_ui_theme::current_theme();
    let mut host = native_choice_host(state, dir.path().join("bytes-viewer.toml"), bounds);
    let initial = native_choice_picture(&mut host, bounds, effect_id);
    let mut pointer = OpenFxPointer::default();
    let poll_until = |host: &mut AppUiHost,
                      pointer: &mut OpenFxPointer,
                      ready: &dyn Fn(&AppUiHost, &OpenFxPointer) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(8);
        while !ready(host, pointer) {
            host.refresh_if_dirty(bounds);
            host.update_selected_openfx_overlay(&theme, 1.0);
            host.poll_background_tasks(bounds);
            let (replayed, _) = host.poll_openfx_pointer(pointer, 1.0, false);
            assert!(
                replayed.is_empty(),
                "the native Interact should claim this press"
            );
            assert!(
                Instant::now() < deadline,
                "native Bytes gesture did not reach its next state"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    let mut committed = None;
    for cancel in [true, false] {
        poll_until(&mut host, &mut pointer, &|host, _| {
            host.openfx_pointer_target(1.0).is_some()
        });
        let (binding, projection) = host.openfx_pointer_target(1.0).unwrap();
        let owner = binding.frame.origin();
        let rect = projection.clip();
        let position = Point::new(rect.x + rect.width / 2.0, rect.y + rect.height / 2.0);
        let press = UiEvent::MouseDown {
            position,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        };
        assert!(pointer.press_live(
            &press,
            binding,
            projection,
            host.openfx_pointer_author_target(),
            &mut |binding, input| host.submit_openfx_pointer_input(binding, input),
        ));

        poll_until(&mut host, &mut pointer, &|host, _| {
            inspect(&host.app_state()).0.len() == 5
        });
        let (down, static_value) = inspect(&host.app_state());
        assert_eq!(down[2].1, 4.0);
        assert_eq!(down[2].2, on);
        assert_eq!(down[3].1, 6.0);
        assert_eq!(down[3].2, empty);
        assert_eq!(static_value, before.1);
        assert_ne!(native_choice_picture(&mut host, bounds, effect_id), initial);
        assert!(
            owner.same_instance(host.presented_openfx_frame(effect_id.into()).unwrap().origin())
        );
        assert!(pointer.buffer(&UiEvent::MouseMove { position, modifiers: Modifiers::none() }));
        poll_until(&mut host, &mut pointer, &|host, _| {
            inspect(&host.app_state()).0[2].2 == empty
        });
        assert_eq!(native_choice_picture(&mut host, bounds, effect_id), initial);
        assert!(
            owner.same_instance(host.presented_openfx_frame(effect_id.into()).unwrap().origin())
        );

        if cancel {
            pointer.window_blur();
        } else {
            assert!(pointer.buffer(&UiEvent::MouseUp {
                position,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            }));
        }
        poll_until(&mut host, &mut pointer, &|_, pointer| {
            pointer.binding().is_none()
        });
        let settled = inspect(&host.app_state());
        if cancel {
            assert_eq!(settled, before);
            assert_eq!(history(&host.app_state()), undo_before);
            assert_eq!(native_choice_picture(&mut host, bounds, effect_id), initial);
        } else {
            assert_eq!(settled.0[2], down[2]);
            assert_eq!(settled.0[3], (down[3].0, 6.0, on.clone()));
            assert_eq!(settled.1, PropertyValue::Bytes(on.clone()));
            assert_eq!(history(&host.app_state()), undo_before + 1);
            assert_eq!(
                host.app_state().authoring_history().unwrap().undo_description(),
                Some("Paint Bytes keys")
            );
            assert_ne!(native_choice_picture(&mut host, bounds, effect_id), initial);
            assert!(owner
                .same_instance(host.presented_openfx_frame(effect_id.into()).unwrap().origin()));
            committed = Some(settled);
        }
    }
    host.dispatch_editor_action(Action::Undo).unwrap();
    assert_eq!(inspect(&host.app_state()), before);
    host.dispatch_editor_action(Action::Redo).unwrap();
    assert_eq!(inspect(&host.app_state()), committed.unwrap());
}

#[test]
#[ignore = "requires the native BytesCurveProbe bundle and rebuilt Product"]
fn native_bytes_delete_exact_keys_and_keep_the_action_frame_value() {
    use crate::app::product_action::{
        VisualEffectPressButtonPayload, VisualEffectProductAction, VisualEffectTargetPayload,
    };
    use crate::openfx_host::OpenFxKeyEdit;
    use mondrian_core::{ParameterBytes, PropertyValue};

    const TEST: &str = concat!(
        "app_ui::host::tests::",
        "native_bytes_delete_exact_keys_and_keep_the_action_frame_value",
    );
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_BYTES_CURVE_BINARY").unwrap());
    let extent = mondrian_timeline::SequenceSettings::MIN_WIDTH
        .max(mondrian_timeline::SequenceSettings::MIN_HEIGHT);
    let (mut state, clip_id, effect_id) = native_filter_project(extent, &binary);
    state.seek(4).unwrap();
    let empty = ParameterBytes::new(Vec::new()).unwrap();
    let on = ParameterBytes::new(vec![1]).unwrap();
    state
        .set_effect_parameter_values_and_keys(
            clip_id,
            effect_id,
            &[],
            &[0.0, 2.0, 4.0, 6.0, 9.0].map(|frame| OpenFxKeyEdit::BytesKey {
                name: "payload".into(),
                frame,
                value: Some(if frame == 4.0 {
                    on.clone()
                } else {
                    empty.clone()
                }),
            }),
            "Seed a held curve",
        )
        .unwrap();
    let snapshot = |state: &AppState| {
        let effect = state
            .active_sequence()
            .unwrap()
            .find_clip(clip_id)
            .unwrap()
            .effects
            .iter()
            .find(|effect| effect.id == effect_id)
            .unwrap();
        let path = mondrian_core::effect_data::namespaced_effect_path(
            effect_id,
            &crate::openfx_effect::openfx_parameter_path("payload"),
        );
        let property = effect.properties.property(&path).unwrap();
        (
            property.channels()[0].keyframes().to_vec(),
            property.static_value().clone(),
        )
    };
    let before = snapshot(&state);
    let bounds = Rect::new(0.0, 0.0, 1180.0, 680.0);
    let dir = tempfile::tempdir().unwrap();
    let mut host = native_choice_host(state, dir.path().join("bytes-delete.toml"), bounds);
    let initial = native_choice_picture(&mut host, bounds, effect_id);
    let owner = host.presented_openfx_frame(effect_id.into()).unwrap().origin();
    let press = |host: &mut AppUiHost, name: &str| {
        host.dispatch_editor_action(
            ProductAction::VisualEffect(VisualEffectProductAction::PressButton(
                VisualEffectPressButtonPayload {
                    target: VisualEffectTargetPayload { clip_id, effect_id },
                    name: name.to_owned(),
                },
            ))
            .into_external_action(),
        )
        .unwrap();
        assert!(host.pending_openfx_state_command.is_some());
        settle_openfx_inspector_button(host, bounds);
    };
    press(&mut host, "delete-later-keys");
    let trimmed = snapshot(&host.app_state());
    assert_eq!(trimmed.0, before.0[..3]);
    assert_eq!(trimmed.1, before.1);
    assert_eq!(native_choice_picture(&mut host, bounds, effect_id), initial);
    assert!(owner.same_instance(host.presented_openfx_frame(effect_id.into()).unwrap().origin()));

    press(&mut host, "delete-remaining-keys");
    let collapsed = snapshot(&host.app_state());
    assert!(collapsed.0.is_empty());
    assert_eq!(collapsed.1, PropertyValue::Bytes(on));
    assert_ne!(native_choice_picture(&mut host, bounds, effect_id), initial);
    assert!(owner.same_instance(host.presented_openfx_frame(effect_id.into()).unwrap().origin()));

    host.dispatch_editor_action(Action::Undo).unwrap();
    assert_eq!(snapshot(&host.app_state()), trimmed);
    host.dispatch_editor_action(Action::Undo).unwrap();
    assert_eq!(snapshot(&host.app_state()), before);
    host.dispatch_editor_action(Action::Redo).unwrap();
    host.dispatch_editor_action(Action::Redo).unwrap();
    assert_eq!(snapshot(&host.app_state()), collapsed);
}

#[test]
#[ignore = "requires the native BytesCurveProbe bundle and rebuilt Product"]
fn native_bytes_curve_replacement_preserves_source_and_project_history() {
    use crate::app::product_action::{
        VisualEffectPressButtonPayload, VisualEffectProductAction, VisualEffectTargetPayload,
    };
    use crate::openfx_host::OpenFxKeyEdit;
    use mondrian_core::automation::AnimationChannelValue;
    use mondrian_core::{ParameterBytes, PropertyValue};

    const TEST: &str = concat!(
        "app_ui::host::tests::",
        "native_bytes_curve_replacement_preserves_source_and_project_history",
    );
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_BYTES_CURVE_BINARY").unwrap());
    let extent = mondrian_timeline::SequenceSettings::MIN_WIDTH
        .max(mondrian_timeline::SequenceSettings::MIN_HEIGHT);
    let (mut state, clip_id, effect_id) = native_filter_project(extent, &binary);
    state.seek(4).unwrap();
    let bytes = |value: u8| ParameterBytes::new(vec![value]).unwrap();
    let empty = ParameterBytes::new(Vec::new()).unwrap();
    let seed = [
        OpenFxKeyEdit::BytesReplace {
            name: "payload".into(),
            base: empty.clone(),
            keys: [0.0, 2.0, 4.0, 6.0, 9.0]
                .into_iter()
                .map(|time| (time, empty.clone()))
                .collect(),
        },
        OpenFxKeyEdit::BytesReplace {
            name: "peer".into(),
            base: empty.clone(),
            keys: (1..=72).map(|frame| (f64::from(frame), bytes(frame))).collect(),
        },
    ];
    state
        .set_effect_parameter_values_and_keys(
            clip_id,
            effect_id,
            &[],
            &seed,
            "Seed source and destination curves",
        )
        .unwrap();
    let snapshot = |state: &AppState, name: &str| {
        let sequence = state.active_sequence().unwrap();
        let effect = sequence
            .find_clip(clip_id)
            .unwrap()
            .effects
            .iter()
            .find(|effect| effect.id == effect_id)
            .unwrap();
        let path = mondrian_core::effect_data::namespaced_effect_path(
            effect_id,
            &crate::openfx_effect::openfx_parameter_path(name),
        );
        let property = effect.properties.property(&path).unwrap();
        let keys = property
            .channels()
            .first()
            .into_iter()
            .flat_map(|channel| channel.keyframes())
            .map(|key| {
                let AnimationChannelValue::Bytes(value) = &key.value else {
                    panic!("Bytes curve lost its type");
                };
                (
                    key.id,
                    key.time.to_frame_coordinate(sequence.settings.frame_rate).unwrap(),
                    value.clone(),
                )
            })
            .collect::<Vec<_>>();
        (keys, property.static_value().clone())
    };
    let original = snapshot(&state, "payload");
    let source = snapshot(&state, "peer");
    let original_static = snapshot(&state, "empty");
    let before_undo = state.authoring_history().unwrap().diagnostics().undo_entries;
    let bounds = Rect::new(0.0, 0.0, 1180.0, 680.0);
    let dir = tempfile::tempdir().unwrap();
    let mut host = native_choice_host(state, dir.path().join("bytes-replace.toml"), bounds);
    let initial = native_choice_picture(&mut host, bounds, effect_id);
    let owner = host.presented_openfx_frame(effect_id.into()).unwrap().origin();
    let press = |host: &mut AppUiHost, name: &str| {
        host.dispatch_editor_action(
            ProductAction::VisualEffect(VisualEffectProductAction::PressButton(
                VisualEffectPressButtonPayload {
                    target: VisualEffectTargetPayload { clip_id, effect_id },
                    name: name.to_owned(),
                },
            ))
            .into_external_action(),
        )
        .unwrap();
        assert!(host.pending_openfx_state_command.is_some());
        settle_openfx_inspector_button(host, bounds);
        let picture = native_choice_picture(host, bounds, effect_id);
        assert!(
            owner.same_instance(host.presented_openfx_frame(effect_id.into()).unwrap().origin())
        );
        picture
    };
    assert_ne!(press(&mut host, "copy-bytes-range"), initial);
    let ranged = snapshot(&host.app_state(), "payload");
    assert_eq!(
        ranged
            .0
            .iter()
            .map(|(_, frame, value)| (*frame, value.clone()))
            .collect::<Vec<_>>(),
        vec![(1.0, bytes(2)), (2.0, bytes(3)), (3.0, bytes(4))]
    );
    assert_eq!(ranged.1, PropertyValue::Bytes(bytes(4)));
    assert_eq!(snapshot(&host.app_state(), "peer"), source);

    press(&mut host, "copy-bytes-self");
    let shifted = snapshot(&host.app_state(), "peer");
    assert_eq!(shifted.0.len(), source.0.len());
    for ((_, frame, value), (_, original_frame, old_value)) in shifted.0.iter().zip(&source.0) {
        assert_eq!(*frame, original_frame + 0.5);
        assert_eq!(
            value,
            &if *original_frame == 2.0 {
                bytes(17)
            } else {
                old_value.clone()
            }
        );
    }
    assert_eq!(snapshot(&host.app_state(), "payload"), ranged);

    press(&mut host, "clear-bytes");
    let cleared = snapshot(&host.app_state(), "payload");
    assert!(cleared.0.is_empty());
    assert_eq!(cleared.1, PropertyValue::Bytes(bytes(4)));
    assert_eq!(snapshot(&host.app_state(), "empty"), cleared);
    assert_eq!(
        host.app_state().authoring_history().unwrap().diagnostics().undo_entries,
        before_undo + 3
    );

    host.dispatch_editor_action(Action::Undo).unwrap();
    assert_eq!(snapshot(&host.app_state(), "payload"), ranged);
    assert_eq!(snapshot(&host.app_state(), "empty"), original_static);
    host.dispatch_editor_action(Action::Undo).unwrap();
    assert_eq!(snapshot(&host.app_state(), "peer"), source);
    host.dispatch_editor_action(Action::Undo).unwrap();
    assert_eq!(snapshot(&host.app_state(), "payload"), original);
    for _ in 0..3 {
        host.dispatch_editor_action(Action::Redo).unwrap();
    }
    assert_eq!(snapshot(&host.app_state(), "payload"), cleared);
    assert_eq!(snapshot(&host.app_state(), "empty"), cleared);
    assert_eq!(snapshot(&host.app_state(), "peer"), shifted);
}

#[test]
#[ignore = "requires the native CustomCurveProbe and rebuilt Product"]
fn native_custom_curve_uses_plugin_interpolation_in_preview_and_export() {
    use crate::app::product_action::{
        VisualEffectPressButtonPayload, VisualEffectProductAction, VisualEffectTargetPayload,
    };
    use mondrian_export::preset::TimelineExportRange;

    const TEST: &str = concat!(
        "app_ui::host::tests::",
        "native_custom_curve_uses_plugin_interpolation_in_preview_and_export",
    );
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_CUSTOM_CURVE_BINARY").unwrap());
    let extent = mondrian_timeline::SequenceSettings::MIN_WIDTH
        .max(mondrian_timeline::SequenceSettings::MIN_HEIGHT);
    let (mut state, clip_id, effect_id) = native_filter_project(extent, &binary);
    state.seek(2).unwrap();
    let bounds = Rect::new(0.0, 0.0, 1180.0, 680.0);
    let dir = tempfile::tempdir().unwrap();
    let mut host = native_choice_host(state, dir.path().join("custom-curve.toml"), bounds);
    let initial = native_choice_picture(&mut host, bounds, effect_id);
    let owner = host.presented_openfx_frame(effect_id.into()).unwrap().origin();
    host.dispatch_editor_action(
        ProductAction::VisualEffect(VisualEffectProductAction::PressButton(
            VisualEffectPressButtonPayload {
                target: VisualEffectTargetPayload { clip_id, effect_id },
                name: "plant-keys".to_owned(),
            },
        ))
        .into_external_action(),
    )
    .unwrap();
    assert!(host.pending_openfx_state_command.is_some());
    settle_openfx_inspector_button(&mut host, bounds);
    let read = |state: &AppState| {
        let sequence = state.active_sequence().unwrap();
        let effect = sequence
            .find_clip(clip_id)
            .unwrap()
            .effects
            .iter()
            .find(|effect| effect.id == effect_id)
            .unwrap();
        let path = mondrian_core::effect_data::namespaced_effect_path(
            effect_id,
            &crate::openfx_effect::openfx_parameter_path("curve"),
        );
        let property = effect.properties.property(&path).unwrap();
        property.channels()[0]
            .keyframes()
            .iter()
            .map(|key| {
                use mondrian_core::automation::AnimationChannelValue;
                let AnimationChannelValue::Bytes(value) = &key.value else {
                    panic!("Custom key did not retain its encoded payload");
                };
                (
                    key.time.to_frame_coordinate(sequence.settings.frame_rate).unwrap(),
                    value.as_slice().to_vec(),
                )
            })
            .collect::<Vec<_>>()
    };
    let keys = read(&host.app_state());
    assert_eq!(keys, vec![(0.0, b"0".to_vec()), (4.0, b"1".to_vec())]);
    let middle = native_choice_picture(&mut host, bounds, effect_id);
    assert!(middle[0] > initial[0]);
    assert!(owner.same_instance(host.presented_openfx_frame(effect_id.into()).unwrap().origin()));
    host.dispatch_editor_action(Action::Undo).unwrap();
    assert!(read(&host.app_state()).is_empty());
    assert_eq!(native_choice_picture(&mut host, bounds, effect_id), initial);
    host.dispatch_editor_action(Action::Redo).unwrap();
    assert_eq!(read(&host.app_state()), keys);
    assert_eq!(native_choice_picture(&mut host, bounds, effect_id), middle);

    let output = dir.path().join("custom-curve.exrseq");
    let mut state = host.app_state.borrow_mut();
    let mut request = viewer_frame_export_request(&state, output.clone());
    request.range = TimelineExportRange::WorkArea { start_frame: 0, end_frame_exclusive: 6 };
    let job = state.enqueue_timeline_export(request).unwrap();
    let evaluate = |frame: f32| (frame / 4.0).clamp(0.0, 1.0).powi(2);
    let frames = (0..6)
        .map(|frame| {
            let time = frame as f32;
            vec![[evaluate(time), evaluate(time + 0.5), 0.0, 1.0]; (extent * extent) as usize]
        })
        .collect::<Vec<_>>();
    let frames = frames.iter().map(Vec::as_slice).collect::<Vec<_>>();
    assert_viewer_export_frames(&mut state, job, &output, &frames);
}

#[test]
#[ignore = "requires the native CustomCurveProbe and rebuilt Product"]
fn native_custom_copy_preserves_value_keys_and_transaction() {
    use crate::app::product_action::{
        VisualEffectPressButtonPayload, VisualEffectProductAction, VisualEffectTargetPayload,
    };
    use mondrian_core::{ParameterBytes, PropertyValue};

    const TEST: &str = concat!(
        "app_ui::host::tests::",
        "native_custom_copy_preserves_value_keys_and_transaction",
    );
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_CUSTOM_CURVE_BINARY").unwrap());
    let extent = mondrian_timeline::SequenceSettings::MIN_WIDTH
        .max(mondrian_timeline::SequenceSettings::MIN_HEIGHT);
    let (mut state, clip_id, effect_id) = native_filter_project(extent, &binary);
    state.seek(2).unwrap();
    let bounds = Rect::new(0.0, 0.0, 1180.0, 680.0);
    let dir = tempfile::tempdir().unwrap();
    let mut host = native_choice_host(state, dir.path().join("custom-copy.toml"), bounds);
    let snapshot = |host: &AppUiHost| {
        let state = host.app_state();
        let sequence = state.active_sequence().unwrap();
        let effect = sequence
            .find_clip(clip_id)
            .unwrap()
            .effects
            .iter()
            .find(|effect| effect.id == effect_id)
            .unwrap();
        let property = |name| {
            let path = mondrian_core::effect_data::namespaced_effect_path(
                effect_id,
                &crate::openfx_effect::openfx_parameter_path(name),
            );
            effect.properties.property(&path).unwrap()
        };
        let curve = property("curve");
        let keys = curve.channels()[0].keyframes().to_vec();
        (
            property("constant").static_value().clone(),
            curve.static_value().clone(),
            keys,
        )
    };
    let history =
        |host: &AppUiHost| host.app_state().authoring_history().unwrap().diagnostics().undo_entries;
    let press = |host: &mut AppUiHost, name: &str| {
        // A completed command may invalidate presentation before its new frame arrives.
        native_choice_picture(host, bounds, effect_id);
        host.dispatch_editor_action(
            ProductAction::VisualEffect(VisualEffectProductAction::PressButton(
                VisualEffectPressButtonPayload {
                    target: VisualEffectTargetPayload { clip_id, effect_id },
                    name: name.to_owned(),
                },
            ))
            .into_external_action(),
        )
        .unwrap();
        assert!(host.pending_openfx_state_command.is_some());
        settle_openfx_inspector_button(host, bounds);
    };
    press(&mut host, "plant-keys");
    let seeded = snapshot(&host);
    assert_eq!(seeded.2.len(), 2);
    let planted_history = history(&host);
    let planted_pixels = native_choice_picture(&mut host, bounds, effect_id);

    press(&mut host, "copy-empty-range");
    let copied = snapshot(&host);
    assert_eq!(copied.0, PropertyValue::Text("0.25".into()));
    assert_eq!((&copied.1, &copied.2), (&seeded.1, &seeded.2));
    assert_eq!(history(&host), planted_history + 1);

    assert_eq!(
        native_choice_picture(&mut host, bounds, effect_id),
        planted_pixels
    );
    let before_refusal = host.presented_openfx_frame(effect_id.into()).unwrap().origin();
    press(&mut host, "refuse-present-key");
    assert!(host.app_state().status_hint().is_some_and(|(_, error)| *error));
    assert_eq!(snapshot(&host), copied);
    assert_eq!(history(&host), planted_history + 1);
    assert_eq!(
        native_choice_picture(&mut host, bounds, effect_id),
        planted_pixels
    );
    let recovered = host.presented_openfx_frame(effect_id.into()).unwrap().origin();
    assert!(!before_refusal.same_instance(recovered));

    press(&mut host, "copy-static");
    let replaced = snapshot(&host);
    assert_eq!(replaced.0, PropertyValue::Text("0.75".into()));
    assert_eq!(
        replaced.1,
        PropertyValue::Bytes(ParameterBytes::new(b"0.75".to_vec()).unwrap())
    );
    assert!(replaced.2.is_empty());
    assert_eq!(history(&host), planted_history + 2);
    let replaced_pixels = native_choice_picture(&mut host, bounds, effect_id);
    assert_ne!(replaced_pixels, planted_pixels);

    host.dispatch_editor_action(Action::Undo).unwrap();
    assert_eq!(snapshot(&host), copied);
    assert_eq!(
        native_choice_picture(&mut host, bounds, effect_id),
        planted_pixels
    );
    host.dispatch_editor_action(Action::Undo).unwrap();
    assert_eq!(snapshot(&host), seeded);
    host.dispatch_editor_action(Action::Redo).unwrap();
    host.dispatch_editor_action(Action::Redo).unwrap();
    assert_eq!(snapshot(&host), replaced);
    assert_eq!(
        native_choice_picture(&mut host, bounds, effect_id),
        replaced_pixels
    );
}

fn settle_openfx_inspector_button(host: &mut AppUiHost, bounds: Rect) {
    let deadline = Instant::now() + Duration::from_secs(8);
    while host.pending_openfx_state_command.is_some() {
        host.poll_background_tasks(bounds);
        assert!(Instant::now() < deadline, "Inspector button did not finish");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
#[ignore = "requires native Parametric write probe and matching Product"]
fn native_parametric_button_keys_are_atomic_and_reopen() {
    use crate::app::product_action::{
        VisualEffectPressButtonPayload, VisualEffectProductAction, VisualEffectTargetPayload,
    };
    use mondrian_core::automation::AnimationChannelValue;
    use mondrian_export::preset::TimelineExportRange;
    const TEST: &str = "app_ui::host::tests::native_parametric_button_keys_are_atomic_and_reopen";
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    let binary =
        PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_PARAMETRIC_WRITE_BINARY").unwrap());
    let extent = mondrian_timeline::SequenceSettings::MIN_WIDTH
        .max(mondrian_timeline::SequenceSettings::MIN_HEIGHT);
    let (mut state, clip_id, effect_id) = native_filter_project(extent, &binary);
    let read = |state: &AppState| {
        let sequence = state.active_sequence().unwrap();
        let clip = sequence.find_clip(clip_id).unwrap();
        let effect = clip.effects.iter().find(|effect| effect.id == effect_id).unwrap();
        let path = mondrian_core::effect_data::namespaced_effect_path(
            effect_id,
            &crate::openfx_effect::openfx_parameter_path("curve"),
        );
        let property = effect.properties.property(&path).unwrap();
        property.channels()[0]
            .keyframes()
            .iter()
            .map(|key| {
                let AnimationChannelValue::ParametricCurves(curves) = &key.value else {
                    panic!("native keys must retain their complete typed shape");
                };
                (
                    key.id,
                    key.time.to_frame_coordinate(sequence.settings.frame_rate).unwrap(),
                    curves.clone(),
                )
            })
            .collect::<Vec<_>>()
    };
    let press = |host: &mut AppUiHost, name: &str| {
        host.dispatch_editor_action(
            ProductAction::VisualEffect(VisualEffectProductAction::PressButton(
                VisualEffectPressButtonPayload {
                    target: VisualEffectTargetPayload { clip_id, effect_id },
                    name: name.to_owned(),
                },
            ))
            .into_external_action(),
        )
        .unwrap();
        assert!(host.pending_openfx_state_command.is_some());
    };
    let bounds = Rect::new(0.0, 0.0, 1180.0, 680.0);
    let dir = tempfile::tempdir().unwrap();
    state.seek(4).unwrap();
    let mut host = native_choice_host(state, dir.path().join("writeback.toml"), bounds);
    let initial = native_choice_picture(&mut host, bounds, effect_id);
    assert!(read(&host.app_state()).is_empty());

    press(&mut host, "plant-keys");
    let stale = host.pending_openfx_state_command.take().unwrap();
    let proposal = stale.reply.recv_timeout(Duration::from_secs(3)).unwrap().unwrap().unwrap();
    assert_eq!(proposal.edits.len(), 2);
    host.app_state.borrow_mut().seek(5).unwrap();
    assert!(host
        .finish_openfx_state_command(stale, Ok(Some(proposal)))
        .unwrap_err()
        .to_string()
        .contains("action author changed"));
    assert!(read(&host.app_state()).is_empty());
    host.refresh_window_preview_state();
    assert_eq!(native_choice_picture(&mut host, bounds, effect_id), initial);
    let owner = host.presented_openfx_frame(effect_id.into()).unwrap().origin();

    press(&mut host, "plant-keys");
    settle_openfx_inspector_button(&mut host, bounds);
    let planted = read(&host.app_state());
    assert_eq!(
        planted.iter().map(|entry| entry.1).collect::<Vec<_>>(),
        [1.5, 4.5]
    );
    assert_eq!(planted[0].2.channels()[0].last().unwrap().y, 1.0);
    assert_eq!(planted[1].2.channels()[0].last().unwrap().y, 0.5);
    let first_edit = native_choice_picture(&mut host, bounds, effect_id);
    assert_ne!(initial, first_edit);
    assert!(owner.same_instance(host.presented_openfx_frame(effect_id.into()).unwrap().origin()));

    press(&mut host, "replace-key");
    settle_openfx_inspector_button(&mut host, bounds);
    let replaced = read(&host.app_state());
    assert_eq!(replaced.len(), 2);
    assert_eq!(replaced[0], planted[0]);
    assert_eq!(replaced[1].0, planted[1].0);
    assert_eq!(replaced[1].2.channels()[0].last().unwrap().y, 0.625);
    let second_edit = native_choice_picture(&mut host, bounds, effect_id);
    assert_ne!(second_edit, first_edit);
    assert!(owner.same_instance(host.presented_openfx_frame(effect_id.into()).unwrap().origin()));

    press(&mut host, "reject-key");
    let failed = host.pending_openfx_state_command.take().unwrap();
    let reply = failed.reply.recv_timeout(Duration::from_secs(3)).unwrap();
    assert!(reply.is_err());
    assert!(host.finish_openfx_state_command(failed, reply).is_err());
    assert_eq!(read(&host.app_state()), replaced);
    host.dispatch_editor_action(Action::Undo).unwrap();
    assert_eq!(read(&host.app_state()), planted);
    host.dispatch_editor_action(Action::Undo).unwrap();
    assert!(read(&host.app_state()).is_empty());
    host.dispatch_editor_action(Action::Redo).unwrap();
    host.dispatch_editor_action(Action::Redo).unwrap();
    assert_eq!(read(&host.app_state()), replaced);

    let archive = dir.path().join("parametric.mdp");
    host.app_state.borrow_mut().save_project_file_as(archive.clone()).unwrap();
    host.preview_service.shutdown();
    drop(host);
    let mut reopened = AppState::new();
    reopened.open_project_file(archive).unwrap();
    reopened.select_effect_by_id(clip_id, effect_id).unwrap();
    assert_eq!(read(&reopened), replaced);
    reopened.seek(5).unwrap();
    let mut host = native_choice_host(reopened, dir.path().join("reopened.toml"), bounds);
    assert_eq!(
        native_choice_picture(&mut host, bounds, effect_id),
        second_edit
    );

    let output = dir.path().join("parametric.exrseq");
    let mut state = host.app_state.borrow_mut();
    let mut request = viewer_frame_export_request(&state, output.clone());
    request.range = TimelineExportRange::WorkArea { start_frame: 4, end_frame_exclusive: 6 };
    let job = state.enqueue_timeline_export(request).unwrap();
    let pixels = (extent * extent) as usize;
    let before = vec![[1.0, 0.625, 0.0, 1.0]; pixels];
    let after = vec![[0.625, 0.625, 0.0, 1.0]; pixels];
    assert_viewer_export_frames(&mut state, job, &output, &[&before, &after]);
}

#[test]
#[ignore = "requires native Parametric write probe and matching Product"]
fn native_parametric_copy_and_delete_share_the_author_timeline() {
    use crate::app::product_action::{
        VisualEffectPressButtonPayload, VisualEffectProductAction, VisualEffectTargetPayload,
    };
    use mondrian_core::automation::{AnimationChannelValue, InterpolationType, Keyframe};
    use mondrian_core::{ParametricCurves, ParametricPoint, PropertyValue, TimeScale};
    const TEST: &str =
        "app_ui::host::tests::native_parametric_copy_and_delete_share_the_author_timeline";
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    let binary =
        PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_PARAMETRIC_WRITE_BINARY").unwrap());
    let extent = mondrian_timeline::SequenceSettings::MIN_WIDTH
        .max(mondrian_timeline::SequenceSettings::MIN_HEIGHT);
    let (mut state, clip_id, effect_id) = native_filter_project(extent, &binary);
    state.seek(2).unwrap();
    // A dormant exact copy is still a different author state. The native
    // replacement must activate its timeline even when all shapes match.
    let sequence = state.active_sequence_mut_uncommitted().unwrap();
    let copy_time = TimelineTime::from_frame_position(FramePosition::new(11, sequence.time_base()))
        .unwrap()
        .checked_scale(TimeScale::new(1, 2).unwrap())
        .unwrap();
    let effect = &mut sequence.find_clip_mut(clip_id).unwrap().effects[0];
    let target_path = mondrian_core::effect_data::namespaced_effect_path(
        effect_id,
        &crate::openfx_effect::openfx_parameter_path("target"),
    );
    let mut dormant = effect.properties.property(&target_path).unwrap().clone();
    let domain = [2.0, 3.0];
    let dormant_base = ParametricCurves::new(
        domain,
        vec![vec![
            ParametricPoint { x: 0.0, y: 0.0 },
            ParametricPoint { x: 1.0, y: 1.0 },
        ]],
    )
    .unwrap();
    dormant.set_static_value(PropertyValue::ParametricCurves(dormant_base)).unwrap();
    let curves = ParametricCurves::new(
        domain,
        vec![vec![
            ParametricPoint { x: 0.0, y: 0.0 },
            ParametricPoint { x: 0.5, y: 0.25 },
            ParametricPoint { x: 1.0, y: 0.5 },
        ]],
    )
    .unwrap();
    dormant
        .set_exact_keyframe(Keyframe::from_preset(
            copy_time,
            PropertyValue::ParametricCurves(curves),
            InterpolationType::Hold,
        ))
        .unwrap();
    dormant.set_animation_enabled(false);
    effect.properties.upsert(dormant);
    let property = |state: &AppState, name| {
        let effect = &state.active_sequence().unwrap().find_clip(clip_id).unwrap().effects[0];
        let path = mondrian_core::effect_data::namespaced_effect_path(
            effect_id,
            &crate::openfx_effect::openfx_parameter_path(name),
        );
        effect.properties.property(&path).unwrap().clone()
    };
    let bounds = Rect::new(0.0, 0.0, 1180.0, 680.0);
    let dir = tempfile::tempdir().unwrap();
    let mut host = native_choice_host(state, dir.path().join("copy-delete.toml"), bounds);
    let initial = native_choice_picture(&mut host, bounds, effect_id);
    let submit = |host: &mut AppUiHost, name: &str| {
        host.dispatch_editor_action(
            ProductAction::VisualEffect(VisualEffectProductAction::PressButton(
                VisualEffectPressButtonPayload {
                    target: VisualEffectTargetPayload { clip_id, effect_id },
                    name: name.to_owned(),
                },
            ))
            .into_external_action(),
        )
        .unwrap();
        assert!(host.pending_openfx_state_command.is_some());
    };
    let press = |host: &mut AppUiHost, name: &str| {
        let owner = host.presented_openfx_frame(effect_id.into()).unwrap().origin();
        submit(host, name);
        settle_openfx_inspector_button(host, bounds);
        let preview = native_choice_picture(host, bounds, effect_id);
        assert!(
            owner.same_instance(host.presented_openfx_frame(effect_id.into()).unwrap().origin())
        );
        preview
    };

    assert_eq!(press(&mut host, "plant-keys"), initial);
    let source = property(&host.app_state(), "curve");
    let [earlier, later] = source.channels()[0].keyframes() else {
        panic!("two authored keys")
    };
    assert_eq!(press(&mut host, "copy-keys"), initial);
    let mirror = property(&host.app_state(), "target");
    assert!(
        mirror.is_enabled(),
        "copy must enable the previously dormant target"
    );
    let [copied] = mirror.channels()[0].keyframes() else {
        panic!("one ranged copy")
    };
    let rate = host.app_state().active_sequence().unwrap().settings.frame_rate;
    assert_eq!(copied.time.to_frame_coordinate(rate).unwrap(), 5.5);
    let (
        AnimationChannelValue::ParametricCurves(copy),
        AnimationChannelValue::ParametricCurves(original),
    ) = (&copied.value, &later.value)
    else {
        panic!("typed Parametric keys")
    };
    assert_ne!(copy.domain(), original.domain());
    assert_eq!(copy.domain(), domain);
    assert_eq!(copy.channels(), original.channels());
    assert_eq!(property(&host.app_state(), "curve"), source);

    let active_keys = |state: &mondrian_core::AnimatedProperty| {
        state.channels()[0]
            .keyframes()
            .iter()
            .map(|key| (key.id, key.time))
            .collect::<Vec<_>>()
    };
    let topology = active_keys(&source);
    submit(&mut host, "reject-point-delete");
    let failed = host.pending_openfx_state_command.take().unwrap();
    let reply = failed.reply.recv_timeout(Duration::from_secs(3)).unwrap();
    assert!(reply.is_err());
    assert!(host.finish_openfx_state_command(failed, reply).is_err());
    assert_eq!(property(&host.app_state(), "curve"), source);
    assert_eq!(native_choice_picture(&mut host, bounds, effect_id), initial);

    press(&mut host, "delete-point");
    let edited = property(&host.app_state(), "curve");
    assert_eq!(active_keys(&edited), topology);
    let PropertyValue::ParametricCurves(base) = edited.static_value() else {
        panic!("curve base")
    };
    assert_eq!(base.channels()[0], [ParametricPoint { x: 0.0, y: 0.0 }]);
    let AnimationChannelValue::ParametricCurves(latest) =
        &edited.channels()[0].keyframes()[1].value
    else {
        panic!("curve key")
    };
    assert_eq!(
        latest.channels()[0],
        [
            ParametricPoint { x: 0.0, y: 0.0 },
            ParametricPoint { x: 1.0, y: 0.5 },
        ]
    );
    press(&mut host, "clear-points");
    let emptied = property(&host.app_state(), "curve");
    assert_eq!(active_keys(&emptied), topology);
    let PropertyValue::ParametricCurves(base) = emptied.static_value() else {
        panic!("curve base")
    };
    assert!(base.channels()[0].is_empty());
    assert!(emptied.channels()[0].keyframes().iter().all(|key| {
            matches!(&key.value, AnimationChannelValue::ParametricCurves(value) if value.channels()[0].is_empty())
        }));
    host.dispatch_editor_action(Action::Undo).unwrap();
    assert_eq!(property(&host.app_state(), "curve"), edited);
    host.dispatch_editor_action(Action::Undo).unwrap();
    assert_eq!(property(&host.app_state(), "curve"), source);
    assert_eq!(native_choice_picture(&mut host, bounds, effect_id), initial);

    let sampled = press(&mut host, "delete-exact");
    assert_ne!(sampled, initial);
    let remaining = property(&host.app_state(), "curve");
    assert_eq!(
        remaining.channels()[0].keyframes(),
        std::slice::from_ref(later)
    );
    assert!(remaining.keyframe_at(earlier.time).is_none());
    assert_eq!(press(&mut host, "delete-all"), sampled);
    let cleared = property(&host.app_state(), "curve");
    assert!(!cleared.is_enabled() && cleared.channels()[0].keyframes().is_empty());
    let PropertyValue::ParametricCurves(base) = cleared.static_value() else {
        panic!("curve base")
    };
    assert_eq!(base.channels()[0].last().unwrap().y, 0.5);

    assert_eq!(press(&mut host, "copy-back"), sampled);
    let restored = property(&host.app_state(), "curve");
    let [restored_key] = restored.channels()[0].keyframes() else {
        panic!("one full copy")
    };
    assert_eq!(restored_key.time, copied.time);
    assert_eq!(&restored_key.value, &later.value);
    host.dispatch_editor_action(Action::Undo).unwrap();
    assert_eq!(property(&host.app_state(), "curve"), cleared);
    host.dispatch_editor_action(Action::Redo).unwrap();
    assert_eq!(property(&host.app_state(), "curve"), restored);
    assert_eq!(property(&host.app_state(), "target"), mirror);
}

#[test]
#[ignore = "requires the published Natron Misc bundle and a rebuilt product"]
fn published_colorlookup_set_rgb_commits_once_and_reopens_for_float_export() {
    use crate::app::product_action::{
        VisualEffectPressButtonPayload, VisualEffectProductAction, VisualEffectTargetPayload,
    };
    use mondrian_core::{ParametricCurves, ParametricPoint, PropertyValue};
    const TEST: &str =
            "app_ui::host::tests::published_colorlookup_set_rgb_commits_once_and_reopens_for_float_export";
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_COLORLOOKUP_BINARY").unwrap());
    let extent = mondrian_timeline::SequenceSettings::MIN_WIDTH
        .max(mondrian_timeline::SequenceSettings::MIN_HEIGHT);
    let (mut state, clip_id, effect_id) = native_filter_project_with_identifier(
        extent,
        &binary,
        Some("net.sf.openfx.ColorLookupPlugin"),
    );
    let target = [0.125_f64, 0.25, 0.5, 0.625];
    let lookup_path = |name| {
        mondrian_core::effect_data::namespaced_effect_path(
            effect_id,
            &crate::openfx_effect::openfx_parameter_path(name),
        )
    };
    let read_curves = |state: &AppState| -> ParametricCurves {
        let sequence = state.active_sequence().unwrap();
        let clip = sequence.find_clip(clip_id).unwrap();
        let effect = clip.effects.iter().find(|effect| effect.id == effect_id).unwrap();
        let PropertyValue::ParametricCurves(curves) =
            effect.properties.property(&lookup_path("lookupTable")).unwrap().static_value()
        else {
            panic!("ColorLookup must expose the typed curve parameter")
        };
        curves.clone()
    };
    let clip = state.active_sequence_mut_uncommitted().unwrap().find_clip_mut(clip_id).unwrap();
    clip.set_solid_color(Color::BLACK).unwrap();
    let effect = &mut clip.effects[0];
    for (name, value) in [("source", [0.0, 0.0, 0.0, 1.0]), ("target", target)] {
        let id = effect
            .properties
            .property(&lookup_path(name))
            .unwrap()
            .descriptor
            .parameter_id()
            .clone();
        effect
            .set_static_value_by_parameter(&id, PropertyValue::DoubleColor(value))
            .unwrap();
    }
    let press = || {
        ProductAction::VisualEffect(VisualEffectProductAction::PressButton(
            VisualEffectPressButtonPayload {
                target: VisualEffectTargetPayload { clip_id, effect_id },
                name: "setRGB".to_owned(),
            },
        ))
        .into_external_action()
    };
    let bounds = Rect::new(0.0, 0.0, 1180.0, 680.0);
    let directory = tempfile::tempdir().unwrap();
    let mut host = native_choice_host(state, directory.path().join("inspector.toml"), bounds);
    let before = read_curves(&host.app_state());
    let black = native_choice_picture(&mut host, bounds, effect_id);
    assert_eq!(black, [0, 0, 0, 255]);

    // Observe a genuine foreign proposal, then revoke its authoring time
    // before delivery. The effect must keep its original project curve.
    host.dispatch_editor_action(press()).unwrap();
    let stale = host.pending_openfx_state_command.take().expect("queued ColorLookup pulse");
    let proposal = stale
        .reply
        .recv_timeout(Duration::from_secs(3))
        .expect("native proposal")
        .unwrap()
        .unwrap();
    assert!(Instant::now() < stale.deadline);
    assert_eq!(
        proposal.edits.len(),
        1,
        "three channel writes form one curve proposal"
    );
    assert_eq!(read_curves(&host.app_state()), before);
    host.app_state.borrow_mut().seek(1).unwrap();
    let rejection = host.finish_openfx_state_command(stale, Ok(Some(proposal)));
    assert!(rejection.unwrap_err().to_string().contains("action author changed"));
    assert_eq!(read_curves(&host.app_state()), before);
    host.refresh_window_preview_state();
    assert_eq!(native_choice_picture(&mut host, bounds, effect_id), black);
    let owner = host.presented_openfx_frame(effect_id.into()).unwrap().origin();

    host.dispatch_editor_action(press()).unwrap();
    settle_openfx_inspector_button(&mut host, bounds);
    let mut expected = before.channels().to_vec();
    for (channel, value) in expected[1..4].iter_mut().zip(target) {
        channel[0] = ParametricPoint { x: 0.0, y: value };
    }
    let edited = ParametricCurves::new(before.domain(), expected).unwrap();
    assert_eq!(read_curves(&host.app_state()), edited);
    let preview = native_choice_picture(&mut host, bounds, effect_id);
    assert!(preview[2] > preview[1] && preview[1] > preview[0] && preview[0] > black[0]);
    assert_eq!(preview[3], black[3]);
    let after = host.presented_openfx_frame(effect_id.into()).unwrap().origin();
    assert!(owner.same_instance(after));
    assert_ne!(owner, after);

    host.dispatch_editor_action(Action::Undo).unwrap();
    assert_eq!(read_curves(&host.app_state()), before);
    assert_eq!(native_choice_picture(&mut host, bounds, effect_id), black);
    host.dispatch_editor_action(Action::Redo).unwrap();
    assert_eq!(read_curves(&host.app_state()), edited);
    assert_eq!(native_choice_picture(&mut host, bounds, effect_id), preview);

    let archive = directory.path().join("lookup.mdp");
    host.app_state.borrow_mut().save_project_file_as(archive.clone()).unwrap();
    host.preview_service.shutdown();
    drop(host);
    let mut reopened = AppState::new();
    reopened.open_project_file(archive).unwrap();
    reopened.select_effect_by_id(clip_id, effect_id).unwrap();
    assert_eq!(read_curves(&reopened), edited);
    let mut host = native_choice_host(reopened, directory.path().join("reopened.toml"), bounds);
    assert_eq!(native_choice_picture(&mut host, bounds, effect_id), preview);
    let output = directory.path().join("lookup.exrseq");
    let mut state = host.app_state.borrow_mut();
    let request = viewer_frame_export_request(&state, output.clone());
    let job = state.enqueue_timeline_export(request).unwrap();
    let [red, green, blue, _] = target.map(|value| value as f32);
    let pixels = vec![[red, green, blue, 1.0]; (extent * extent) as usize];
    assert_viewer_export_pixels(&mut state, job, &output, &pixels);
}

#[test]
#[ignore = "requires published Natron Misc and a matching Product binary"]
fn published_colorlookup_timeline_matches_preview_and_float_export() {
    use crate::app::product_action::{
        VisualEffectPressButtonPayload, VisualEffectProductAction, VisualEffectTargetPayload,
    };
    use mondrian_core::automation::{InterpolationType, PropertyMutation};
    use mondrian_core::{
        FramePosition, ParametricCurves, ParametricPoint, PropertyHost, PropertyValue,
    };
    use mondrian_export::preset::TimelineExportRange;

    const TEST: &str =
        "app_ui::host::tests::published_colorlookup_timeline_matches_preview_and_float_export";
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_COLORLOOKUP_BINARY").unwrap());
    let extent = mondrian_timeline::SequenceSettings::MIN_WIDTH
        .max(mondrian_timeline::SequenceSettings::MIN_HEIGHT);
    let (mut state, clip_id, effect_id) = native_filter_project_with_identifier(
        extent,
        &binary,
        Some("net.sf.openfx.ColorLookupPlugin"),
    );
    let key_frame = 2;
    let rgb = [0.125_f32, 0.25, 0.5];
    let inserted_rgb = [0.625_f32, 0.375, 0.1875];
    let sequence = state.active_sequence_mut_uncommitted().unwrap();
    let key_time =
        TimelineTime::from_frame_position(FramePosition::new(key_frame, sequence.time_base()))
            .unwrap();
    let clip = sequence.find_clip_mut(clip_id).unwrap();
    clip.set_solid_color(Color::BLACK).unwrap();
    let effect = &mut clip.effects[0];
    let (path, property) = effect
        .properties
        .iter()
        .find(|(_, property)| matches!(property.static_value(), PropertyValue::ParametricCurves(_)))
        .unwrap();
    assert!(property.descriptor.schema.is_animatable);
    let path = path.to_owned();
    let PropertyValue::ParametricCurves(base) = property.static_value() else {
        unreachable!("ColorLookup transfer parameter is parametric");
    };
    let mut channels = base.channels().to_vec();
    for (channel, value) in channels[1..4].iter_mut().zip(rgb) {
        channel[0] = ParametricPoint { x: 0.0, y: f64::from(value) };
    }
    let changed = ParametricCurves::new(base.domain(), channels).unwrap();
    effect
        .apply_property_mutation(PropertyMutation::EnableAnimation {
            path: path.clone(),
            time: TimelineTime::ZERO,
        })
        .unwrap();
    effect
        .apply_property_mutation(PropertyMutation::WriteValue {
            path: path.clone(),
            time: key_time,
            value: PropertyValue::ParametricCurves(changed),
            interpolation: InterpolationType::Hold,
        })
        .unwrap();
    for (name, value) in [
        ("source", [0.0, 0.0, 0.0, 1.0]),
        (
            "target",
            [
                inserted_rgb[0] as f64,
                inserted_rgb[1] as f64,
                inserted_rgb[2] as f64,
                1.0,
            ],
        ),
    ] {
        let target_path = mondrian_core::effect_data::namespaced_effect_path(
            effect_id,
            &crate::openfx_effect::openfx_parameter_path(name),
        );
        effect
            .apply_property_mutation(PropertyMutation::SetStaticValue {
                path: target_path,
                value: PropertyValue::DoubleColor(value),
            })
            .unwrap();
    }

    let bounds = Rect::new(0.0, 0.0, 1180.0, 680.0);
    let directory = tempfile::tempdir().unwrap();
    state.seek(key_frame - 1).unwrap();
    let mut host = native_choice_host(state, directory.path().join("inspector.toml"), bounds);
    let before = native_choice_picture(&mut host, bounds, effect_id);
    assert_eq!(before, [0, 0, 0, 255]);
    host.app_state.borrow_mut().seek(key_frame).unwrap();
    host.refresh_window_preview_state();
    let after = native_choice_picture(&mut host, bounds, effect_id);
    assert!(after[2] > after[1] && after[1] > after[0] && after[0] > 0);
    assert_eq!(after[3], before[3]);
    host.app_state.borrow_mut().seek(key_frame - 1).unwrap();
    host.refresh_window_preview_state();
    assert_eq!(native_choice_picture(&mut host, bounds, effect_id), before);

    let owner = host.presented_openfx_frame(effect_id.into()).unwrap().origin();
    host.dispatch_editor_action(
        ProductAction::VisualEffect(VisualEffectProductAction::PressButton(
            VisualEffectPressButtonPayload {
                target: VisualEffectTargetPayload { clip_id, effect_id },
                name: "setRGB".to_owned(),
            },
        ))
        .into_external_action(),
    )
    .unwrap();
    settle_openfx_inspector_button(&mut host, bounds);
    let inserted = native_choice_picture(&mut host, bounds, effect_id);
    assert!(inserted[0] > inserted[1] && inserted[1] > inserted[2] && inserted[2] > 0);
    assert!(owner.same_instance(host.presented_openfx_frame(effect_id.into()).unwrap().origin()));
    let authored = host.app_state();
    let sequence = authored.active_sequence().unwrap();
    let property = sequence.find_clip(clip_id).unwrap().effects[0]
        .properties
        .property(&path)
        .unwrap();
    assert_eq!(
        property
            .keyframe_times()
            .iter()
            .map(|time| { time.to_frame_coordinate(sequence.settings.frame_rate).unwrap() })
            .collect::<Vec<_>>(),
        [0.0, 1.0, 2.0]
    );
    drop(authored);

    let output = directory.path().join("lookup-timeline.exrseq");
    let mut state = host.app_state.borrow_mut();
    let mut request = viewer_frame_export_request(&state, output.clone());
    request.range = TimelineExportRange::WorkArea {
        start_frame: key_frame - 2,
        end_frame_exclusive: key_frame + 1,
    };
    let job = state.enqueue_timeline_export(request).unwrap();
    let pixel_count = (extent * extent) as usize;
    let black = vec![[0.0, 0.0, 0.0, 1.0]; pixel_count];
    let edited = vec![[inserted_rgb[0], inserted_rgb[1], inserted_rgb[2], 1.0]; pixel_count];
    let lit = vec![[rgb[0], rgb[1], rgb[2], 1.0]; pixel_count];
    assert_viewer_export_frames(&mut state, job, &output, &[&black, &edited, &lit]);
}

#[test]
#[ignore = "requires BytesDefaultProbe and a rebuilt product"]
fn inspector_openfx_button_commits_private_bytes_to_the_clip_and_undoes() {
    use crate::app::product_action::{
        VisualEffectPressButtonPayload, VisualEffectProductAction, VisualEffectTargetPayload,
    };
    const TEST: &str =
        "app_ui::host::tests::inspector_openfx_button_commits_private_bytes_to_the_clip_and_undoes";
    if !crate::openfx_host::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_BYTES_DEFAULT_BINARY").unwrap());
    let extent = mondrian_timeline::SequenceSettings::MIN_WIDTH
        .max(mondrian_timeline::SequenceSettings::MIN_HEIGHT);
    let (state, clip_id, effect_id) = native_filter_project(extent, &binary);
    state.active_sequence().unwrap().settings.validate().unwrap();
    let target = VisualEffectTargetPayload { clip_id, effect_id };
    let make_action = |name: &str| {
        ProductAction::VisualEffect(VisualEffectProductAction::PressButton(
            VisualEffectPressButtonPayload { target, name: name.to_owned() },
        ))
        .into_external_action()
    };
    let read_value = |state: &AppState| {
        let effect = state
            .active_sequence()
            .unwrap()
            .find_clip(clip_id)
            .unwrap()
            .effects
            .iter()
            .find(|effect| effect.id == effect_id)
            .unwrap();
        let path = mondrian_core::effect_data::namespaced_effect_path(
            effect_id,
            &crate::openfx_effect::openfx_parameter_path("payload"),
        );
        let mondrian_core::PropertyValue::Bytes(value) =
            effect.properties.property(&path).unwrap().static_value()
        else {
            panic!("one Bytes parameter")
        };
        value.clone()
    };
    let bounds = Rect::new(0.0, 0.0, 1180.0, 680.0);
    let dir = tempfile::tempdir().unwrap();
    let mut host = native_choice_host(state, dir.path().join("inspector.toml"), bounds);
    native_choice_picture(&mut host, bounds, effect_id);
    let shown = host.presented_openfx_frame(effect_id.into()).unwrap();
    let before = read_value(&host.app_state());
    assert_eq!(before.as_slice().len(), 10 * 1024 * 1024);
    assert!(!app_state_action_enabled(
        &make_action("disabled"),
        &host.app_state.borrow()
    ));
    assert!(!app_state_action_enabled(
        &make_action("payload"),
        &host.app_state.borrow()
    ));

    let actions = PendingUiActions::default();
    actions.push(make_action("apply-opaque"));
    host.drain_pending_actions(&actions, bounds, &NoopPlatformService);
    assert!(host.pending_openfx_state_command.is_some());
    settle_openfx_inspector_button(&mut host, bounds);
    assert_eq!(read_value(&host.app_state()).as_slice(), &[42]);
    native_choice_picture(&mut host, bounds, effect_id);
    let after = host.presented_openfx_frame(effect_id.into()).unwrap();
    assert!(shown.origin().same_instance(after.origin()));

    host.dispatch_editor_action(make_action("no-op")).unwrap();
    settle_openfx_inspector_button(&mut host, bounds);
    assert_eq!(read_value(&host.app_state()).as_slice(), &[42]);
    native_choice_picture(&mut host, bounds, effect_id);
    let no_op = host.presented_openfx_frame(effect_id.into()).unwrap();
    assert!(after.origin().same_instance(no_op.origin()));
    assert_ne!(after.origin(), no_op.origin());

    host.dispatch_editor_action(Action::Undo).unwrap();
    assert_eq!(read_value(&host.app_state()), before);
    host.dispatch_editor_action(Action::Redo).unwrap();
    let saved = read_value(&host.app_state());
    assert_eq!(saved.as_slice(), &[42]);

    let project = dir.path().join("button-state.mdp");
    host.dispatch_editor_action(Action::SaveProjectAs(project.clone())).unwrap();
    let deadline = Instant::now() + Duration::from_secs(12);
    while host.app_state().current_project_path() != Some(project.as_path()) {
        host.poll_background_tasks(bounds);
        assert!(
            Instant::now() < deadline,
            "project save did not publish: {:?}",
            host.app_state().status_hint()
        );
        std::thread::sleep(Duration::from_millis(3));
    }
    assert!(project.is_file());
    host.preview_service.shutdown();
    drop(host);

    let mut reopened = AppState::new();
    reopened.open_project_file(project).unwrap();
    reopened.select_effect_by_id(clip_id, effect_id).unwrap();
    assert_eq!(read_value(&reopened), saved);
    let mut host = native_choice_host(reopened, dir.path().join("reopened.toml"), bounds);
    let [red, green, blue, alpha] = native_choice_picture(&mut host, bounds, effect_id);
    assert!(red > green && blue > green && alpha == u8::MAX);
    let cold = host.presented_openfx_frame(effect_id.into()).unwrap();
    assert!(!cold.origin().same_instance(no_op.origin()));

    let output = dir.path().join("button-state.exrseq");
    let mut state = host.app_state.borrow_mut();
    let request = viewer_frame_export_request(&state, output.clone());
    let job = state.enqueue_timeline_export(request).expect("cold native export admission");
    // The probe reports the live byte in red and the value read during
    // CreateInstance in blue. Both must come from the reopened archive.
    let marker = f32::from(saved.as_slice()[0]);
    let pixels = vec![[marker, 0.0, marker, 1.0]; (extent * extent) as usize];
    assert_viewer_export_pixels(&mut state, job, &output, &pixels);
}

fn native_choice_host(state: AppState, preferences: PathBuf, bounds: Rect) -> AppUiHost {
    let mut host =
        AppUiHost::new_with_preferences_path(state, AppUiPreferences::default(), preferences);
    TreeWalker::layout(host.active_root_mut(), bounds);
    host.request_viewer_cpu_fallback("exercise the actual CPU raster path");
    host.refresh_window_preview_state();
    host
}

fn native_choice_picture(
    host: &mut AppUiHost,
    bounds: Rect,
    occurrence: impl Into<mondrian_effects::EffectProcessorOccurrenceId>,
) -> [u8; 4] {
    use crate::app::preview_viewer_overlay::ViewerOverlayWorker;
    let occurrence = occurrence.into();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        host.poll_background_tasks(bounds);
        if let Some(frame) = host.presented_openfx_frame(occurrence) {
            assert_eq!(frame.worker(), ViewerOverlayWorker::CpuFallback);
            if let ViewerPreviewState::Ready(ViewerFrameContent::Raster(raster)) =
                &*host.window_preview_state.borrow()
            {
                let center = (raster.height as usize / 2 * raster.width as usize
                    + raster.width as usize / 2)
                    * 4;
                return <[u8; 4]>::try_from(&raster.rgba[center..center + 4]).unwrap();
            }
        }
        if Instant::now() >= deadline {
            let preview = host.window_preview_state.borrow();
            let state = match &*preview {
                ViewerPreviewState::Unavailable(reason) => format!("{reason:?}"),
                ViewerPreviewState::Ready(_) => "ready without matching native origin".into(),
                ViewerPreviewState::Stale(_) => "stale raster".into(),
                other => format!("{other:?}"),
            };
            let diagnostics = host.preview_service.diagnostics();
            let app = host.app_state();
            let processor_ceiling =
                app.execution_resource_decision().preview.effect_cache.max_processor_bytes;
            panic!(
                    "native raster was not presented at frame {}: {state}; ready={}, loading={}, unavailable={}, processor ceiling={processor_ceiling}, feedback={:?}, {:?}",
                    app.current_frame(),
                    diagnostics.ready_frames,
                    diagnostics.loading_frames,
                    diagnostics.unavailable_frames,
                    app.processor_feedback,
                    diagnostics.unavailability,
                );
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn keyed_inspector_control<'a>(widget: &'a dyn Widget, key: &str) -> Option<&'a dyn Widget> {
    if widget.control_inspection_state().is_some_and(|state| state.key == key) {
        return Some(widget);
    }
    (0..widget.child_count()).find_map(|index| keyed_inspector_control(widget.child(index)?, key))
}

fn group_control_name(widget: &dyn Widget, key: &str) -> Option<String> {
    keyed_inspector_control(widget, key)?.accessibility()?.name
}

#[test]
#[ignore = "requires the TransitionProbe button mode and matching Product"]
fn native_transition_button_commits_sequence_values_and_keys_atomically() {
    use crate::app::product_action::{
        VideoTransitionPressButtonPayload, VideoTransitionProductAction,
    };
    use crate::app_ui::resource_dialog::InspectorPropertyTarget;
    use crate::openfx_effect::openfx_parameter_path;
    use mondrian_core::automation::{AnimationChannelValue, ParameterValueWrite};
    use mondrian_core::PropertyValue;
    use mondrian_ui_core::tree::WidgetTreeView;
    use mondrian_ui_core::types::KeyCode;
    use mondrian_ui_core::AccessibilityRole;
    use mondrian_ui_events::EventRouter;

    let (mut state, id) = native_transition_inspector_project("inspector_button", true);
    let installs = state.take_completed_openfx_installs();
    assert_eq!(installs.len(), 1);
    let frame = state.current_frame();
    let time = state.current_timeline_time().unwrap().unwrap();
    let rate = state.active_sequence().unwrap().settings.frame_rate;
    let snapshot = |state: &AppState| {
        let transition = &state.active_sequence().unwrap().video_transitions[0];
        assert_eq!(transition.id, id);
        let property = |name| transition.properties.property(&openfx_parameter_path(name)).unwrap();
        let scalar = property("GroupedValue").static_value().clone();
        let bytes = property("ButtonKeys").channels()[0]
            .keyframes()
            .iter()
            .map(|key| {
                let AnimationChannelValue::Bytes(value) = &key.value else {
                    panic!("expected a Bytes key")
                };
                (key.time, value.as_slice().to_vec())
            })
            .collect::<Vec<_>>();
        (scalar, bytes)
    };
    let before = snapshot(&state);
    let history = |state: &AppState| state.authoring_history().unwrap().diagnostics().undo_entries;
    let before_history = history(&state);
    let gate = state.active_sequence().unwrap().video_transitions[0]
        .properties
        .property(&openfx_parameter_path("EnableSampling"))
        .unwrap()
        .address();
    let directory = tempfile::tempdir().unwrap();
    let bounds = Rect::new(0.0, 0.0, 1472.0, 900.0);
    let mut host = native_choice_host(
        state,
        directory.path().join("transition-button.toml"),
        bounds,
    );
    let initial = native_choice_picture(&mut host, bounds, id);
    let owner = host.presented_native_effect_frame(id.into()).unwrap();
    let button_key = format!("inspector.transition.{id}.button.ApplySampling");
    let button =
        keyed_inspector_control(host.active_root(), &button_key).expect("live Transition button");
    let caption = button.accessibility().unwrap().name.unwrap();
    let button = button.id();
    let pending = PendingUiActions::default();
    let mut router = EventRouter::new(host.active_root().id());
    inspection_focus_by_tab(&mut host, &mut router, button, &pending);
    for event in [
        UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
        UiEvent::KeyUp { key: KeyCode::Enter, modifiers: Modifiers::none() },
    ] {
        router.route(
            event,
            &mut WidgetTreeView::new(host.active_root_mut()),
            &|action| pending.push(action),
        );
    }
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert!(
        host.pending_openfx_state_command.is_some(),
        "the Inspector button must submit to the resident worker"
    );
    settle_openfx_inspector_button(&mut host, bounds);
    let after = snapshot(&host.app_state());
    let PropertyValue::Double(old) = &before.0 else {
        panic!("expected a Double")
    };
    assert_eq!(after.0, PropertyValue::Double(*old + 0.25));
    let [(key_time, value)] = after.1.as_slice() else {
        panic!("one authored Bytes key")
    };
    assert_eq!(
        key_time.to_frame_coordinate(rate).unwrap(),
        time.to_frame_coordinate(rate).unwrap() + 0.5
    );
    assert_eq!(value.as_slice(), &[42]);
    assert_eq!(history(&host.app_state()), before_history + 1);
    let edited = native_choice_picture(&mut host, bounds, id);
    assert!(edited[0] > initial[0]);
    assert!(owner.same_instance(host.presented_native_effect_frame(id.into()).unwrap()));

    host.dispatch_editor_action(Action::Undo).unwrap();
    assert_eq!(snapshot(&host.app_state()), before);
    assert_eq!(native_choice_picture(&mut host, bounds, id), initial);
    host.dispatch_editor_action(Action::Redo).unwrap();
    assert_eq!(snapshot(&host.app_state()), after);
    assert_eq!(native_choice_picture(&mut host, bounds, id), edited);

    let press = |name: &str| {
        ProductAction::VideoTransition(VideoTransitionProductAction::PressButton(
            VideoTransitionPressButtonPayload { transition_id: id, name: name.to_owned() },
        ))
        .into_external_action()
    };
    let history_before_rejection = history(&host.app_state());
    host.dispatch_editor_action(press("RejectSampling")).unwrap();
    settle_openfx_inspector_button(&mut host, bounds);
    assert_eq!(snapshot(&host.app_state()), after);
    assert_eq!(history(&host.app_state()), history_before_rejection);
    assert_eq!(native_choice_picture(&mut host, bounds, id), edited);

    let archive = directory.path().join("transition-button.mdp");
    host.app_state.borrow_mut().save_project_file_as(archive.clone()).unwrap();
    pending.push(
        InspectorPropertyTarget::VideoTransition { transition_id: id, parameter: gate }
            .write_action(|parameter| ParameterValueWrite::Value {
                parameter,
                value: PropertyValue::Bool(false),
            }),
    );
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    native_choice_picture(&mut host, bounds, id);
    fn disabled_button(widget: &dyn Widget, name: &str) -> bool {
        widget.accessibility().is_some_and(|control| {
            control.role == AccessibilityRole::Button
                && control.name.as_deref() == Some(name)
                && control.state.disabled
                && !widget.can_focus()
        }) || (0..widget.child_count())
            .any(|index| widget.child(index).is_some_and(|child| disabled_button(child, name)))
    }
    assert!(disabled_button(host.active_root(), &caption));
    let disabled_history = history(&host.app_state());
    host.dispatch_editor_action(press("ApplySampling")).unwrap();
    settle_openfx_inspector_button(&mut host, bounds);
    assert_eq!(snapshot(&host.app_state()), after);
    assert_eq!(history(&host.app_state()), disabled_history);
    host.preview_service.shutdown();
    drop(host);

    let mut reopened = AppState::new();
    reopened.schedule_openfx_catalog_restore(installs);
    settle_inspector_openfx_catalog(&mut reopened);
    reopened.open_project_file(archive).unwrap();
    reopened.seek(frame).unwrap();
    assert_eq!(snapshot(&reopened), after);
    let mut reopened = native_choice_host(
        reopened,
        directory.path().join("reopened-transition.toml"),
        bounds,
    );
    assert_eq!(native_choice_picture(&mut reopened, bounds, id), edited);
}

#[test]
#[ignore = "requires the grouped TransitionProbe and matching Product"]
fn native_transition_inspector_uses_sequence_owned_group_editability() {
    exercise_native_transition_group_presentation(false);
}

#[test]
#[ignore = "requires the visibility mode of TransitionProbe and matching Product"]
fn native_transition_inspector_hides_and_restores_a_runtime_group() {
    exercise_native_transition_group_presentation(true);
}

fn native_transition_inspector_project(
    mode: &str,
    install: bool,
) -> (AppState, mondrian_core::VideoTransitionId) {
    use crate::app::product_action::{
        VideoTransitionCreateRegisteredPayload, VideoTransitionHandlePolicy,
        VideoTransitionProductAction, VisualEffectInstallOpenFxBundlePayload,
        VisualEffectProductAction,
    };
    use crate::openfx_adapter::inspect_openfx_binary;
    use crate::openfx_effect::{definition_key_for_plugin, register_selected_openfx_transition};
    use crate::openfx_host::OpenFxContext;

    let product = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_PRODUCT_BINARY").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TRANSITION_BINARY").unwrap());
    assert_eq!(
        std::env::var("MONDRIAN_OPENFX_TRANSITION_MODE").as_deref(),
        Ok(mode)
    );
    let inspection = inspect_openfx_binary(&product, &binary).unwrap();
    let plugin = inspection.unique_plugin("org.mondrian.fixture.transition").unwrap();
    let mut state = workspace_app_state();
    let definition_key = if install {
        let key =
            definition_key_for_plugin(&inspection, plugin, OpenFxContext::Transition).unwrap();
        state
            .dispatch_action(
                ProductAction::VisualEffect(VisualEffectProductAction::InstallOpenFxBundle(
                    VisualEffectInstallOpenFxBundlePayload {
                        path: binary.ancestors().nth(3).unwrap().to_path_buf(),
                        context: OpenFxContext::Transition,
                    },
                ))
                .into_external_action(),
            )
            .unwrap();
        settle_inspector_openfx_catalog(&mut state);
        key
    } else {
        register_selected_openfx_transition(&product, &inspection, plugin).unwrap()
    };
    let asset = state.create_solid_color_asset(Some("Transition Inspector endpoints")).unwrap();
    let sequence = state.active_sequence_mut_uncommitted().unwrap();
    sequence.settings = sequence.settings.clone().with_resolution(32, 32);
    sequence.settings.preview.resolution_scale = 1.0;
    let track = &mut sequence.video_tracks[0];
    let duration = TimelineTime::new(4, 1).unwrap();
    let left = Clip::new_solid_color(asset, Color::BLACK, TimelineTime::ZERO, duration).unwrap();
    let right = Clip::new_solid_color(asset, Color::WHITE, duration, duration).unwrap();
    let (left_clip_id, right_clip_id) = (left.id, right.id);
    track.add_clip(left).unwrap();
    track.add_clip(right).unwrap();
    let requested_range = state
        .default_video_transition_creation_range(left_clip_id, right_clip_id)
        .unwrap();
    state
        .dispatch_action(
            ProductAction::VideoTransition(VideoTransitionProductAction::CreateRegistered(
                VideoTransitionCreateRegisteredPayload {
                    definition_key,
                    left_clip_id,
                    right_clip_id,
                    requested_range,
                    handle_policy: VideoTransitionHandlePolicy::Reject,
                },
            ))
            .into_external_action(),
        )
        .unwrap();
    let id = state.selected_video_transition().unwrap().transition_id;
    let sequence = state.active_sequence().unwrap();
    let cut = sequence
        .find_clip(right_clip_id)
        .unwrap()
        .position
        .to_frame_position(
            sequence.settings.frame_rate,
            mondrian_core::FrameRounding::Nearest,
        )
        .unwrap()
        .frame;
    state.seek(cut).unwrap();
    (state, id)
}

fn settle_inspector_openfx_catalog(state: &mut AppState) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !state.poll_openfx_catalog() {
        assert!(
            Instant::now() < deadline,
            "OpenFX Inspector Catalog did not settle"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn exercise_native_transition_group_presentation(secret: bool) {
    use crate::app_ui::panels::inspector_groups::{InspectorEffectOwner, ToggleEffectGroup};
    use crate::app_ui::resource_dialog::InspectorPropertyTarget;
    use crate::openfx_effect::openfx_parameter_path;
    use mondrian_core::{automation::ParameterValueWrite, PropertyValue};
    use mondrian_effects::EffectProcessorPresentationTarget;

    let mode = if secret {
        "inspector_visibility"
    } else {
        "inspector_group"
    };
    let (state, id) = native_transition_inspector_project(mode, false);
    let sequence = state.active_sequence().unwrap();
    let property = |name| {
        sequence.video_transitions[0]
            .properties
            .property(&openfx_parameter_path(name))
            .unwrap()
            .address()
    };
    let gate = InspectorPropertyTarget::VideoTransition {
        transition_id: id,
        parameter: property("EnableSampling"),
    };
    let grouped = InspectorPropertyTarget::VideoTransition {
        transition_id: id,
        parameter: property("GroupedValue"),
    };
    let directory = tempfile::tempdir().unwrap();
    let bounds = Rect::new(0.0, 0.0, 1472.0, 900.0);
    let mut host = native_choice_host(
        state,
        directory.path().join("transition-group.toml"),
        bounds,
    );
    let pending = PendingUiActions::default();
    let write = |host: &mut AppUiHost, target: &InspectorPropertyTarget, value| {
        pending
            .push(target.write_action(|parameter| ParameterValueWrite::Value { parameter, value }));
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    };
    let group = || {
        ToggleEffectGroup {
            owner: InspectorEffectOwner::VideoTransition(id),
            group_id: "Sampling".into(),
        }
        .action()
    };
    let control_key = format!("inspector.transition.{id}.group.Sampling");
    let open_name =
        group_control_name(host.active_root(), &control_key).expect("Transition Group header");
    let no_edit_history = host.app_state().authoring_history().unwrap().diagnostics();
    pending.push(group());
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert_ne!(
        group_control_name(host.active_root(), &control_key).unwrap(),
        open_name
    );
    pending.push(group());
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert_eq!(
        group_control_name(host.active_root(), &control_key).unwrap(),
        open_name
    );
    assert_eq!(
        host.app_state().authoring_history().unwrap().diagnostics(),
        no_edit_history
    );

    native_choice_picture(&mut host, bounds, id);
    let original = host.presented_native_effect_frame(id.into()).unwrap();
    assert!(host.presented_openfx_layer_projection(id.into()).is_none());
    for enabled in [false, true] {
        write(&mut host, &gate, PropertyValue::Bool(enabled));
        native_choice_picture(&mut host, bounds, id);
        let current = host.presented_native_effect_frame(id.into()).unwrap();
        assert!(current.same_instance(original));
        assert_eq!(
            host.root.inspector_parameter_enabled(&grouped),
            Some(enabled)
        );
        assert_eq!(
            group_control_name(host.active_root(), &control_key).is_some(),
            !secret || enabled
        );
        let read_value = |state: &AppState| {
            state.active_sequence().unwrap().video_transitions[0]
                .properties
                .property(&openfx_parameter_path("GroupedValue"))
                .unwrap()
                .static_value()
                .clone()
        };
        let (value, history) = {
            let state = host.app_state();
            let rows = state
                .processor_feedback
                .presented_parameter_presentation(id, || Some(current))
                .unwrap();
            assert_eq!(
                rows.iter().find_map(|row| match &row.target {
                    EffectProcessorPresentationTarget::Group(name) if name == "Sampling" => {
                        Some((row.enabled, row.group_secret))
                    }
                    _ => None,
                }),
                (!enabled).then_some(if secret {
                    (None, Some(true))
                } else {
                    (Some(false), None)
                })
            );
            let PropertyValue::Double(value) = read_value(&state) else {
                panic!("expected an authored Double")
            };
            (
                value,
                state.authoring_history().unwrap().diagnostics().undo_entries,
            )
        };
        write(&mut host, &grouped, PropertyValue::Double(value + 0.25));
        let state = host.app_state();
        assert_eq!(
            read_value(&state),
            PropertyValue::Double(if enabled { value + 0.25 } else { value })
        );
        assert_eq!(
            state.authoring_history().unwrap().diagnostics().undo_entries,
            history + usize::from(enabled)
        );
    }
}

#[test]
#[ignore = "requires unmodified OpenFX Basic bundle and the matching Product"]
fn native_basic_inspector_rechecks_enabledness_and_preserves_authored_curve() {
    exercise_basic_inspector_editability(false);
}

#[test]
#[ignore = "requires Basic with scaleR disabled in DescribeInContext and the matching Product"]
fn native_basic_initially_disabled_parameter_keeps_its_author_identity() {
    exercise_basic_inspector_editability(true);
}

#[test]
#[ignore = "requires the official Basic with a disabled Components group and the matching Product"]
fn native_basic_inspector_rechecks_group_before_using_leaf_feedback() {
    use crate::app_ui::resource_dialog::InspectorPropertyTarget;
    use mondrian_core::automation::ParameterValueWrite;
    use mondrian_core::PropertyValue;

    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_REFERENCE_BINARY").unwrap());
    let (state, clip_id, effect_id) = native_filter_project(32, &binary);
    let effect = &state.active_sequence().unwrap().find_clip(clip_id).unwrap().effects[0];
    let property = |label| {
        effect
            .properties
            .iter()
            .find(|(_, property)| property.descriptor.display_name == label)
            .unwrap()
            .1
    };
    let red = property("red").address();
    let switch = property("Scale Individual Components").address();
    let original = property("red").clone();
    let directory = tempfile::tempdir().unwrap();
    let bounds = Rect::new(0.0, 0.0, 1472.0, 900.0);
    let mut host = native_choice_host(state, directory.path().join("basic-group.toml"), bounds);
    let pending = PendingUiActions::default();
    let action = |parameter, value| {
        InspectorPropertyTarget::Effect { clip_id, effect_id, parameter }
            .write_action(|parameter| ParameterValueWrite::Value { parameter, value })
    };

    native_choice_picture(&mut host, bounds, effect_id);
    pending.push(action(switch, PropertyValue::Bool(true)));
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    native_choice_picture(&mut host, bounds, effect_id);
    {
        let state = host.app_state();
        let rows = state
            .processor_feedback
            .presented_parameter_presentation(effect_id, || {
                host.presented_native_effect_frame(effect_id.into())
            })
            .expect("exact worker presentation for the displayed frame");
        let effect = &state.active_sequence().unwrap().find_clip(clip_id).unwrap().effects[0];
        let (path, _) = effect.properties.property_by_address(&red).unwrap();
        assert!(
            crate::app_ui::inspector_choice::presented_enabled(rows, effect_id, path, false),
            "the native leaf must be enabled independently of its enclosing Group"
        );
    }
    let history = host.app_state().authoring_history().unwrap().diagnostics().undo_entries;
    let PropertyValue::Double(value) = original.static_value() else {
        panic!("Basic red is a Double");
    };
    pending.push(action(red.clone(), PropertyValue::Double(value + 1.0)));
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    let state = host.app_state();
    let effect = &state.active_sequence().unwrap().find_clip(clip_id).unwrap().effects[0];
    assert_eq!(
        effect.properties.property_by_address(&red).unwrap().1,
        &original
    );
    assert_eq!(
        state.authoring_history().unwrap().diagnostics().undo_entries,
        history
    );
}

#[test]
#[ignore = "requires the SDK Basic nested Group runtime fixture and matching Product"]
fn native_basic_inspector_tracks_live_nested_group_editability() {
    exercise_basic_nested_group_presentation(false);
}

#[test]
#[ignore = "requires the SDK Basic nested-visibility fixture and matching Product"]
fn native_basic_inspector_hides_and_restores_a_runtime_group() {
    exercise_basic_nested_group_presentation(true);
}

fn exercise_basic_nested_group_presentation(secret: bool) {
    use crate::app_ui::resource_dialog::InspectorPropertyTarget;
    use mondrian_core::automation::ParameterValueWrite;
    use mondrian_core::PropertyValue;
    use mondrian_effects::EffectProcessorPresentationTarget;

    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_REFERENCE_BINARY").unwrap());
    let (state, clip_id, effect_id) = native_filter_project(32, &binary);
    let effect = &state.active_sequence().unwrap().find_clip(clip_id).unwrap().effects[0];
    let address = |label| {
        effect
            .properties
            .iter()
            .find(|(_, property)| property.descriptor.display_name == label)
            .unwrap()
            .1
            .address()
    };
    let red = address("red");
    let scale_components = address("Scale Individual Components");
    let target = |parameter| InspectorPropertyTarget::Effect { clip_id, effect_id, parameter };
    let red_target = target(red.clone());
    let directory = tempfile::tempdir().unwrap();
    let bounds = Rect::new(0.0, 0.0, 1472.0, 900.0);
    let mut host = native_choice_host(
        state,
        directory.path().join("basic-runtime-group.toml"),
        bounds,
    );
    let pending = PendingUiActions::default();
    let write = |host: &mut AppUiHost, target: &InspectorPropertyTarget, value| {
        pending
            .push(target.write_action(|parameter| ParameterValueWrite::Value { parameter, value }));
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    };

    let control_key = format!("inspector.effect.{clip_id}.{effect_id}.group.runtimeOuter");
    let mut owner = None;
    for enabled in [false, true, false, true] {
        write(
            &mut host,
            &target(scale_components.clone()),
            PropertyValue::Bool(enabled),
        );
        native_choice_picture(&mut host, bounds, effect_id);
        let current = host.presented_native_effect_frame(effect_id.into()).unwrap();
        let first: &mut crate::openfx_host::OpenFxNativeFrameIdentity =
            owner.get_or_insert(current);
        assert!(
            first.same_instance(current),
            "Group updates must use the same worker instance"
        );
        assert_eq!(
            host.root.inspector_parameter_enabled(&red_target),
            Some(enabled)
        );
        assert_eq!(
            group_control_name(host.active_root(), &control_key).is_some(),
            !secret || enabled
        );
        {
            let state = host.app_state();
            let rows = state
                .processor_feedback
                .presented_parameter_presentation(effect_id, || Some(current))
                .expect("exact feedback for the displayed frame");
            let group_rows = rows
                .iter()
                .filter_map(|row| match &row.target {
                    EffectProcessorPresentationTarget::Group(id) => {
                        Some((id.as_str(), row.enabled, row.group_secret))
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            let expected = (!enabled).then_some(if secret {
                ("runtimeOuter", None, Some(true))
            } else {
                ("runtimeOuter", Some(false), None)
            });
            assert_eq!(
                group_rows.as_slice(),
                expected.as_slice(),
                "only the changed Group is reported"
            );
            let effect = &state.active_sequence().unwrap().find_clip(clip_id).unwrap().effects[0];
            let (path, _) = effect.properties.property_by_address(&red).unwrap();
            assert!(crate::app_ui::inspector_choice::presented_enabled(
                rows, effect_id, path, false
            ));
        }

        let read_red = |host: &AppUiHost| {
            let state = host.app_state();
            state.active_sequence().unwrap().find_clip(clip_id).unwrap().effects[0]
                .properties
                .property_by_address(&red)
                .unwrap()
                .1
                .static_value()
                .clone()
        };
        let PropertyValue::Double(value) = read_red(&host) else {
            panic!("Basic red is a Double");
        };
        let history = host.app_state().authoring_history().unwrap().diagnostics().undo_entries;
        write(&mut host, &red_target, PropertyValue::Double(value + 1.0));
        assert_eq!(
            read_red(&host),
            PropertyValue::Double(value + f64::from(u8::from(enabled)))
        );
        assert_eq!(
            host.app_state().authoring_history().unwrap().diagnostics().undo_entries,
            history + usize::from(enabled)
        );
    }
}

fn exercise_basic_inspector_editability(initially_disabled: bool) {
    use crate::app_ui::resource_dialog::InspectorPropertyTarget;
    use mondrian_core::automation::ParameterValueWrite;
    use mondrian_core::PropertyValue;
    use mondrian_ui_core::{AccessibilityRole, AccessibilityValue};

    fn shows_red_control(widget: &dyn Widget, value: f64, enabled: bool) -> bool {
        widget.accessibility().is_some_and(|node| {
                node.role == AccessibilityRole::Slider
                    && matches!(node.value, Some(AccessibilityValue::Number { value: actual, .. }) if actual == value)
                    && node.state.disabled == !enabled
            }) || (0..widget.child_count()).any(|index| {
                widget.child(index).is_some_and(|child| shows_red_control(child, value, enabled))
            })
    }

    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_REFERENCE_BINARY").unwrap());
    let (mut state, clip_id, effect_id) = native_filter_project(32, &binary);
    let sequence = state.active_sequence_mut_uncommitted().unwrap();
    let effect = &mut sequence.find_clip_mut(clip_id).unwrap().effects[0];
    let path = |label| {
        effect
            .properties
            .iter()
            .find(|(_, property)| property.descriptor.display_name == label)
            .unwrap()
            .0
            .to_owned()
    };
    let red_path = path("red");
    let switch_path = path("Scale Individual Components");
    assert_eq!(
        effect
            .properties
            .property(&red_path)
            .unwrap()
            .descriptor
            .ui_metadata
            .initially_disabled,
        initially_disabled,
        "Basic fixture descriptor"
    );
    effect.properties.enable_animation(&red_path, TimelineTime::ZERO).unwrap();
    let red = effect.properties.property(&red_path).unwrap().address();
    let switch = effect.properties.property(&switch_path).unwrap().address();
    assert!(state
        .set_effect_parameter_values(
            clip_id,
            effect_id,
            &[ParameterValueWrite::Value {
                parameter: red.clone(),
                value: PropertyValue::Double(2.0),
            }]
        )
        .unwrap());
    let target = |parameter| InspectorPropertyTarget::Effect { clip_id, effect_id, parameter };
    let red_target = target(red.clone());
    let switch_target = target(switch);
    let red_property = |host: &AppUiHost| {
        let state = host.app_state();
        state.active_sequence().unwrap().find_clip(clip_id).unwrap().effects[0]
            .properties
            .property_by_address(&red)
            .unwrap()
            .1
            .clone()
    };
    let directory = tempfile::tempdir().unwrap();
    let bounds = Rect::new(0.0, 0.0, 1472.0, 900.0);
    let mut host = native_choice_host(state, directory.path().join("basic.toml"), bounds);
    let pending = PendingUiActions::default();
    let dispatch = |host: &mut AppUiHost, target: &InspectorPropertyTarget, value| {
        pending
            .push(target.write_action(|parameter| ParameterValueWrite::Value { parameter, value }));
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    };

    if initially_disabled {
        assert!(host.presented_native_effect_frame(effect_id.into()).is_none());
        assert!(shows_red_control(host.active_root(), 2.0, false));
        let original = red_property(&host);
        dispatch(&mut host, &red_target, PropertyValue::Double(3.0));
        assert_eq!(
            red_property(&host),
            original,
            "edit before the first native frame"
        );
    }
    let off = native_choice_picture(&mut host, bounds, effect_id);
    let original = red_property(&host);
    assert!(original.is_animated());
    assert_eq!(
        host.root.inspector_parameter_enabled(&red_target),
        Some(false)
    );
    assert!(shows_red_control(host.active_root(), 2.0, false));

    let group_action = || {
        crate::app_ui::panels::inspector_groups::ToggleEffectGroup {
            owner: crate::app_ui::panels::inspector_groups::InspectorEffectOwner::Effect {
                clip_id,
                effect_id,
            },
            group_id: "componentScales".into(),
        }
        .action()
    };
    let history_before = host.app_state().authoring_history().unwrap().diagnostics().undo_entries;
    pending.push(group_action());
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert!(!shows_red_control(host.active_root(), 2.0, false));
    host.refresh_root_models();
    assert!(!shows_red_control(host.active_root(), 2.0, false));
    pending.push(group_action());
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert!(shows_red_control(host.active_root(), 2.0, false));
    assert_eq!(red_property(&host), original);
    assert_eq!(
        host.app_state().authoring_history().unwrap().diagnostics().undo_entries,
        history_before,
        "expansion is local view state"
    );
    let ready = host.window_preview_state.replace(ViewerPreviewState::Loading);
    host.refresh_root_models();
    assert!(host.presented_native_effect_frame(effect_id.into()).is_none());
    assert!(shows_red_control(host.active_root(), 2.0, false));
    let history_before = host.app_state().authoring_history().unwrap().diagnostics().undo_entries;
    dispatch(&mut host, &red_target, PropertyValue::Double(3.0));
    assert_eq!(red_property(&host), original, "queued edit while disabled");
    assert_eq!(
        host.app_state().authoring_history().unwrap().diagnostics().undo_entries,
        history_before
    );
    host.window_preview_state.replace(ready);

    dispatch(&mut host, &switch_target, PropertyValue::Bool(true));
    let on = native_choice_picture(&mut host, bounds, effect_id);
    assert!(on[0] > off[0]);
    assert_eq!(
        red_property(&host),
        original,
        "switch must retain the authored keys"
    );
    assert_eq!(
        host.root.inspector_parameter_enabled(&red_target),
        Some(true)
    );
    assert!(shows_red_control(host.active_root(), 2.0, true));
    dispatch(&mut host, &red_target, PropertyValue::Double(3.0));
    let edited_picture = native_choice_picture(&mut host, bounds, effect_id);
    assert!(edited_picture[0] > on[0]);
    let edited = red_property(&host);
    assert_ne!(edited, original);
    assert!(edited.is_animated());

    if initially_disabled {
        let path = directory.path().join("basic-enabled.mdp");
        host.app_state.borrow_mut().save_project_file_as(path.clone()).unwrap();
        host.preview_service.shutdown();
        drop(host);
        let mut reopened = AppState::new();
        reopened.open_project_file(path).unwrap();
        reopened.select_effect_by_id(clip_id, effect_id).unwrap();
        host = native_choice_host(reopened, directory.path().join("reopened.toml"), bounds);
        assert_eq!(
            red_property(&host),
            edited,
            "same authored parameter after reopening"
        );
        assert_eq!(
            native_choice_picture(&mut host, bounds, effect_id),
            edited_picture
        );
        assert!(shows_red_control(host.active_root(), 3.0, true));
    }

    dispatch(&mut host, &switch_target, PropertyValue::Bool(false));
    assert_eq!(native_choice_picture(&mut host, bounds, effect_id), off);
    assert!(shows_red_control(host.active_root(), 3.0, false));
    assert_eq!(red_property(&host), edited);
}

#[test]
#[ignore = "requires the native SessionProbe strchoice_inspector_domain fixture and built product"]
fn native_inspector_strchoice_presents_edits_reopens_and_exports() {
    use mondrian_core::PropertyValue;
    use mondrian_ui_core::tree::WidgetTreeView;
    use mondrian_ui_core::{AccessibilityRole, KeyCode};
    use mondrian_ui_events::EventRouter;

    const EXTENT: u32 = 32;
    let directory = tempfile::tempdir().unwrap();
    let (mut state, clip_id, effect_id) = native_choice_project(EXTENT);
    state.seek(4).unwrap();

    let bounds = Rect::new(0.0, 0.0, 1472.0, 900.0);
    let picture = |host: &mut AppUiHost| native_choice_picture(host, bounds, effect_id);
    let selected_key = |state: &AppState| {
        let clip = state.active_sequence().unwrap().find_clip(clip_id).unwrap();
        clip.effects
            .iter()
            .find(|effect| effect.id == effect_id)
            .unwrap()
            .properties
            .iter()
            .find(|(_, property)| property.descriptor.display_name == "Mode")
            .unwrap()
            .1
            .static_value()
            .clone()
    };
    let history = |state: &AppState| state.authoring_history().unwrap().diagnostics().undo_entries;

    let mut host = native_choice_host(state, directory.path().join("initial.toml"), bounds);
    let initial = picture(&mut host);
    assert_eq!(
        selected_key(&host.app_state()),
        PropertyValue::Enum("vendor.green".into())
    );
    let revision = history(&host.app_state());
    let dropdown = inspection_control(
        host.active_root(),
        false,
        AccessibilityRole::Menu,
        Some("Initial choice"),
    )
    .expect("real Inspector StrChoice control");
    let pending = PendingUiActions::default();
    let mut router = EventRouter::new(host.active_root().id());
    inspection_focus_by_tab(&mut host, &mut router, dropdown, &pending);
    for key in [KeyCode::Enter, KeyCode::Home, KeyCode::Enter] {
        router.route(
            UiEvent::KeyDown { key, modifiers: Modifiers::none() },
            &mut WidgetTreeView::new(host.active_root_mut()),
            &|action| pending.push(action),
        );
    }
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    let runtime_key = PropertyValue::Enum("vendor.runtime".into());
    assert_eq!(selected_key(&host.app_state()), runtime_key);
    assert_eq!(history(&host.app_state()), revision + 1);
    let edited = picture(&mut host);
    assert!(
        edited[0] > initial[0],
        "actual native Viewer pixels changed"
    );
    assert!(host.app_state.borrow_mut().undo_timeline().unwrap());
    host.mark_dirty();
    host.refresh_if_dirty(bounds);
    assert_eq!(picture(&mut host), initial);
    assert!(host.app_state.borrow_mut().redo_timeline().unwrap());
    host.mark_dirty();
    host.refresh_if_dirty(bounds);
    assert_eq!(picture(&mut host), edited);

    let path = directory.path().join("dynamic-choice.mdp");
    host.app_state.borrow_mut().save_project_file_as(path.clone()).unwrap();
    host.preview_service.shutdown();
    drop(host);
    let mut reopened = AppState::new();
    reopened.open_project_file(path).unwrap();
    assert_eq!(selected_key(&reopened), runtime_key);
    let mut host = native_choice_host(reopened, directory.path().join("reopened.toml"), bounds);
    assert_eq!(picture(&mut host), edited);

    let output = directory.path().join("instance-choice.exrseq");
    let mut state = host.app_state.borrow_mut();
    let request = viewer_frame_export_request(&state, output.clone());
    let job = state.enqueue_timeline_export(request).expect("public export admission");
    let expected = vec![[0.5, 0.25, 0.5, 1.0]; (EXTENT * EXTENT) as usize];
    assert_viewer_export_pixels(&mut state, job, &output, &expected);
}

#[test]
#[ignore = "requires the native SessionProbe choice_instance_inspector_domain fixture and built product"]
fn native_inspector_ordinals_reject_stale_edits_reopen_and_export() {
    use crate::app_ui::inspector_choice::InstanceChoiceSelection;
    use mondrian_core::automation::ParameterValueWrite;
    use mondrian_core::PropertyValue;
    use mondrian_export::preset::TimelineExportRange;
    use mondrian_ui_core::tree::WidgetTreeView;
    use mondrian_ui_core::{AccessibilityRole, KeyCode};
    use mondrian_ui_events::EventRouter;

    const EXTENT: u32 = 32;
    let directory = tempfile::tempdir().unwrap();
    let (mut state, clip_id, effect_id) = native_choice_project(EXTENT);
    let effect = &mut state
        .active_sequence_mut_uncommitted()
        .unwrap()
        .find_clip_mut(clip_id)
        .unwrap()
        .effects[0];
    let mut animate = |label| {
        let path = effect
            .properties
            .iter()
            .find(|(_, property)| property.descriptor.display_name == label)
            .unwrap()
            .0
            .to_owned();
        effect.properties.enable_animation(&path, TimelineTime::ZERO).unwrap();
        effect.properties.property(&path).unwrap().address()
    };
    let driver = animate("Expand ordinal menu");
    let choice = animate("mode");
    let grid = state.active_sequence().unwrap().time_base();
    let time_at =
        |frame| TimelineTime::from_frame_position(FramePosition::new(frame, grid)).unwrap();
    let choice_at = |state: &AppState, frame| {
        state.active_sequence().unwrap().find_clip(clip_id).unwrap().effects[0]
            .properties
            .property_by_address(&choice)
            .unwrap()
            .1
            .evaluate(time_at(frame))
    };
    let history = |state: &AppState| state.authoring_history().unwrap().diagnostics().undo_entries;
    state.seek(1).unwrap();
    assert!(state
        .set_effect_parameter_values(
            clip_id,
            effect_id,
            &[ParameterValueWrite::Value {
                parameter: driver.clone(),
                value: PropertyValue::Bool(true),
            },]
        )
        .unwrap());

    let bounds = Rect::new(0.0, 0.0, 1472.0, 900.0);
    let mut host = native_choice_host(state, directory.path().join("ordinal.toml"), bounds);
    let picture = |host: &mut AppUiHost| native_choice_picture(host, bounds, effect_id);
    let control = |host: &AppUiHost, caption| {
        inspection_control(
            host.active_root(),
            false,
            AccessibilityRole::Menu,
            Some(caption),
        )
        .expect("presented ordinal Inspector control")
    };
    let initial = picture(&mut host);
    let initial_key = PropertyValue::Enum("1".into());
    let runtime_key = PropertyValue::Enum("3".into());
    assert_eq!(choice_at(&host.app_state(), 1), initial_key);
    let dropdown = control(&host, "Initial ordinal");
    let pending = PendingUiActions::default();
    let mut router = EventRouter::new(host.active_root().id());
    inspection_focus_by_tab(&mut host, &mut router, dropdown, &pending);
    for key in [KeyCode::Enter, KeyCode::Home, KeyCode::Enter] {
        router.route(
            UiEvent::KeyDown { key, modifiers: Modifiers::none() },
            &mut WidgetTreeView::new(host.active_root_mut()),
            &|action| pending.push(action),
        );
    }
    let queued = pending.take_all();
    let delayed = queued
        .iter()
        .find(|action| InstanceChoiceSelection::decode(action).is_some())
        .expect("actual widget emitted an instance selection")
        .clone();
    for action in queued {
        pending.push(action);
    }
    let revision = history(&host.app_state());
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert_eq!(choice_at(&host.app_state(), 1), runtime_key);
    assert_eq!(history(&host.app_state()), revision + 1);
    let edited = picture(&mut host);
    assert!(edited[0] > initial[0]);

    {
        let mut state = host.app_state.borrow_mut();
        state.seek(3).unwrap();
        assert!(state
            .set_effect_parameter_values(
                clip_id,
                effect_id,
                &[
                    ParameterValueWrite::Value {
                        parameter: driver,
                        value: PropertyValue::Bool(false)
                    },
                    ParameterValueWrite::Value {
                        parameter: choice.clone(),
                        value: initial_key.clone()
                    },
                ]
            )
            .unwrap());
    }
    host.mark_dirty();
    host.refresh_if_dirty(bounds);
    assert_eq!(picture(&mut host), initial);
    control(&host, "Initial ordinal");
    {
        let state = host.app_state();
        let rows = state
            .processor_feedback
            .presented_parameter_presentation(effect_id, || {
                host.presented_native_effect_frame(effect_id.into())
            })
            .unwrap();
        let menu = rows.iter().find(|row| !row.options.is_empty()).unwrap();
        assert!(!menu.options.iter().any(|option| option.key == "3"));
    }
    let revision = history(&host.app_state());
    pending.push(delayed);
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert_eq!(history(&host.app_state()), revision);
    assert_eq!(choice_at(&host.app_state(), 3), initial_key);

    let path = directory.path().join("instance-ordinal.mdp");
    host.app_state.borrow_mut().save_project_file_as(path.clone()).unwrap();
    host.preview_service.shutdown();
    drop(host);
    let mut reopened = AppState::new();
    reopened.open_project_file(path).unwrap();
    reopened.seek(1).unwrap();
    reopened.select_effect_by_id(clip_id, effect_id).unwrap();
    assert_eq!(choice_at(&reopened, 1), runtime_key);
    assert_eq!(choice_at(&reopened, 3), initial_key);
    let mut host = native_choice_host(reopened, directory.path().join("reopened.toml"), bounds);
    assert_eq!(picture(&mut host), edited);
    let control_id = control(&host, "Runtime ordinal");
    for (frame, caption, expected) in [
        (3, "Initial ordinal", initial),
        (2, "Runtime ordinal", edited),
        (0, "Initial ordinal", initial),
        (1, "Runtime ordinal", edited),
    ] {
        host.app_state.borrow_mut().seek(frame).unwrap();
        host.refresh_preview_state_without_rebuild();
        assert_eq!(picture(&mut host), expected, "frame {frame}");
        assert_eq!(control(&host, caption), control_id);
    }

    let output = directory.path().join("instance-ordinal.exrseq");
    let mut state = host.app_state.borrow_mut();
    let mut request = viewer_frame_export_request(&state, output.clone());
    request.range = TimelineExportRange::WorkArea { start_frame: 1, end_frame_exclusive: 5 };
    let job = state.enqueue_timeline_export(request).expect("public export admission");
    let initial_pixels = vec![[0.25, 0.25, 0.5, 1.0]; (EXTENT * EXTENT) as usize];
    let runtime_pixels = vec![[0.5, 0.25, 0.5, 1.0]; (EXTENT * EXTENT) as usize];
    assert_viewer_export_frames(
        &mut state,
        job,
        &output,
        &[
            &runtime_pixels,
            &runtime_pixels,
            &initial_pixels,
            &initial_pixels,
        ],
    );
}

#[test]
#[ignore = "requires the native SessionProbe strchoice_automated_dependency fixture and built product"]
fn native_strchoice_same_frame_automation_survives_reopen_and_public_export() {
    use mondrian_core::automation::ParameterValueWrite;
    use mondrian_core::PropertyValue;
    use mondrian_export::preset::TimelineExportRange;
    use mondrian_ui_core::AccessibilityRole;

    const EXTENT: u32 = 32;
    let directory = tempfile::tempdir().unwrap();
    let (mut state, clip_id, effect_id) = native_choice_project(EXTENT);
    let clip = state.active_sequence_mut_uncommitted().unwrap().find_clip_mut(clip_id).unwrap();
    let effect = clip.effects.iter_mut().find(|effect| effect.id == effect_id).unwrap();
    let path = |label| {
        effect
            .properties
            .iter()
            .find(|(_, property)| property.descriptor.display_name == label)
            .map(|(path, _)| path.to_owned())
            .expect("fixture parameter")
    };
    let [driver, choice] = [path("Swap Mode"), path("Mode")];
    for path in [&driver, &choice] {
        effect.properties.enable_animation(path, TimelineTime::ZERO).unwrap();
    }
    let driver = effect.properties.property(&driver).unwrap().address();
    let choice = effect.properties.property(&choice).unwrap().address();
    let history = |state: &AppState| state.authoring_history().unwrap().diagnostics().undo_entries;
    let initial_history = history(&state);
    for (frame, swap, key) in [(1, true, "vendor.runtime"), (3, false, "vendor.green")] {
        state.seek(frame).unwrap();
        let writes = [
            ParameterValueWrite::Value {
                parameter: driver.clone(),
                value: PropertyValue::Bool(swap),
            },
            ParameterValueWrite::Value {
                parameter: choice.clone(),
                value: PropertyValue::Enum(key.into()),
            },
        ];
        assert!(state.set_effect_parameter_values(clip_id, effect_id, &writes).unwrap());
    }
    assert_eq!(history(&state), initial_history + 2);

    let path = directory.path().join("dependent-automation.mdp");
    state.seek(1).unwrap();
    state.save_project_file_as(path.clone()).unwrap();
    state.close_project().unwrap();
    let mut reopened = AppState::new();
    reopened.open_project_file(path).unwrap();
    reopened.seek(1).unwrap();
    reopened.select_effect_by_id(clip_id, effect_id).unwrap();
    let bounds = Rect::new(0.0, 0.0, 1472.0, 900.0);
    let mut host = native_choice_host(reopened, directory.path().join("reopened.toml"), bounds);
    let at_runtime = native_choice_picture(&mut host, bounds, effect_id);
    let choice_control = |host: &AppUiHost, caption| {
        inspection_control(
            host.active_root(),
            false,
            AccessibilityRole::Menu,
            Some(caption),
        )
    };
    let dropdown = choice_control(&host, "Runtime option").expect("initial StrChoice control");
    let seek_picture = |host: &mut AppUiHost, frame, caption| {
        host.app_state.borrow_mut().seek(frame).unwrap();
        host.refresh_preview_state_without_rebuild();
        let picture = native_choice_picture(host, bounds, effect_id);
        assert_eq!(
            choice_control(host, caption),
            Some(dropdown),
            "frame {frame}"
        );
        picture
    };
    let initial = seek_picture(&mut host, 0, "Same");
    assert!(
        at_runtime[0] > initial[0],
        "cold reopened frame must select the dynamic key"
    );
    assert_eq!(seek_picture(&mut host, 2, "Runtime option"), at_runtime);
    assert_eq!(seek_picture(&mut host, 3, "Same"), initial);
    assert_eq!(seek_picture(&mut host, 1, "Runtime option"), at_runtime);

    let output = directory.path().join("dependent-automation.exrseq");
    let mut state = host.app_state.borrow_mut();
    let mut request = viewer_frame_export_request(&state, output.clone());
    // Export has its own cold instance at the first animated frame.
    request.range = TimelineExportRange::WorkArea { start_frame: 1, end_frame_exclusive: 5 };
    let job = state.enqueue_timeline_export(request).expect("public export admission");
    let initial_pixels = vec![[0.25, 0.25, 0.5, 1.0]; (EXTENT * EXTENT) as usize];
    let runtime_pixels = vec![[0.5, 0.25, 0.5, 1.0]; (EXTENT * EXTENT) as usize];
    assert_viewer_export_frames(
        &mut state,
        job,
        &output,
        &[
            &runtime_pixels,
            &runtime_pixels,
            &initial_pixels,
            &initial_pixels,
        ],
    );
}

fn viewer_frame_export_request(
    state: &AppState,
    output_path: PathBuf,
) -> crate::app::exporting::TimelineExportRequest {
    use crate::app::exporting::TimelineExportRequest;
    use mondrian_core::{ColorSpace, WorkingColorSpace};
    use mondrian_export::preset::{
        ExportColorTarget, ExportOutputPolicy, ExportPreset, TimelineExportRange,
    };

    let sequence = state.active_sequence().unwrap();
    let context = sequence
        .settings
        .root_program_color_context(state.project_color_environment())
        .unwrap();
    let color_space = match context.working_color_space() {
        WorkingColorSpace::LinearRec709 => ColorSpace::LinearRec709,
        WorkingColorSpace::LinearRec2020 => ColorSpace::LinearRec2020,
        WorkingColorSpace::LinearP3D65 => ColorSpace::LinearP3D65,
        WorkingColorSpace::AcesCg => ColorSpace::AcesCg,
    };
    let mut preset = ExportPreset::open_exr_float_sequence();
    preset.color_target = ExportColorTarget::Colorimetric(color_space);
    let frame = state.current_frame();
    TimelineExportRequest {
        preset,
        sequence_id: Some(sequence.id),
        range: TimelineExportRange::WorkArea { start_frame: frame, end_frame_exclusive: frame + 1 },
        output_path,
        output_policy: ExportOutputPolicy::CreateNew,
        broadcast_qc: None,
        regulatory_pse: None,
        frozen_ancillary: None,
    }
}

fn assert_viewer_export_pixels(
    state: &mut AppState,
    job_id: mondrian_core::JobId,
    output: &std::path::Path,
    working: &[[f32; 4]],
) {
    assert_viewer_export_frames(state, job_id, output, &[working]);
}

fn assert_viewer_export_frames(
    state: &mut AppState,
    job_id: mondrian_core::JobId,
    output: &std::path::Path,
    working_frames: &[&[[f32; 4]]],
) {
    use mondrian_export::queue::{ExportPublicationState, JobStatus};

    let deadline = Instant::now() + Duration::from_secs(30);
    let job = loop {
        state.poll_export_queue();
        let job = state.export_jobs_snapshot().into_iter().find(|job| job.id == job_id).unwrap();
        if job.status.is_terminal() {
            break job;
        }
        assert!(
            Instant::now() < deadline,
            "Viewer EXR did not complete: {job:?}"
        );
        std::thread::sleep(Duration::from_millis(5));
    };
    assert!(matches!(job.status, JobStatus::Completed), "{job:?}");
    assert_eq!(job.publication, ExportPublicationState::Published);
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(output.join("manifest.json")).unwrap()).unwrap();
    let frames = manifest["frames"].as_array().unwrap();
    assert_eq!(frames.len(), working_frames.len());
    for (index, (frame, &working)) in frames.iter().zip(working_frames).enumerate() {
        let file = output.join(frame["file_name"].as_str().unwrap());
        let decoded = exr::prelude::read_all_flat_layers_from_file(file).unwrap();
        assert_eq!(decoded.layer_data.len(), 1);
        let layer = &decoded.layer_data[0];
        assert_eq!(layer.size.width() * layer.size.height(), working.len());
        assert_eq!(layer.channel_data.list.len(), 4);
        for (lane, name) in ["R", "G", "B", "A"].into_iter().enumerate() {
            let channel = layer
                .channel_data
                .list
                .iter()
                .find(|channel| channel.name.to_string() == name)
                .unwrap();
            let exr::image::FlatSamples::F32(samples) = &channel.sample_data else {
                panic!("published {name} must retain Float32");
            };
            assert_eq!(samples.len(), working.len());
            for (exported, pixel) in samples.iter().zip(working) {
                assert_eq!(
                    exported.to_bits(),
                    pixel[lane].to_bits(),
                    "frame {index}, {name}"
                );
            }
        }
    }
}

fn authored_overlay_fixture(
    verify_pixels: bool,
    extent: u32,
) -> (
    AppState,
    mondrian_core::ClipId,
    mondrian_core::EffectId,
    Option<mondrian_core::GalleryStillId>,
) {
    use crate::openfx_adapter::inspect_openfx_binary;
    use crate::openfx_effect::register_selected_openfx_generator;

    let helper =
        PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_PRODUCT_BINARY").expect("built product"));
    let binary = PathBuf::from(
        std::env::var_os("MONDRIAN_OPENFX_VIEWER_OVERLAY_BINARY")
            .expect("native Viewer overlay fixture"),
    );
    let inspection = inspect_openfx_binary(&helper, &binary).expect("inspect the selected module");
    let plugin = &inspection.plugins[0];
    let effect_type = register_selected_openfx_generator(&helper, &inspection, &plugin.identifier)
        .expect("register the native Generator");
    prepare_overlay_fixture(effect_type, verify_pixels, [extent; 2])
}

fn prepare_overlay_fixture(
    effect_type: mondrian_effects::EffectType,
    verify_pixels: bool,
    [width, height]: [u32; 2],
) -> (
    AppState,
    mondrian_core::ClipId,
    mondrian_core::EffectId,
    Option<mondrian_core::GalleryStillId>,
) {
    let geometry = mondrian_effects::EffectProjectGeometry::new(
        width,
        height,
        mondrian_core::SampleAspectRatio::SQUARE,
    )
    .expect("fixture project geometry");
    let effect =
        mondrian_effects::instantiate_effect_node_with_project_geometry(effect_type, geometry)
            .expect("authored native effect");
    let effect_id = effect.id;

    let mut state = workspace_app_state_with_timed_solid();
    let comparison_still = verify_pixels.then(|| native_overlay_test_still(&mut state));
    let sequence = state.active_sequence_mut_uncommitted().unwrap();
    sequence.settings = sequence.settings.clone().with_resolution(width, height);
    let clip = &mut sequence.video_tracks[0].clips[0];
    clip.is_disabled = false;
    let clip_id = clip.id;
    clip.add_effect_node(effect);
    state.seek(4).unwrap();

    (state, clip_id, effect_id, comparison_still)
}

fn native_overlay_test_still(state: &mut AppState) -> mondrian_core::GalleryStillId {
    use image::ImageEncoder;
    use mondrian_core::{GalleryColorStatistics, GalleryRasterColorSpace, GalleryStillRaster};

    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png)
        .write_image(&[255, 32, 16, 255], 1, 1, image::ExtendedColorType::Rgba8)
        .unwrap();
    state
        .dispatch_action(crate::app::ui_actions::gallery_capture_still_action(
            crate::app::product_action::GalleryCaptureStillPayload {
                name: "Overlay comparison".into(),
                presentation_fingerprint: [1; 32],
                raster: GalleryStillRaster {
                    width: 1,
                    height: 1,
                    color_space: GalleryRasterColorSpace::Srgb,
                    png,
                },
                statistics: GalleryColorStatistics {
                    sample_count: 1,
                    low_rgb: [1.0, 0.02, 0.005],
                    median_rgb: [1.0, 0.02, 0.005],
                    high_rgb: [1.0, 0.02, 0.005],
                },
            },
        ))
        .expect("capture the test comparison still");
    state.project_gallery().unwrap().stills[0].id
}

#[test]
fn native_frame_origins_follow_the_accepted_physical_viewer_output() {
    use crate::app::preview_execution::PreviewNativeFrameOrigins;
    use mondrian_effects::{
        EffectFloatProcessorInputRole, EffectFloatProcessorPreparation,
        EffectProcessorExecutionOrigin, EffectProcessorFeedback, EffectProcessorFeedbackBatch,
        EffectProcessorFeedbackReceipt, EffectProcessorFeedbackSnapshot, EffectProcessorRetention,
    };

    let mut state = workspace_app_state_with_timed_solid();
    let clip = &mut state.active_sequence_mut_uncommitted().unwrap().video_tracks[0].clips[0];
    clip.is_disabled = false;
    let effect =
        mondrian_effects::instantiate_effect_node(mondrian_effects::EffectType::Curves).unwrap();
    let effect_id = effect.id;
    let clip_id = clip.id;
    clip.add_effect_node(effect);
    state.seek(4).unwrap();
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        temp_preferences_path("native-frame-presentation"),
    );
    TreeWalker::layout(host.active_root_mut(), Rect::new(0.0, 0.0, 1440.0, 900.0));
    let PreviewGpuFrameState::Ready(frame) = host.gpu_preview_frame_for_current_state() else {
        panic!("expected a current GPU candidate");
    };
    let occurrence = effect_id.into();
    let feedback = EffectProcessorFeedback {
        owner: mondrian_core::EffectProcessorOwnerId::new(),
        origin: EffectProcessorExecutionOrigin::SupervisedChild {
            process_id: 41_u32.try_into().unwrap(),
        },
        snapshot: EffectProcessorFeedbackSnapshot::new(4, 12, 0, None, None, Vec::new()).unwrap(),
    };
    let receipt = EffectProcessorFeedbackReceipt {
        preparation: EffectFloatProcessorPreparation {
            project_geometry: None,
            input_role: EffectFloatProcessorInputRole::SingleImage,
            format: mondrian_effects::EffectValueFormat::new(
                mondrian_effects::EffectWorkingPrecision::Float32,
                mondrian_effects::EffectColorDomain::SceneLinearRgb,
                mondrian_core::ColorFrameAlpha::StraightFloat,
            ),
            occurrence_id: occurrence,
            width: frame.width,
            height: frame.height,
        },
        provider_revision: 1,
        retention: EffectProcessorRetention::Retained,
        frame_output: mondrian_effects::EffectProcessorFrameOutput::Raster,
        feedback,
    };
    let state = host.app_state.borrow();
    let snapshot = state.preview_execution_snapshot(Instant::now());
    let projection = OpenFxViewerLayerProjection::new(
        [frame.width, frame.height],
        [0.5, -0.25, 8.0, 0.25, 0.5, 12.0],
        [frame.width, frame.height],
    )
    .unwrap();
    let other_projection = OpenFxViewerLayerProjection::new(
        [frame.width, frame.height],
        [-0.5, 0.0, 24.0, 0.0, 0.5, 16.0],
        [frame.width, frame.height],
    )
    .unwrap();
    let mut auxiliary = EffectProcessorFeedbackBatch::new();
    auxiliary
        .push(EffectProcessorFeedbackReceipt {
            frame_output: mondrian_effects::EffectProcessorFrameOutput::Diagnostic,
            ..receipt.clone()
        })
        .unwrap();
    let mut origins = PreviewNativeFrameOrigins::new(&snapshot).unwrap();
    origins.observe_layer(other_projection, auxiliary.iter());
    assert!(origins.retain_unique(&auxiliary).is_none());

    let mut evicted = EffectProcessorFeedbackBatch::new();
    evicted
        .push(EffectProcessorFeedbackReceipt {
            retention: EffectProcessorRetention::Evicted,
            ..receipt.clone()
        })
        .unwrap();
    let mut origins = PreviewNativeFrameOrigins::new(&snapshot).unwrap();
    origins.observe_layer(projection, evicted.iter());
    assert!(origins.retain_unique(&evicted).is_none());

    let mut first_layer = EffectProcessorFeedbackBatch::new();
    first_layer.push(receipt.clone()).unwrap();
    let mut origins = PreviewNativeFrameOrigins::new(&snapshot).unwrap();
    origins.observe_layer(projection, first_layer.iter());
    evicted.append(first_layer.clone()).unwrap();
    assert!(origins.retain_unique(&evicted).is_none());

    let other_occurrence = mondrian_core::EffectId::new().into();
    let mut other_receipt = receipt.clone();
    other_receipt.preparation.occurrence_id = other_occurrence;
    let mut other_layer = EffectProcessorFeedbackBatch::new();
    other_layer.push(other_receipt).unwrap();
    let mut origins = PreviewNativeFrameOrigins::new(&snapshot).unwrap();
    origins.observe_layer(projection, first_layer.iter());
    origins.observe_layer(other_projection, other_layer.iter());
    origins.observe_layer(other_projection, auxiliary.iter());
    first_layer.append(other_layer).unwrap();
    first_layer.append(auxiliary).unwrap();

    let origin =
        crate::openfx_host::OpenFxNativeFrameIdentity::from_feedback(&receipt.feedback).unwrap();
    let frame = (*frame).with_native_frame_origins(origins.retain_unique(&first_layer));
    drop(state);
    assert!(host.presented_native_effect_frame(occurrence).is_none());

    let presentation = host.viewer_presentation_geometry(1.0).unwrap().presentation;
    assert!(matches!(
        host.set_external_viewer_frame(&frame, "native-origin-output", presentation),
        FramePresentationDisposition::Presented(_)
    ));
    assert_eq!(host.presented_native_effect_frame(occurrence), Some(origin));
    let theme = mondrian_ui_theme::current_theme();
    host.update_selected_openfx_overlay(&theme, 1.0);
    assert!(host.openfx_overlay_selection.is_none());

    host.app_state.borrow_mut().select_effect_by_id(clip_id, effect_id).unwrap();
    host.update_selected_openfx_overlay(&theme, 1.0);
    let binding = &host.openfx_overlay_selection.as_ref().unwrap().binding;
    assert_eq!(binding.occurrence, occurrence);
    assert_eq!(binding.texture_key, "native-origin-output");

    host.app_state.borrow_mut().clear_selection();
    host.update_selected_openfx_overlay(&theme, 1.0);
    assert!(host.openfx_overlay_selection.is_none());
    assert_eq!(
        host.presented_openfx_layer_projection(occurrence),
        Some(projection)
    );
    assert_eq!(
        host.presented_openfx_layer_projection(other_occurrence),
        Some(other_projection)
    );
    let viewport = mondrian_ui_widgets::ViewerPresentationGeometry {
        canvas_rect: Rect::new(
            -5.0,
            -10.0,
            frame.width as f32 * 2.0,
            frame.height as f32 * 4.0,
        ),
        visible_rect: Rect::new(0.0, 0.0, 9.0, 14.0),
        presentation,
    };
    let layer_point = [8.0, 4.0];
    assert_eq!(
        projection.map_sampled_point(layer_point, viewport),
        Some([17.0, 54.0])
    );
    assert_eq!(
        other_projection.map_sampled_point(layer_point, viewport),
        Some([35.0, 62.0])
    );
    assert!(host
        .presented_native_effect_frame(mondrian_core::EffectId::new().into())
        .is_none());

    let visible = host.window_preview_state.borrow().clone();
    let wrong_texture = ViewerExternalTextureFrame::new_spatial(
        "other-artifact",
        frame.width,
        frame.height,
        presentation,
    )
    .unwrap();
    host.window_preview_state.replace(ViewerPreviewState::Ready(
        ViewerFrameContent::ExternalTexture(wrong_texture),
    ));
    assert!(host.presented_native_effect_frame(occurrence).is_none());
    host.window_preview_state.replace(visible);

    host.app_state.borrow_mut().seek(5).unwrap();
    assert!(host.presented_native_effect_frame(occurrence).is_none());
    assert_eq!(
        host.set_external_viewer_frame(&frame, "late-native-origin-output", presentation),
        FramePresentationDisposition::LostAuthority
    );
    assert!(host.presented_native_effect_frame(occurrence).is_none());
    assert!(
        host.clear_external_viewer_frame_for_artifact(&frame.output_key, "native-origin-output")
    );
    assert!(host.presented_native_effect_frame(occurrence).is_none());
}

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
    host.ui_dirty.set(false);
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
    host.ui_dirty.set(false);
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
        state.play().expect("prime playback");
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
    host.ui_dirty.set(false);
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

    host.ui_dirty.set(false);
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
    host.app_state.borrow_mut().close_project().expect("close created Project");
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
        !host.ui_dirty.get(),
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
        !host.ui_dirty.get(),
        "Preview presentation changes must not request a global model rebuild"
    );
    host.refresh_if_dirty(bounds);

    assert!(!host.preview_dirty.get());
    assert!(!host.ui_dirty.get());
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
        !host.ui_dirty.get(),
        "buffering control sync should not leave a full preview-backed refresh queued"
    );
}

#[test]
fn widget_loading_cannot_block_an_exact_ready_gpu_candidate() {
    let mut state = workspace_app_state_with_timed_solid();
    state.play().expect("start priming");
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        temp_preferences_path("loading-ready-candidate"),
    );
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
    scheduler_clock
        .advance(crate::app::preview_runtime::playback_buffering_stall_timeout_for_test());

    assert!(host.poll_background_tasks(bounds).repaint_required);
    assert!(host.app_state.borrow().is_playing());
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

    pending.push(crate::app::ui_actions::app_shell_recover_project_action(
        crate::app::ui_actions::ProjectRecoverFromAutosavePayload { candidate },
    ));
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
            custom_workspace_layout: None,
            waveform_display: WaveformDisplay::BottomAligned,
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
            custom_workspace_layout: Some(layout.clone()),
            waveform_display: WaveformDisplay::BottomAligned,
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
    TreeWalker::layout(host.active_root_mut(), bounds);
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
    TreeWalker::layout(host.active_root_mut(), bounds);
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
    let theme = current_theme();
    let spacing = &theme.spacing;
    let cut_point = Point::new(
        menu_point.x + spacing.menu_row_padding_x,
        menu_bounds.y
            + menu_bounds.height
            + spacing.menu_popup_gap
            + spacing.menu_popup_padding
            + spacing.menu_item_height * 3.5,
    );
    let copy_point = Point::new(cut_point.x, cut_point.y + spacing.menu_item_height);
    drop(theme);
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

fn inspector_slider(widget: &dyn Widget, in_inspector: bool) -> Option<mondrian_ui_core::WidgetId> {
    let in_inspector = in_inspector || widget.panel_kind() == Some(PanelKind::Inspector);
    if in_inspector
        && widget
            .accessibility()
            .is_some_and(|node| node.role == mondrian_ui_core::AccessibilityRole::Slider)
    {
        return Some(widget.id());
    }
    (0..widget.child_count()).find_map(|index| {
        widget.child(index).and_then(|child| inspector_slider(child, in_inspector))
    })
}

#[test]
fn inspector_slider_capture_survives_author_refresh_until_release() {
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
        let slider_id = inspector_slider(host.active_root(), false).expect("Inspector slider");
        let point = {
            let tree = WidgetTreeView::new(host.active_root_mut());
            let slider = tree.get(slider_id).expect("slider");
            (0..720)
                .step_by(4)
                .find_map(|y| {
                    (0..1280).step_by(4).find_map(|x| {
                        let point = Point::new(x as f32, y as f32);
                        slider.hit_test(point).then_some(point)
                    })
                })
                .expect("visible slider point")
        };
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
        assert_eq!(router.captured(), Some(slider_id));
        let before = host.app_state().active_sequence().expect("Sequence").clone();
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
            WidgetTreeView::new(host.active_root_mut()).get(slider_id).is_some(),
            "author refresh must retain the captured Inspector control"
        );
        let before_move = host.app_state().active_sequence().expect("Sequence").clone();
        assert_eq!(
            router.route(
                UiEvent::MouseMove {
                    position: Point::new(point.x + 24.0, point.y),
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
        assert_eq!(router.captured(), Some(slider_id));
        router.route(
            if lose_focus {
                UiEvent::FocusLost
            } else {
                UiEvent::MouseUp {
                    position: point,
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
            WidgetTreeView::new(host.active_root_mut()).get(slider_id).is_none(),
            "deferred models must refresh after release"
        );
        let completed_drag = host.app_state().active_sequence().expect("drag").clone();
        assert!(host.app_state.borrow_mut().undo_timeline().expect("undo slider gesture"));
        assert!(
            host.app_state()
                .active_sequence()
                .expect("Sequence")
                .author_state_eq_ignoring_revision(&before),
            "one Undo must restore the complete drag, including its first pointer-down edit"
        );
        assert!(host.app_state.borrow_mut().redo_timeline().expect("redo slider gesture"));
        assert!(host
            .app_state()
            .active_sequence()
            .expect("redone")
            .author_state_eq_ignoring_revision(&completed_drag));
    }
}

#[test]
fn inspector_slider_escape_restores_author_history_and_original_redo_through_real_router() {
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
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
    let slider_id = inspector_slider(host.active_root(), false).expect("slider");
    let point = {
        let tree = WidgetTreeView::new(host.active_root_mut());
        let slider = tree.get(slider_id).expect("slider");
        (0..720)
            .step_by(4)
            .find_map(|y| {
                (0..1280).step_by(4).find_map(|x| {
                    let point = Point::new(x as f32, y as f32);
                    slider.hit_test(point).then_some(point)
                })
            })
            .expect("visible slider point")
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
            position: Point::new(point.x + 24.0, point.y),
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
    assert_eq!(router.captured(), Some(slider_id));
    assert_eq!(router.focused(), Some(slider_id));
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
fn undo_during_a_net_zero_slider_drag_restores_previous_command_and_retires_capture() {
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
    let slider_id = inspector_slider(host.active_root(), false).expect("opacity slider");
    let point = {
        let tree = WidgetTreeView::new(host.active_root_mut());
        let slider = tree.get(slider_id).expect("slider");
        (0..720)
            .step_by(4)
            .find_map(|y| {
                (0..1280).step_by(4).find_map(|x| {
                    let point = Point::new(x as f32, y as f32);
                    slider.hit_test(point).then_some(point)
                })
            })
            .expect("visible slider point")
    };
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
    assert!(!host
        .app_state()
        .active_sequence()
        .expect("changed")
        .author_state_eq_ignoring_revision(&baseline));
    router.route(
        UiEvent::MouseMove {
            position: Point::new(10_000.0, point.y),
            modifiers: Modifiers::none(),
        },
        &mut WidgetTreeView::new(host.active_root_mut()),
        &dispatch,
    );
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert!(host
        .app_state()
        .active_sequence()
        .expect("net zero")
        .author_state_eq_ignoring_revision(&baseline));
    assert_eq!(router.captured(), Some(slider_id));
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
    assert!(WidgetTreeView::new(host.active_root_mut()).get(slider_id).is_none());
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
fn invalid_parameter_gesture_discards_captured_slider_and_refuses_late_writes() {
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
        let slider_id = inspector_slider(host.active_root(), false).expect("slider");
        let point = {
            let tree = WidgetTreeView::new(host.active_root_mut());
            let slider = tree.get(slider_id).expect("slider");
            (0..720)
                .step_by(4)
                .find_map(|y| {
                    (0..1280).step_by(4).find_map(|x| {
                        let point = Point::new(x as f32, y as f32);
                        slider.hit_test(point).then_some(point)
                    })
                })
                .expect("visible point")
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
                position: Point::new(point.x + 24.0, point.y),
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
        assert_eq!(router.captured(), Some(slider_id));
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
            WidgetTreeView::new(host.active_root_mut()).get(slider_id).is_none(),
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
            custom_workspace_layout: None,
            waveform_display: WaveformDisplay::BottomAligned,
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

    pending.push(Action::SwitchWorkspace(WorkspacePreset::Export));
    let commands = host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );

    assert_eq!(commands, AppUiShellCommands::default());
    assert_eq!(host.root().workspace_preset(), WorkspacePreset::Export);
    assert_eq!(host.preferences().workspace_preset, WorkspacePreset::Export);
    let loaded = load_app_ui_preferences_from(&path);
    assert_eq!(loaded.workspace_preset, WorkspacePreset::Export);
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
fn host_persists_workspace_changes_from_panel_focus_fallback() {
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
            custom_workspace_layout: None,
            waveform_display: WaveformDisplay::BottomAligned,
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

    pending.push(Action::FocusPanel(PanelKind::Export));
    let commands = host.drain_pending_actions(
        &pending,
        Rect::new(0.0, 0.0, 1280.0, 720.0),
        &NoopPlatformService,
    );

    assert_eq!(commands, AppUiShellCommands::default());
    assert_eq!(host.root().workspace_preset(), WorkspacePreset::Export);
    assert_eq!(host.preferences().workspace_preset, WorkspacePreset::Export);
    assert_eq!(
        load_app_ui_preferences_from(&path).workspace_preset,
        WorkspacePreset::Export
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
    while host.app_state().media_asset_mutation_diagnostics().outstanding > 0 {
        let outcome = host.poll_background_tasks(bounds);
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
        !host.ui_dirty.get(),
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
    let rows = crate::app_ui::menu_bar::default_menu_items()
        .into_iter()
        .find(|(label, _)| *label == "编辑")
        .expect("semantic Edit model")
        .1;
    let index = rows
        .iter()
        .position(|row| {
            matches!(
                &row.command,
                mondrian_ui_widgets::menu::MenuItemCommand::Focused(actual) if *actual == command
            )
        })
        .expect("exact focused edit command row");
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
                && node.name.as_deref() == Some(rows[index].label.as_str())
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
    let theme = current_theme();
    let spacing = &theme.spacing;
    let row_point = Point::new(
        trigger.x + spacing.menu_row_padding_x,
        menu_bounds.y
            + menu_bounds.height
            + spacing.menu_popup_gap
            + spacing.menu_popup_padding
            + spacing.menu_item_height * (index as f32 + 0.5),
    );
    drop(theme);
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

    fn new(field: AudioScalarDragField) -> Self {
        if matches!(field, AudioScalarDragField::Sidechain) {
            return Self::new_sidechain();
        }
        Self::new_mixer(field)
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
        let positions = rack_static_gesture_pointer_positions(&mut self.host, id, bounds);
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
    let mut fixture = AudioScalarDragFixture::new(field);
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
    let mut fixture = AudioScalarDragFixture::new(field);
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
    let mut fixture = AudioScalarDragFixture::new(field);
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
