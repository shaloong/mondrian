//! App UI host state.
//!
//! Window entrypoints own native event loops and rendering surfaces. This host
//! owns the reusable application/UI state bridge: root widget, `AppState`, and
//! refresh policy after widget-dispatched actions.

pub use crate::app::preview_viewer_overlay::{
    OpenFxViewerCanonicalProjection, OpenFxViewerLayerProjection,
};
use crate::app::AppMessage;
use std::cell::{Cell, Ref, RefCell};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(test)]
use mondrian_core::ProjectId;
use mondrian_editor_state::state::{PanelKind, WorkspacePreset};
use mondrian_platform::PlatformService;
use mondrian_renderer::GpuNativeDecodedFrameImportSupport;
use mondrian_ui_core::types::{Point, Rect};
use mondrian_ui_core::{TreeWalker, Widget};
use mondrian_ui_theme::{set_theme_preset, ThemePreset};
use mondrian_ui_widgets::ViewerFrameContent;

use crate::app::execution_resource_coordination::{
    apply_preview_viewer_gpu_resource_decision, ExecutionDomainDemand,
    ExternalExecutionResourceDemand, PreviewViewerGpuResourceOwner,
};
use crate::app::native_audio_plugin::{NativeAudioPluginFormat, NativeAudioPluginSelection};
use crate::app::native_video_import::resolve_playback_hardware_decode_admission;
use crate::app::playback_preview::{
    observe_playback_video_preroll as observe_preview_preroll,
    observe_playback_video_preroll_with_successor, observe_stopped_preroll_successor,
    pump_playback_preview, PlaybackPreviewPumpOutcome,
};
use crate::app::preview_execution::{
    PreviewGpuFrame, PreviewGpuFrameState, PreviewGpuHeterogeneousExecution, PreviewOutputKey,
};
use crate::app::preview_runtime::PreviewRuntimeShutdownEvidence;
use crate::app::preview_runtime::{
    PreviewColorRejection, PreviewPresentationCandidate, PreviewPresentationCarrier,
    PreviewPresentationState, PreviewVisualGpuCompletionDisposition,
};
use crate::app::preview_work_notification::PreviewWorkWatch;
use crate::app::product_action::{AudioProductAction, ProductAction, ProjectProductAction};
use crate::app::ui_actions::{
    AssetsOpenFolderPayload, PreferencesAudioOutputDevicePayload,
    PreferencesDisplayManagementPayload, PreferencesLocalePayload, PreferencesShortcutPayload,
    PreferencesShortcutReboundPayload, PreferencesThemePayload, PreferencesViewerBackgroundPayload,
    PreferencesWaveformDisplayPayload, ScopesSettingsPayload, APP_SHELL_ASSET_BROWSER_OPEN_FOLDER,
    APP_SHELL_CANCEL_NEW_PROJECT_DIALOG, APP_SHELL_CLOSE_MODAL,
    APP_SHELL_CONFIRM_NEW_PROJECT_DIALOG, APP_SHELL_CONFIRM_RECOVERY_DIALOG,
    APP_SHELL_GALLERY_CAPTURE_CURRENT, APP_SHELL_INSPECTOR_SCALE_LINK_CHANGED, APP_SHELL_NAMESPACE,
    APP_SHELL_NEW_PROJECT_DIALOG, APP_SHELL_NEW_PROJECT_DRAFT_CHANGED,
    APP_SHELL_OPEN_PROJECT_DIALOG, APP_SHELL_OPEN_RECENT_PROJECT, APP_SHELL_PENDING_CLOSE_CANCEL,
    APP_SHELL_PENDING_CLOSE_DISCARD, APP_SHELL_PENDING_CLOSE_SAVE_CONTINUE,
    APP_SHELL_PREFERENCES_AUDIO_OUTPUT_DEVICE_CHANGED,
    APP_SHELL_PREFERENCES_AUDIO_OUTPUT_LAYOUT_CHANGED,
    APP_SHELL_PREFERENCES_DISPLAY_MANAGEMENT_CHANGED, APP_SHELL_PREFERENCES_LOCALE_CHANGED,
    APP_SHELL_PREFERENCES_REFRESH_AUDIO_OUTPUT_DEVICES, APP_SHELL_PREFERENCES_SHORTCUT_DISABLED,
    APP_SHELL_PREFERENCES_SHORTCUT_REBOUND, APP_SHELL_PREFERENCES_SHORTCUT_RESET,
    APP_SHELL_PREFERENCES_THEME_CHANGED, APP_SHELL_PREFERENCES_VIEWER_BACKGROUND_CHANGED,
    APP_SHELL_PREFERENCES_WAVEFORM_DISPLAY_CHANGED, APP_SHELL_QUIT, APP_SHELL_RECOVERY_DIALOG,
    APP_SHELL_SCOPES_SETTINGS_CHANGED, APP_SHELL_WINDOW_DRAG, APP_SHELL_WINDOW_MINIMIZE,
    APP_SHELL_WINDOW_TOGGLE_MAXIMIZE,
};
use crate::app::waveform_service::AudioWaveformService;
use crate::app::waveform_service::AudioWaveformShutdownEvidence;
use crate::app::{
    discover_crash_recovery_candidates, AppState, CrashRecoveryCandidate,
    FramePresentationDisposition, FramePresentationPreflight, FramePresentationPublication,
    ProjectClosePoll,
};
use crate::app_ui::action_availability::app_state_action_enabled;
mod inspector_parameter_edits;
mod openfx;
#[path = "host/parametric_backgrounds.rs"]
mod parametric_backgrounds;
use crate::app_ui::action_queue::PendingUiActions;
use crate::app_ui::asset_thumbnails::AssetThumbnailAdapter;
use crate::app_ui::audio_device_catalog::AudioOutputDeviceCatalogAdapter;
use crate::app_ui::localization::Localizer;
use crate::app_ui::panels::{
    LayerCurveChannel, ViewerPreviewSource, ViewerPreviewState, SELECT_LAYER_CURVE_CHANNEL,
};
use crate::app_ui::pending_close_dialog::PendingCloseDialogAction;
use crate::app_ui::playback_feedback::ViewerPlaybackFeedback;
use crate::app_ui::preferences_store::{
    app_ui_preferences_path, load_app_ui_preferences_from, persist_app_ui_preferences_to,
    AppUiPreferences,
};
use crate::app_ui::preview::{viewer_frame_content, WindowPreviewAdapter, WindowPreviewSnapshot};
use crate::app_ui::shell::{try_resolve_app_shell_action, AppUiAppRoot};
use crate::app_ui::shortcuts::{
    default_shortcuts, is_known_shortcut_id, AppUiShortcutBinding, AppUiShortcutKey,
    AppUiShortcutOverride,
};
use crate::app_ui::startup::{AppUiStartupScreen, StartupRecentProject, StartupRecoveryProject};
use mondrian_editor_state::Action;

const WAVEFORM_PRODUCT_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(750);
#[cfg(all(feature = "validation", test))]
const VALIDATION_UI_SERVICE_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

#[path = "host/startup.rs"]
mod startup;

#[cfg(all(test, windows))]
#[path = "host/openfx_catalog_shutdown_qualification.rs"]
mod openfx_catalog_shutdown_qualification;
pub use crate::app_ui::audio_device_catalog::{
    AudioDeviceCatalogShutdownEvidence, AudioDeviceCatalogStartupState,
};
#[cfg(feature = "validation")]
pub use startup::{
    qualify_app_ui_host_startup_ownership, AppUiHostStartupQualificationCase,
    AppUiHostStartupQualificationError, AppUiHostStartupQualificationReport,
};
pub use startup::{
    AppUiHostStartupCatalogShutdown, AppUiHostStartupClosed, AppUiHostStartupDiagnostic,
    AppUiHostStartupFailure, AppUiHostStartupFailureKind, AppUiHostStartupPreviewShutdown,
    AppUiHostStartupShutdownEvidence, AppUiHostStartupStage, AppUiHostStartupWaveformShutdown,
};
/// Window-host commands produced while draining app UI actions.
///
/// These are native shell side effects, not editor-state mutations. Entrypoints
/// apply them after the widget tree and `AppState` borrows have ended.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct AppUiShellCommands {
    /// The native window should request application exit.
    pub quit: bool,
    /// The native window should toggle fullscreen mode.
    pub toggle_fullscreen: bool,
    /// The native window should minimize.
    pub minimize: bool,
    /// The native window should toggle maximized state.
    pub toggle_maximize: bool,
    /// The native window should begin an OS-level drag move.
    pub begin_window_drag: bool,
}

/// Product shell mode owned by the app UI host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppUiMode {
    /// Startup surface shown before a project is opened.
    Startup,
    /// Main editing workspace.
    Workspace,
}

/// Typed result of one bounded background-task pump.
///
/// Repaint authority is intentionally independent from the scheduling hint
/// that another bounded drain turn is required.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AppUiBackgroundTaskPollOutcome {
    /// Visible, transport, or full model state changed.
    pub(crate) repaint_required: bool,
    /// A bounded completion source still has immediately drainable work.
    pub(crate) needs_follow_up_poll: bool,
    /// The guarded asynchronous Project close completed a pending app quit.
    pub(crate) quit_requested: bool,
}

impl AppUiBackgroundTaskPollOutcome {
    const fn from_changes(full_model_changed: bool, preview: PlaybackPreviewPumpOutcome) -> Self {
        // The existing execution turn retries candidates before waiting. A
        // retry hint alone does not change the currently published picture.
        Self {
            repaint_required: full_model_changed
                || preview.visible_change
                || preview.transport_change,
            needs_follow_up_poll: preview.needs_follow_up_poll,
            quit_requested: false,
        }
    }
}

/// A deferred rebuild still belongs to the host, but cannot advance by
/// repainting the same captured widgets. A new invalidation reopens it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ModelRefresh {
    Clean,
    Requested,
    Deferred,
    Forced,
}

/// Product-facing app UI session state.
pub struct AppUiHost {
    startup: AppUiStartupScreen,
    root: AppUiAppRoot,
    preferences: AppUiPreferences,
    preferences_path: PathBuf,
    recovery_candidates: Vec<CrashRecoveryCandidate>,
    asset_thumbnails: AssetThumbnailAdapter,
    audio_device_catalog: AudioOutputDeviceCatalogAdapter,
    resource_inspector: Option<crate::resource_inspection::PathInspectionService>,
    clap_port_preset_query: Option<super::clap_port_preset_dialog::PresetQuery>,
    waveform_service: Arc<AudioWaveformService>,
    // Retain the same heap owner used during partial startup; publishing Host
    // must not move the large Preview composition root back onto the UI stack.
    preview_service: Box<WindowPreviewAdapter>,
    // Declaration order is destruction order. The unique App must outlive all
    // Window execution-service owners even on an ordinary unwind.
    app_state: RefCell<AppState>,
    window_preview_state: RefCell<ViewerPreviewState>,
    openfx_overlay_selection: Option<SelectedOpenFxOverlay>,
    parametric_backgrounds: parametric_backgrounds::ParametricBackgrounds,
    live_openfx_edit: Option<LiveOpenFxEdit>,
    pending_openfx_state_command: Option<PendingOpenFxStateCommand>,
    playback_feedback: ViewerPlaybackFeedback,
    /// Exact demand and wall observation that crossed a running frame boundary.
    last_playback_frame_advance: Cell<Option<(mondrian_playback::FrameDemandIdentity, Instant)>>,
    mode: AppUiMode,
    system_theme_preset: ThemePreset,
    model_refresh: Cell<ModelRefresh>,
    preview_dirty: Cell<bool>,
    pending_close_action: Option<PendingCloseAction>,
    /// Guarded close/quit intent whose Project persistence barrier is still
    /// progressing outside the UI thread.
    quiescing_close_action: Option<PendingCloseAction>,
    /// One command waiting for an exact CPU Viewer result before authoring a still.
    pending_gallery_capture_name: RefCell<Option<String>>,
}

fn openfx_live_edit_error(reason: &str) -> mondrian_core::MondrianError {
    mondrian_core::MondrianError::WorkflowStepFailed {
        step_id: "openfx_live_viewer_edit".into(),
        reason: reason.into(),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LiveOpenFxEditOwner {
    Pointer,
    Keyboard(std::num::NonZeroU64),
}

#[derive(Default)]
pub(super) struct OpenFxPointerOutcome {
    pub replay: Vec<mondrian_ui_core::types::UiEvent>,
    pub repaint: bool,
    pub authored: bool,
    pub interrupted: bool,
}

struct LiveOpenFxEdit {
    id: mondrian_core::AuthoringGestureId,
    owner: LiveOpenFxEditOwner,
    target: super::openfx_pointer::ViewerParameterEditTarget,
    awaiting_frame: Option<Instant>,
}

fn openfx_state_command_error(reason: &str) -> mondrian_core::MondrianError {
    mondrian_core::MondrianError::WorkflowStepFailed {
        step_id: "openfx_persistence_sync".into(),
        reason: reason.into(),
    }
}

fn openfx_persistence_copy_target(state: &AppState, owner: mondrian_core::ClipId) -> bool {
    matches!(state.selected_clips(), [clip] if clip.clip_id == owner)
        && !state.has_selected_animation_keyframes_for_clip(owner)
}

enum OpenFxStateCommand {
    Save,
    SaveAs(crate::app::ConfirmedProjectSaveAs),
    Copy,
    PressButton,
}

struct OpenFxParameterCommit {
    changed: bool,
    resources_resolved: bool,
}

fn resolve_openfx_resources(
    state: &AppState,
    writes: &mut [mondrian_core::automation::ParameterValueWrite],
) -> mondrian_core::Result<bool> {
    let mut changed = false;
    for write in writes {
        if let std::borrow::Cow::Owned(resolved) = state.resolve_resource_parameter_write(write)? {
            *write = resolved;
            changed = true;
        }
    }
    Ok(changed)
}

struct PendingOpenFxStateCommand {
    command: OpenFxStateCommand,
    author: OpenFxStateAuthor,
    frame: crate::app::preview_viewer_overlay::PresentedOpenFxFrame,
    deadline: Instant,
    reply: crate::app::preview_viewer_overlay::PrivateStateReply,
}

enum OpenFxStateAuthor {
    Clip(super::openfx_pointer::ViewerParameterEditTarget),
    Transition(OpenFxTransitionAuthor),
}

impl OpenFxStateAuthor {
    fn occurrence(&self) -> mondrian_effects::EffectProcessorOccurrenceId {
        match self {
            Self::Clip(author) => author.view.effect_id().into(),
            Self::Transition(author) => author.transition.into(),
        }
    }
}

struct OpenFxTransitionAuthor {
    session: mondrian_editor_state::AuthoringSessionId,
    generation: u64,
    sequence: mondrian_core::SequenceId,
    transition: mondrian_core::VideoTransitionId,
    time: mondrian_core::TimelineTime,
}

impl OpenFxTransitionAuthor {
    fn is_current(&self, state: &AppState) -> mondrian_core::Result<bool> {
        Ok(!state.project_lifecycle_blocks_actions()
            && state.authoring_session_id() == Some(self.session)
            && state.project_author_generation() == self.generation
            && state.active_sequence_id() == Some(self.sequence)
            && state.video_transition_edit_available(self.transition)
            && state.current_timeline_time()? == Some(self.time))
    }
}

enum OpenFxButtonOwner {
    Clip(crate::app::product_action::VisualEffectTargetPayload),
    Transition(mondrian_core::VideoTransitionId),
}

struct SelectedOpenFxOverlay {
    binding: crate::app::preview_viewer_overlay::ViewerOverlayBinding,
    projection: Option<crate::app::preview_viewer_overlay::OpenFxViewerCanonicalProjection>,
    persistent_revision: u64,
    raster: Option<super::openfx_overlay_paint::OverlayTextureUpload>,
}

fn window_preview_state_retains_external_gpu(state: &ViewerPreviewState) -> bool {
    matches!(
        state,
        ViewerPreviewState::Ready(mondrian_ui_widgets::ViewerFrameContent::ExternalTexture(_))
            | ViewerPreviewState::Stale(mondrian_ui_widgets::ViewerFrameContent::ExternalTexture(
                _
            ))
    )
}

fn window_preview_state_external_texture_key(state: &ViewerPreviewState) -> Option<&str> {
    match state {
        ViewerPreviewState::Ready(mondrian_ui_widgets::ViewerFrameContent::ExternalTexture(
            frame,
        ))
        | ViewerPreviewState::Stale(mondrian_ui_widgets::ViewerFrameContent::ExternalTexture(
            frame,
        )) => Some(frame.key.as_str()),
        ViewerPreviewState::Ready(_)
        | ViewerPreviewState::Stale(_)
        | ViewerPreviewState::Transparent
        | ViewerPreviewState::StaleTransparent
        | ViewerPreviewState::Loading
        | ViewerPreviewState::Unavailable(_) => None,
    }
}

fn panic_after_failed_startup(failure: Box<AppUiHostStartupFailure>) -> ! {
    let diagnostic = failure.diagnostic().clone();
    let closed = failure.shutdown_until(Instant::now() + WAVEFORM_PRODUCT_SHUTDOWN_TIMEOUT);
    panic!(
        "{diagnostic}; cleanup_all_created_resources_released={}; cleanup={:?}",
        closed.shutdown.all_created_resources_released(),
        closed.shutdown
    )
}

impl AppUiHost {
    /// Create a host from an initial application state snapshot.
    pub fn new(app_state: AppState) -> Self {
        match Self::try_new(app_state) {
            Ok(host) => host,
            Err(failure) => panic_after_failed_startup(failure),
        }
    }

    /// Create a host from explicit preferences and path.
    #[cfg(test)]
    pub(crate) fn new_with_preferences_path(
        app_state: AppState,
        preferences: AppUiPreferences,
        preferences_path: PathBuf,
    ) -> Self {
        match Self::try_new_with_preferences_path(app_state, preferences, preferences_path) {
            Ok(host) => host,
            Err(failure) => panic_after_failed_startup(failure),
        }
    }

    /// Immutable access to the root widget.
    pub fn root(&self) -> &AppUiAppRoot {
        &self.root
    }

    /// Mutable access to the root widget for event routing and layout.
    pub fn root_mut(&mut self) -> &mut AppUiAppRoot {
        &mut self.root
    }

    /// Current visible product mode.
    pub fn mode(&self) -> AppUiMode {
        self.mode
    }

    /// Immutable access to the widget currently visible in the native window.
    pub fn active_root(&self) -> &dyn Widget {
        match self.mode {
            AppUiMode::Startup => &self.startup,
            AppUiMode::Workspace => &self.root,
        }
    }

    /// Mutable access to the widget currently visible in the native window.
    pub fn active_root_mut(&mut self) -> &mut dyn Widget {
        match self.mode {
            AppUiMode::Startup => &mut self.startup,
            AppUiMode::Workspace => &mut self.root,
        }
    }

    /// Resolve the currently laid-out Viewer spatial presentation contract.
    pub(crate) fn viewer_presentation_geometry(
        &self,
        pixels_per_point: f32,
    ) -> Option<mondrian_ui_widgets::ViewerPresentationGeometry> {
        crate::app_ui::shell::viewer_presentation_geometry(self.active_root(), pixels_per_point)
    }

    /// Whether a demand-driven panel is the active visible workspace tab.
    pub(crate) fn is_panel_active(&self, panel: PanelKind) -> bool {
        self.mode == AppUiMode::Workspace && self.root.is_panel_active(panel)
    }

    fn synchronize_preview_raster_requirement(&self) {
        use crate::app::preview_quality::PreviewRasterRequirement;
        let requirement = if self.is_panel_active(PanelKind::Scopes)
            || self.video_scopes_settings().monitoring.is_active()
        {
            PreviewRasterRequirement::CanonicalProgram
        } else {
            PreviewRasterRequirement::Viewer
        };
        if self.preview_service.set_raster_requirement(requirement) {
            self.preview_dirty.set(true);
        }
    }

    /// Read-only access to the current app state.
    pub fn app_state(&self) -> Ref<'_, AppState> {
        self.app_state.borrow()
    }

    /// Temporarily lend the exact validation App owner to a phase-local pump.
    #[cfg(any(test, feature = "validation"))]
    pub(crate) fn with_validation_app_state_mut<T>(
        &self,
        operation: impl FnOnce(&mut AppState) -> T,
    ) -> T {
        let mut state = self.app_state.borrow_mut();
        operation(&mut state)
    }

    /// Close UI-only execution services and return the exact App owner used by
    /// one Window session.
    ///
    /// A validation Adapter may resume the returned state while the product
    /// entrypoint consumes it after the typed UI shutdown receipt is recorded.
    pub(crate) fn into_app_state_until(
        mut self,
        deadline: Instant,
    ) -> (AppState, AppUiServiceShutdownEvidence) {
        self.preview_service.begin_endurance_shutdown();
        self.begin_auxiliary_services_shutdown();
        let preview = self.preview_service.shutdown_until(deadline);
        let auxiliary = close_auxiliary_services_until(
            &self.waveform_service,
            &self.asset_thumbnails,
            &mut self.audio_device_catalog,
            self.clap_port_preset_query.as_mut(),
            self.app_state.get_mut(),
            deadline,
        );
        (
            self.app_state.into_inner(),
            AppUiServiceShutdownEvidence { preview, auxiliary },
        )
    }

    /// Get the Project engine and machine-local Viewer display policy.
    pub(crate) fn resolved_display_color_management(
        &self,
    ) -> (
        mondrian_core::ColorEngine,
        mondrian_core::color_models::DisplayManagementPolicy,
    ) {
        let state = self.app_state.borrow();
        let engine = state.project_color_environment().engine().clone();
        (engine, state.viewer_display_management().clone())
    }

    /// Current Program Output target that the machine-local monitor policy adapts.
    pub(crate) fn active_program_output_color_space(&self) -> mondrian_core::ColorSpace {
        let state = self.app_state.borrow();
        state
            .active_sequence()
            .map(|sequence| sequence.settings.color.program_output.color_space)
            .unwrap_or(state.new_sequence_defaults().color.program_output.color_space)
    }

    /// Resolve the active Sequence's production Program color contract.
    pub(crate) fn active_program_color_context(
        &self,
    ) -> Result<
        mondrian_timeline::sequence::ProgramColorContext,
        mondrian_timeline::sequence::ProgramColorContextError,
    > {
        let state = self.app_state.borrow();
        let settings = state
            .active_sequence()
            .map(|sequence| &sequence.settings)
            .unwrap_or_else(|| state.new_sequence_defaults());
        settings.root_program_color_context(state.project_color_environment())
    }

    /// Build a GPU-output preview candidate for the current app state.
    pub(crate) fn gpu_preview_frame_for_current_state(&self) -> PreviewGpuFrameState {
        self.sync_native_visual_gui_presence();
        self.synchronize_preview_raster_requirement();
        let state = self.app_state.borrow();
        let request = state.preview_frame_execution_request(std::time::Instant::now());
        self.preview_service.gpu_preview_frame(request.with_advancing_window_clock())
    }

    /// Bind an exact CPU-complete speculative candidate to the current Frame
    /// Demand without repeating its Timeline/media/effect preparation.
    pub(crate) fn bind_staged_gpu_frame_for_current(
        &self,
        frame: Box<PreviewGpuFrame>,
    ) -> Option<Box<PreviewGpuFrame>> {
        self.synchronize_preview_raster_requirement();
        let state = self.app_state.borrow();
        let snapshot = state.preview_execution_snapshot(std::time::Instant::now());
        self.preview_service.bind_staged_gpu_frame_for_current(frame, &snapshot)
    }

    /// Build ticketless immediate-successor work from the same Preview Runtime.
    pub(crate) fn gpu_preview_successor_for_current_state(&self) -> PreviewGpuFrameState {
        self.synchronize_preview_raster_requirement();
        let state = self.app_state.borrow();
        state
            .preview_successor_execution_request(std::time::Instant::now())
            .map_or(PreviewGpuFrameState::Loading, |request| {
                self.preview_service.gpu_preview_frame(request.with_advancing_window_clock())
            })
    }

    /// Query the current Window pacing hint without taking a presentation ticket.
    pub(super) fn preferred_cpu_lookahead(&self) -> Option<usize> {
        let state = self.app_state.borrow();
        let snapshot = state.preview_execution_snapshot(std::time::Instant::now());
        self.preview_service.window_cpu_lookahead(&snapshot).map(|hint| hint.offset())
    }

    pub(super) fn can_stage_completed_successor(&self) -> bool {
        let state = self.app_state.borrow();
        let snapshot = state.preview_execution_snapshot(std::time::Instant::now());
        self.preview_service.can_stage_completed_successor(&snapshot)
    }

    /// Build bounded ticketless CPU lookahead without touching the immediate
    /// successor publication slot.
    pub(crate) fn gpu_preview_lookahead_for_current_state(
        &self,
        offset: usize,
    ) -> PreviewGpuFrameState {
        self.synchronize_preview_raster_requirement();
        let state = self.app_state.borrow();
        state
            .preview_lookahead_execution_request(std::time::Instant::now(), offset)
            .map_or(PreviewGpuFrameState::Loading, |request| {
                self.preview_service.gpu_preview_frame(request)
            })
    }

    /// Exact intent of a bounded future playback frame.
    pub(crate) fn viewer_gpu_lookahead_intent(
        &self,
        offset: usize,
    ) -> Option<crate::app::preview_execution::PreviewPlaybackIntent> {
        let state = self.app_state.borrow();
        state
            .preview_lookahead_execution_request(std::time::Instant::now(), offset)
            .map(|request| request.snapshot().transport().playback_intent())
    }

    /// Exact immediate-successor intent for staged-candidate validation.
    pub(crate) fn viewer_gpu_successor_intent(
        &self,
    ) -> Option<crate::app::preview_execution::PreviewPlaybackIntent> {
        let state = self.app_state.borrow();
        state
            .preview_successor_execution_request(std::time::Instant::now())
            .map(|request| request.snapshot().transport().playback_intent())
    }

    /// Exact current playback intent for CPU-staging lookup.
    pub(crate) fn viewer_gpu_current_intent(
        &self,
    ) -> crate::app::preview_execution::PreviewPlaybackIntent {
        self.app_state
            .borrow()
            .preview_execution_snapshot(std::time::Instant::now())
            .transport()
            .playback_intent()
    }

    /// Retain a completed successor without publishing it to the Viewer widget.
    pub(crate) fn register_prepared_viewer_gpu_successor(
        &self,
        frame: &PreviewGpuFrame,
        output: mondrian_ui_widgets::ViewerExternalTextureFrame,
    ) {
        debug_assert!(frame.is_successor_preparation());
        self.preview_service.register_prepared_gpu_successor(
            frame.playback_intent(),
            frame.output_key.clone(),
            output,
        );
    }

    /// Complete output identity currently proved by Preview semantics.
    pub(crate) fn exact_current_viewer_gpu_output_key(
        &self,
    ) -> Option<crate::app::preview_execution::PreviewOutputKey> {
        self.preview_service.registered_exact_current_gpu_output_key()
    }

    /// Prepared GPU output identity still relevant to the current or exact
    /// immediate-successor transport intent.
    pub(crate) fn exact_prepared_viewer_gpu_output_key(
        &self,
    ) -> Option<crate::app::preview_execution::PreviewOutputKey> {
        let state = self.app_state.borrow();
        let sampled_at = Instant::now();
        let intent = state.preview_execution_snapshot(sampled_at).transport().playback_intent();
        let immediate_successor_intent = state
            .preview_successor_execution_request(sampled_at)
            .map(|request| request.snapshot().transport().playback_intent());
        self.preview_service
            .registered_relevant_prepared_gpu_output_key(intent, immediate_successor_intent)
    }

    /// Clone the UI-independent watch for pollable Preview worker results.
    pub(crate) fn preview_work_watch(&self) -> PreviewWorkWatch {
        self.preview_service.work_watch()
    }

    /// Synchronize the current display output snapshot into preview scheduling.
    pub(crate) fn set_display_output_snapshot(
        &mut self,
        snapshot: Option<&mondrian_core::display_contract::DisplayOutputSnapshot>,
    ) {
        self.preview_service.set_display_output_snapshot(snapshot);
        self.root.set_display_output_snapshot(snapshot.cloned());
    }

    pub(crate) fn set_effect_frontier_device(
        &self,
        device: Option<mondrian_renderer::NativeEffectFrontier>,
    ) {
        self.preview_service.set_effect_frontier_device(device);
    }

    /// Synchronize renderer native video import readiness into preview decode admission.
    pub(crate) fn set_native_decoded_frame_import_support(
        &self,
        mut support: GpuNativeDecodedFrameImportSupport,
        decoder_device_root: Option<mondrian_media::RendererHwAccelDeviceContext>,
    ) {
        let admission = resolve_playback_hardware_decode_admission(&support);
        if let Err(error) = self
            .preview_service
            .set_renderer_hardware_decode_admission(admission, decoder_device_root)
        {
            tracing::error!(%error, "renderer hardware-decode generation was rejected");
            support = GpuNativeDecodedFrameImportSupport::unavailable_with_reason(
                support
                    .renderer_backend_label
                    .clone()
                    .unwrap_or_else(|| "renderer native import".to_owned()),
                error.to_string(),
            );
            let fallback = resolve_playback_hardware_decode_admission(&support);
            if let Err(fallback_error) =
                self.preview_service.set_renderer_hardware_decode_admission(fallback, None)
            {
                tracing::error!(%fallback_error, "fallback hardware-decode generation was rejected");
            }
        }
    }

    /// Request the UI-independent bounded CPU Viewer execution path after a
    /// concrete Window GPU failure.
    pub(crate) fn request_viewer_cpu_fallback(&self, reason: impl Into<String>) {
        self.preview_service.request_viewer_cpu_fallback(reason);
        self.mark_window_preview_pending();
        self.preview_dirty.set(true);
    }

    /// Return to GPU Viewer execution after a replacement device generation
    /// has published its native-import capabilities.
    pub(crate) fn clear_viewer_cpu_fallback(&self) {
        self.preview_service.clear_viewer_cpu_fallback();
    }

    /// Apply the latest immutable Preview Viewer projection to its GPU owner.
    ///
    /// The low-frequency Host resource-policy Seam already applies the complete
    /// Preview decision to `preview_service`. This per-frame Seam must not
    /// reconfigure Preview scheduling or caches.
    pub(crate) fn apply_preview_execution_resource_decision(
        &self,
        runtime: &mut impl PreviewViewerGpuResourceOwner,
    ) {
        let decision = self.app_state.borrow().execution_resource_decision();
        apply_preview_viewer_gpu_resource_decision(runtime, &decision.preview.viewer_gpu);
    }

    /// Publish immutable capacity from the exact Window Viewer GPU generation
    /// through the App's single execution-resource authority.
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    pub(crate) fn observe_viewer_gpu_device_local_bytes(&self, device_local_bytes: Option<u64>) {
        self.app_state
            .borrow()
            .observe_viewer_gpu_device_local_bytes(device_local_bytes);
    }

    /// Bind a replacement Window to a fresh still ticket after retiring its old carrier.
    pub(crate) fn renew_still_frame_demand_after_output_retirement(
        &self,
    ) -> Result<(), mondrian_playback::PlaybackError> {
        if self
            .app_state
            .borrow_mut()
            .renew_still_frame_demand_after_output_retirement()?
            .is_some()
        {
            self.mark_window_preview_pending();
            self.preview_dirty.set(true);
        }
        Ok(())
    }

    /// Select current presentation or ticketless successor preparation.
    pub(crate) fn viewer_gpu_preparation(
        &self,
        observed_at: Instant,
    ) -> Option<ViewerGpuPreparation> {
        let current_pending =
            self.app_state.borrow().pending_playback_frame_demand_identity().is_some();
        if current_pending
            && (self
                .prepared_current_window_preview(PreviewPresentationCarrier::ExternalGpu)
                .is_some_and(|(_, _, artifact_was_visible)| artifact_was_visible)
                || self.preflight_pending_viewer_gpu_presentation(observed_at))
        {
            // A continuously visible artifact reaches physical validation
            // before expiry. All other current work goes through preflight.
            return Some(ViewerGpuPreparation::Current);
        }
        {
            // Preflight can consume the late current demand. Read the
            // successor's authority now instead of waiting for another wake.
            let state = self.app_state.borrow();
            if state.pending_playback_frame_demand_identity().is_none()
                && state.preview_successor_execution_request(observed_at).is_some()
            {
                return Some(ViewerGpuPreparation::Successor);
            }
        }
        (!current_pending && self.preflight_pending_viewer_gpu_presentation(observed_at))
            .then_some(ViewerGpuPreparation::Current)
    }

    /// Consume an already-expired current demand before the Window builds a
    /// Viewer candidate.
    pub(crate) fn preflight_pending_viewer_gpu_presentation(&self, observed_at: Instant) -> bool {
        let preflight =
            self.app_state.borrow_mut().preflight_pending_frame_presentation(observed_at);
        match preflight {
            // No candidate has been built or published at this admission seam.
            // A consumed demand blocks new work without invalidating the
            // retained picture or scheduling another identical preparation.
            FramePresentationPreflight::LostAuthority => false,
            other => self.finish_window_presentation_preflight(other),
        }
    }

    /// Recheck the exact ticket carried by a built candidate immediately
    /// before the Window records GPU commands.
    pub(crate) fn preflight_viewer_gpu_presentation(
        &self,
        ticket: Option<mondrian_playback::FramePresentationTicket>,
    ) -> bool {
        let preflight =
            self.app_state.borrow_mut().preflight_frame_presentation(ticket, Instant::now());
        self.finish_window_presentation_preflight(preflight)
    }

    fn finish_window_presentation_preflight(&self, preflight: FramePresentationPreflight) -> bool {
        match preflight {
            FramePresentationPreflight::MaySubmit => true,
            FramePresentationPreflight::DroppedLate(completion) => {
                self.finish_window_presentation_disposition(
                    FramePresentationDisposition::DroppedLate(completion),
                    false,
                );
                false
            }
            FramePresentationPreflight::LostAuthority => {
                self.finish_window_presentation_disposition(
                    FramePresentationDisposition::LostAuthority,
                    false,
                );
                false
            }
        }
    }

    /// Advertise a registered GPU preview texture as the viewer frame for its resolved plan.
    pub(crate) fn set_external_viewer_frame(
        &self,
        frame: &PreviewGpuFrame,
        texture_key: impl Into<String>,
        presentation: mondrian_ui_widgets::ViewerExternalTexturePresentation,
    ) -> FramePresentationDisposition {
        let texture_key = texture_key.into();
        let visible_output = mondrian_ui_widgets::ViewerExternalTextureFrame::new_spatial(
            texture_key.clone(),
            frame.width,
            frame.height,
            presentation,
        );
        let visible_changed = Cell::new(false);
        let disposition = if let Some(visible_output) = visible_output {
            // Clone the pointer-only payload during preparation. The
            // authoritative commit below may only move prepared values into
            // their current-output slots.
            let registered_output = visible_output.clone();
            self.app_state.borrow_mut().finalize_frame_presentation(
                frame.presentation_ticket(),
                FramePresentationPublication::prepared(|| {
                    self.preview_service.register_viewer_gpu_frame(frame, registered_output);
                    self.window_preview_state.replace(ViewerPreviewState::Ready(
                        mondrian_ui_widgets::ViewerFrameContent::ExternalTexture(visible_output),
                    ));
                    visible_changed.set(true);
                }),
            )
        } else {
            self.preview_service.reject_gpu_output_registration();
            self.app_state.borrow_mut().finalize_frame_presentation(
                frame.presentation_ticket(),
                FramePresentationPublication::rejected(),
            )
        };
        self.finish_window_presentation_disposition(disposition, visible_changed.get());
        disposition
    }

    /// Complete a current candidate using its production presentation carrier.
    /// GPU candidates use Preview's exact active-generation artifact, not the
    /// Widget's potentially retired previous frame. CPU reuse retains its
    /// existing projection. Both commit through the same Playback ticket seam.
    ///
    /// The candidate carries the ticket captured when Preview proved that
    /// retained output exact for the new intent. A stale or missing ticket can
    /// never be replaced with the demand current at this later seam.
    pub(crate) fn present_current_viewer_output(
        &self,
        candidate: PreviewPresentationCandidate<()>,
        carrier: PreviewPresentationCarrier,
    ) -> FramePresentationDisposition {
        let visible_changed = Cell::new(false);
        let disposition = if let Some((next, changed, artifact_was_visible)) =
            self.prepared_current_window_preview(carrier)
        {
            let clear_external_gpu = !window_preview_state_retains_external_gpu(&next);
            let publication = FramePresentationPublication::prepared(|| {
                if clear_external_gpu {
                    self.preview_service.clear_external_viewer_frame();
                }
                self.window_preview_state.replace(next);
                visible_changed.set(changed);
            });
            if carrier == PreviewPresentationCarrier::ExternalGpu
                && candidate.was_already_visible()
                && artifact_was_visible
                && !changed
                && candidate.presentation_ticket().is_none()
                && self.app_state.borrow().pending_playback_frame_demand_identity().is_none()
            {
                // Preview proved the exact current artifact and the Window
                // still holds its Ready physical slot. Observe it without a
                // visibility commit or a second Frame Delivery. A new demand,
                // distinct texture, or stale slot still needs ticket authority.
                FramePresentationDisposition::NoDemand
            } else if candidate.was_already_visible()
                && artifact_was_visible
                && let Some(ticket) = candidate.presentation_ticket()
                && let Some((demand, already_visible_at)) = self.last_playback_frame_advance.get()
                && ticket.identity() == demand
            {
                self.app_state.borrow_mut().finalize_already_visible_frame_presentation(
                    Some(ticket),
                    already_visible_at,
                    publication,
                )
            } else {
                self.app_state
                    .borrow_mut()
                    .finalize_frame_presentation(candidate.presentation_ticket(), publication)
            }
        } else {
            self.app_state.borrow_mut().finalize_frame_presentation(
                candidate.presentation_ticket(),
                FramePresentationPublication::rejected(),
            )
        };
        self.finish_window_presentation_disposition(disposition, visible_changed.get());
        disposition
    }

    /// Publish a semantic transparent canvas through the same ticket seam as a
    /// registered texture or CPU raster.
    pub(crate) fn present_transparent_viewer_output(
        &self,
        candidate: PreviewPresentationCandidate<()>,
    ) -> FramePresentationDisposition {
        let visible_changed = Cell::new(false);
        let changed = !matches!(
            &*self.window_preview_state.borrow(),
            ViewerPreviewState::Transparent
        );
        let disposition = self.app_state.borrow_mut().finalize_frame_presentation(
            candidate.presentation_ticket(),
            FramePresentationPublication::prepared(|| {
                self.preview_service.clear_external_viewer_frame();
                self.window_preview_state.replace(ViewerPreviewState::Transparent);
                visible_changed.set(changed);
            }),
        );
        self.finish_window_presentation_disposition(disposition, visible_changed.get());
        disposition
    }

    fn prepared_current_window_preview(
        &self,
        carrier: PreviewPresentationCarrier,
    ) -> Option<(ViewerPreviewState, bool, bool)> {
        if carrier == PreviewPresentationCarrier::CpuRaster {
            return self
                .prepared_retained_window_preview()
                .map(|(next, changed)| (next, changed, true));
        }
        let (_, output) = self.preview_service.registered_exact_current_gpu_output_artifact()?;
        let visible = self.window_preview_state.borrow();
        let artifact_was_visible = matches!(
            &*visible,
            ViewerPreviewState::Ready(mondrian_ui_widgets::ViewerFrameContent::ExternalTexture(frame))
                | ViewerPreviewState::Stale(mondrian_ui_widgets::ViewerFrameContent::ExternalTexture(frame))
                if frame == &output
        );
        let changed = !matches!(
            &*visible,
            ViewerPreviewState::Ready(mondrian_ui_widgets::ViewerFrameContent::ExternalTexture(frame))
                if frame == &output
        );
        Some((
            ViewerPreviewState::Ready(mondrian_ui_widgets::ViewerFrameContent::ExternalTexture(
                output,
            )),
            changed,
            artifact_was_visible,
        ))
    }

    fn prepared_retained_window_preview(&self) -> Option<(ViewerPreviewState, bool)> {
        let (next, changed) = match &*self.window_preview_state.borrow() {
            ViewerPreviewState::Ready(frame) => {
                (Some(ViewerPreviewState::Ready(frame.clone())), false)
            }
            ViewerPreviewState::Stale(frame) => {
                (Some(ViewerPreviewState::Ready(frame.clone())), true)
            }
            ViewerPreviewState::Transparent => (Some(ViewerPreviewState::Transparent), false),
            ViewerPreviewState::StaleTransparent => (Some(ViewerPreviewState::Transparent), true),
            ViewerPreviewState::Loading | ViewerPreviewState::Unavailable(_) => (None, false),
        };
        next.map(|next| (next, changed))
    }

    fn finish_window_presentation_disposition(
        &self,
        disposition: FramePresentationDisposition,
        visible_changed_without_demand: bool,
    ) {
        if matches!(
            disposition,
            FramePresentationDisposition::Presented(_) | FramePresentationDisposition::NoDemand
        ) {
            self.cancel_disabled_inspector_gesture();
        }
        if matches!(
            disposition,
            FramePresentationDisposition::Presented(_) | FramePresentationDisposition::NoDemand
        ) && let Some(output_key) =
            self.preview_service.registered_exact_current_gpu_output_key()
        {
            let state = self.app_state.borrow();
            let intent = state
                .preview_execution_snapshot(std::time::Instant::now())
                .transport()
                .playback_intent();
            self.preview_service.release_completed_gpu_evaluation(&output_key, intent);
        }
        match disposition {
            FramePresentationDisposition::Presented(_) => {
                {
                    let state = self.app_state.borrow();
                    self.preview_service.prefetch_after_gpu_presentation(
                        state.preview_frame_execution_request(std::time::Instant::now()),
                    );
                }
                self.preview_service.try_release_settled_transport_media_residency();
                let _ = self.observe_playback_video_preroll();
                self.preview_dirty.set(true);
            }
            FramePresentationDisposition::NoDemand => {
                self.preview_service.try_release_settled_transport_media_residency();
                if visible_changed_without_demand {
                    self.preview_dirty.set(true);
                }
            }
            FramePresentationDisposition::DroppedLate(_)
            | FramePresentationDisposition::OutputRejected
            | FramePresentationDisposition::LostAuthority => {
                self.mark_window_preview_pending();
                self.preview_dirty.set(true);
            }
        }
    }

    fn mark_window_preview_pending(&self) {
        let pending = match &*self.window_preview_state.borrow() {
            ViewerPreviewState::Ready(frame) | ViewerPreviewState::Stale(frame) => {
                ViewerPreviewState::Stale(frame.clone())
            }
            ViewerPreviewState::Transparent | ViewerPreviewState::StaleTransparent => {
                ViewerPreviewState::StaleTransparent
            }
            ViewerPreviewState::Loading | ViewerPreviewState::Unavailable(_) => {
                ViewerPreviewState::Loading
            }
        };
        self.window_preview_state.replace(pending);
    }

    fn admit_window_preview_state(
        &self,
        ticket: Option<mondrian_playback::FramePresentationTicket>,
        next: ViewerPreviewState,
    ) -> FramePresentationDisposition {
        if ticket.is_none()
            && self.app_state.borrow().pending_playback_frame_demand_identity().is_none()
        {
            // Reprojecting the same visible still consumes no ticket. Sending
            // it through the already completed demand would mark it stale
            // and request another identical redraw, including in empty gaps.
            let unchanged = match (&*self.window_preview_state.borrow(), &next) {
                (ViewerPreviewState::Transparent, ViewerPreviewState::Transparent) => true,
                (
                    ViewerPreviewState::Ready(ViewerFrameContent::Raster(visible)),
                    ViewerPreviewState::Ready(ViewerFrameContent::Raster(current)),
                ) => visible.key == current.key,
                _ => false,
            };
            if unchanged {
                return FramePresentationDisposition::NoDemand;
            }
        }
        let clear_external_gpu = !window_preview_state_retains_external_gpu(&next);
        let disposition = self.app_state.borrow_mut().finalize_frame_presentation(
            ticket,
            FramePresentationPublication::prepared(|| {
                if clear_external_gpu {
                    self.preview_service.clear_external_viewer_frame();
                }
                self.window_preview_state.replace(next);
            }),
        );
        // This method is called while a Host model refresh is already
        // projecting `window_preview_state`, so a demand-free replacement is
        // immediately visible and must not enqueue a second identical refresh.
        self.finish_window_presentation_disposition(disposition, false);
        disposition
    }

    #[cfg(test)]
    fn admit_window_preview_state_at(
        &self,
        ticket: Option<mondrian_playback::FramePresentationTicket>,
        next: ViewerPreviewState,
        committed_at: Instant,
    ) -> FramePresentationDisposition {
        let clear_external_gpu = !window_preview_state_retains_external_gpu(&next);
        let disposition = self.app_state.borrow_mut().finalize_frame_presentation_at_for_test(
            ticket,
            committed_at,
            FramePresentationPublication::prepared(|| {
                if clear_external_gpu {
                    self.preview_service.clear_external_viewer_frame();
                }
                self.window_preview_state.replace(next);
            }),
        );
        self.finish_window_presentation_disposition(disposition, false);
        disposition
    }

    /// Evaluate and arbitrate the Window CPU/current-output projection before
    /// Widget models can observe it.
    fn refresh_window_preview_state(&self) {
        // First admission must see the real current control subtree/panel;
        // startup intentionally queues no native Render before RootBuilt.
        self.sync_native_visual_gui_presence();
        self.synchronize_preview_raster_requirement();
        {
            let state = self.app_state.borrow();
            if state.is_playing() && state.pending_playback_frame_demand_identity().is_none() {
                return;
            }
        }
        let presentation = {
            let state = self.app_state.borrow();
            self.preview_service.presentation(
                state.preview_frame_execution_request(Instant::now()),
                crate::app::preview_runtime::PreviewPresentationCarrier::ExternalGpu,
            )
        };
        match presentation {
            PreviewPresentationState::Ready(candidate) => {
                let ticket = candidate.presentation_ticket();
                let next = match viewer_frame_content(candidate.into_value()) {
                    Ok(frame) => ViewerPreviewState::Ready(frame),
                    Err(reason) => {
                        let disposition = self.app_state.borrow_mut().finalize_frame_presentation(
                            ticket,
                            FramePresentationPublication::rejected(),
                        );
                        self.finish_window_presentation_disposition(disposition, false);
                        self.window_preview_state.replace(ViewerPreviewState::Unavailable(reason));
                        return;
                    }
                };
                if matches!(
                    next,
                    ViewerPreviewState::Ready(ViewerFrameContent::ExternalTexture(_))
                ) {
                    if ticket.is_none() {
                        // Observe an admitted physical slot without republishing
                        // pixels or reviving a consumed still ticket.
                        let _ = self.present_current_viewer_output(
                            PreviewPresentationCandidate::already_visible((), None),
                            PreviewPresentationCarrier::ExternalGpu,
                        );
                    } else {
                        // Semantic reuse cannot prove the Window's physical
                        // slot. Its GPU owner must validate that slot and
                        // complete this ticket at the presentation seam.
                        self.mark_window_preview_pending();
                    }
                } else {
                    let _ = self.admit_window_preview_state(ticket, next);
                }
            }
            PreviewPresentationState::Transparent(candidate) => {
                let _ = self.admit_window_preview_state(
                    candidate.presentation_ticket(),
                    ViewerPreviewState::Transparent,
                );
            }
            PreviewPresentationState::Loading | PreviewPresentationState::Stale(_) => {
                self.mark_window_preview_pending();
            }
            PreviewPresentationState::Unavailable(reason) => {
                self.window_preview_state.replace(ViewerPreviewState::Unavailable(reason));
            }
        }
        self.complete_pending_gallery_capture();
    }

    /// Resolve one Broker-owned heterogeneous Viewer candidate after wgpu
    /// reports actual completion. Exact Late delivery is applied only if its
    /// demand still owns terminal authority.
    pub(crate) fn finalize_heterogeneous_viewer_gpu(
        &self,
        execution: PreviewGpuHeterogeneousExecution,
        completed: &mondrian_renderer::ViewerHeterogeneousGpuCompletedBatch,
        successor_preparation: bool,
    ) -> Result<PreviewVisualGpuCompletionDisposition, String> {
        let disposition = match self.preview_service.finalize_heterogeneous_gpu_completion(
            execution,
            completed,
            successor_preparation,
        ) {
            Ok(disposition) => disposition,
            Err(error) => {
                // Evidence rejection queues an exact Failed delivery inside
                // the runtime; ensure the normal Playback pump is scheduled.
                self.preview_dirty.set(true);
                return Err(error.to_string());
            }
        };
        self.observe_visual_gpu_disposition(disposition);
        Ok(disposition)
    }

    /// Fail a heterogeneous Viewer candidate that cannot reach actual GPU
    /// completion. The exact current Playback demand, if any, is consumed once
    /// at this Window composition seam.
    pub(crate) fn fail_heterogeneous_viewer_gpu(
        &self,
        execution: PreviewGpuHeterogeneousExecution,
    ) -> PreviewVisualGpuCompletionDisposition {
        let disposition = self.preview_service.fail_heterogeneous_gpu_execution(execution);
        self.observe_visual_gpu_disposition(disposition);
        disposition
    }

    fn observe_visual_gpu_disposition(&self, disposition: PreviewVisualGpuCompletionDisposition) {
        if let PreviewVisualGpuCompletionDisposition::TerminalCandidate(candidate) = &disposition {
            let mut state = self.app_state.borrow_mut();
            if state.pending_playback_frame_demand_identity() == Some(candidate.identity()) {
                state.observe_frame_delivery_candidate(*candidate, Instant::now());
            }
            self.preview_dirty.set(true);
        }
    }

    fn observe_playback_video_preroll(&self) -> bool {
        self.synchronize_preview_raster_requirement();
        observe_preview_preroll(
            &mut self.app_state.borrow_mut(),
            self.preview_service.as_ref(),
        )
    }

    /// Observe exact media lookahead once the Window has a presentable successor.
    /// A reusable picture may be backed by the already-visible lease.
    pub(crate) fn observe_prepared_viewer_gpu_preroll(
        &self,
        matches_artifact: impl FnOnce(
            &PreviewOutputKey,
            &mondrian_ui_widgets::ViewerExternalTextureFrame,
        ) -> bool,
    ) -> bool {
        if !self.app_state.borrow().is_playback_priming() {
            return false;
        }
        self.synchronize_preview_raster_requirement();
        let Some(intent) = self.viewer_gpu_successor_intent() else {
            return false;
        };
        if !self.preview_service.prepared_successor_is_presentable(intent, matches_artifact) {
            return false;
        }
        self.observe_ready_viewer_preroll()
    }

    // Consume only on the same owner turn as the Frame Store hit. The
    // current picture still goes through normal ticketed presentation.
    pub(crate) fn observe_prepared_raster_preroll(
        &self,
        intent: crate::app::preview_execution::PreviewPlaybackIntent,
    ) -> bool {
        if !self.app_state.borrow().is_playback_priming()
            || self.viewer_gpu_successor_intent() != Some(intent)
        {
            return false;
        }
        self.observe_ready_viewer_preroll()
    }

    fn observe_ready_viewer_preroll(&self) -> bool {
        observe_playback_video_preroll_with_successor(
            &mut self.app_state.borrow_mut(),
            self.preview_service.as_ref(),
            mondrian_playback::VideoPrerollSuccessor::Ready,
        )
    }

    pub(crate) fn observe_stopped_viewer_gpu_preroll(
        &self,
        reason: &crate::app::preview_unavailability::PreviewUnavailability,
    ) {
        observe_stopped_preroll_successor(
            &mut self.app_state.borrow_mut(),
            self.preview_service.as_ref(),
            reason,
        );
    }

    /// Clear any advertised GPU viewer frame.
    pub(crate) fn clear_external_viewer_frame(&self) {
        self.preview_service.clear_external_viewer_frame();
        self.preview_dirty.set(true);
    }

    /// Whether Preview retains the exact semantic Window texture artifact.
    pub(crate) fn has_external_viewer_frame_artifact(
        &self,
        key: &PreviewOutputKey,
        texture_key: &str,
    ) -> bool {
        self.preview_service
            .has_gpu_output_artifact(key, |output| output.key == texture_key)
    }

    /// Clear only the exact semantic and visible Window texture artifact.
    ///
    /// The renderer registration and the Widget projection are independent
    /// owners. Once an exact physical texture is revoked, leaving the Widget
    /// pointed at its key would make the next redraw sample an unregistered
    /// resource. A same-semantic replacement has a distinct texture key and
    /// therefore remains untouched.
    pub(crate) fn clear_external_viewer_frame_for_artifact(
        &self,
        key: &PreviewOutputKey,
        texture_key: &str,
    ) -> bool {
        let semantic_cleared = self
            .preview_service
            .clear_external_viewer_frame_for_artifact(key, |output| output.key == texture_key);
        let visible_cleared = {
            let mut visible = self.window_preview_state.borrow_mut();
            if window_preview_state_external_texture_key(&visible) == Some(texture_key) {
                *visible = ViewerPreviewState::Loading;
                true
            } else {
                false
            }
        };
        if semantic_cleared || visible_cleared {
            self.preview_dirty.set(true);
        }
        semantic_cleared || visible_cleared
    }

    /// Record a structured GPU output blocker from the window/GPU path.
    pub(crate) fn record_preview_gpu_output_blocker(
        &self,
        blocker: &crate::app::preview_gpu_output_blocker::PreviewGpuOutputBlocker,
    ) {
        self.preview_service.record_preview_gpu_output_blocker(blocker);
    }

    /// Record a structured GPU output blocker breakdown from the window/GPU path.
    pub(crate) fn record_preview_gpu_output_blocker_breakdown(
        &self,
        breakdown: crate::app::preview_gpu_output_blocker::PreviewGpuOutputBlockerBreakdown,
    ) {
        self.preview_service.record_preview_gpu_output_blocker_breakdown(breakdown);
    }

    /// Record a CPU output fallback caused by failed native GPU preview output.
    pub(crate) fn record_preview_cpu_output_fallback(&self, width: u32, height: u32) {
        self.preview_service.record_cpu_output_fallback(width, height);
    }

    pub(crate) fn record_preview_gpu_compositing(
        &self,
        diagnostics: mondrian_renderer::GpuCompositingDiagnostics,
    ) {
        self.preview_service.record_gpu_compositing(diagnostics);
    }

    /// Latest structured preview color rejection, if the current viewer request was rejected.
    pub(crate) fn current_viewer_color_rejection(&self) -> Option<PreviewColorRejection> {
        self.preview_service.last_color_rejection()
    }

    /// Current persisted app UI preferences snapshot.
    pub fn preferences(&self) -> &AppUiPreferences {
        &self.preferences
    }

    /// Current machine-local professional Scopes controls.
    pub(crate) const fn video_scopes_settings(&self) -> mondrian_ui_widgets::VideoScopesSettings {
        self.preferences.video_scopes
    }

    pub(super) fn refresh_extensions(
        &mut self,
        monitor: &super::extensions::Monitor,
        panels: &mut super::extensions::web::Panels,
        bounds: Rect,
    ) -> bool {
        if !monitor.apply() {
            return false;
        }
        self.root.retire_extension_requests();
        panels.clear();
        self.mark_dirty();
        self.refresh_if_dirty(bounds);
        true
    }

    /// Mark the root as needing a model refresh from `AppState`.
    pub fn mark_dirty(&self) {
        if self.model_refresh.get() != ModelRefresh::Forced {
            self.model_refresh.set(ModelRefresh::Requested);
        }
    }

    fn force_model_refresh(&self) {
        self.model_refresh.set(ModelRefresh::Forced);
    }

    /// Update the desktop system theme used by `ThemePreference::System`.
    ///
    /// Returns true when the effective concrete theme changed.
    pub fn set_system_theme_preset(&mut self, preset: ThemePreset) -> bool {
        if self.system_theme_preset == preset {
            return false;
        }
        let previous = self.preferences.theme_preference.resolve(self.system_theme_preset);
        self.system_theme_preset = preset;
        let next = self.preferences.theme_preference.resolve(self.system_theme_preset);
        if previous == next {
            return false;
        }
        set_theme_preset(next);
        self.mark_dirty();
        true
    }

    /// Whether any projection work is outstanding, including a deferred rebuild.
    /// GPU capacity release and ticketless preparation are not visual changes.
    pub(crate) fn has_pending_ui_refresh(&self) -> bool {
        self.model_refresh.get() != ModelRefresh::Clean || self.preview_dirty.get()
    }

    /// Only schedule a redraw for work that can make progress. Preview
    /// delivery stays independent of a gesture deferring widget replacement.
    pub(crate) fn needs_ui_redraw(&self) -> bool {
        self.has_pending_ui_refresh()
            && (self.preview_dirty.get()
                || self.model_refresh.get() != ModelRefresh::Deferred
                || !self.has_transient_interaction())
    }

    /// Refresh the root widget models when editor state changed.
    pub fn refresh_if_dirty(&mut self, bounds: Rect) {
        let refresh = self.model_refresh.replace(ModelRefresh::Clean);
        let preview_refresh = self.preview_dirty.replace(false);
        let next_mode = mode_for_app_state(&self.app_state.borrow());
        let mode_changed = next_mode != self.mode;
        if refresh == ModelRefresh::Clean && !mode_changed {
            if preview_refresh && self.mode == AppUiMode::Workspace {
                self.refresh_preview_state_without_rebuild();
                self.sync_playback_feedback_from_viewer();
            }
            return;
        }
        // A live draft may defer rebuilding its widgets, but never defer
        // validation of the author owner it is allowed to edit.
        if let Err(error) = self.root.synchronize_resource_draft(&self.app_state.borrow()) {
            tracing::warn!(%error, "failed to refresh resource asset catalog before input deferral");
            self.mark_dirty();
        }
        let stale_parameter_gesture = {
            let state = self.app_state.borrow();
            state.active_parameter_gesture.is_some() && !state.parameter_gesture_is_current()
        };
        if stale_parameter_gesture
            && let Err(error) = self.app_state.borrow_mut().finish_parameter_gesture()
        {
            tracing::warn!(%error, "failed to seal invalid parameter gesture");
        }
        let next_mode = mode_for_app_state(&self.app_state.borrow());
        if next_mode == self.mode
            && !stale_parameter_gesture
            && refresh != ModelRefresh::Forced
            && widget_tree_has_transient_interaction(self.active_root())
        {
            self.model_refresh.set(ModelRefresh::Deferred);
            // Retain input widgets without retaining an obsolete author picture.
            // Full author dirtiness requires the same current Preview projection
            // even when no separate media-worker repaint was requested.
            if self.mode == AppUiMode::Workspace {
                self.refresh_preview_state_without_rebuild();
                self.sync_playback_feedback_from_viewer();
            }
            return;
        }
        // A mode transition projects the same App state as a dirty refresh.
        // Select its active root first and refresh/layout once, rather than
        // rebuilding Workspace again through a second mode-sync path.
        self.mode = next_mode;
        if mode_changed && next_mode == AppUiMode::Startup {
            // A save in place changes the file facts without changing its path.
            self.sync_startup_recent_projects();
        }
        self.normalize_asset_folder_selection();
        self.asset_thumbnails
            .set_color_context(self.app_state.borrow().thumbnail_color_context().ok());
        self.refresh_window_preview_state();
        self.refresh_root_models();
        if !mode_changed {
            TreeWalker::layout(self.active_root_mut(), bounds);
        }
    }

    /// Seal author interactions before any path replaces their input widgets.
    fn refresh_root_models(&mut self) {
        // The native capture is owned by the Window, outside the replaced widgets.
        let preserve_window_gesture = {
            let state = self.app_state.borrow();
            state.native_viewer_parameter_gesture().is_some()
                && state.parameter_gesture_is_current()
        };
        if !preserve_window_gesture
            && let Err(error) = self.app_state.borrow_mut().finish_parameter_gesture()
        {
            tracing::warn!(%error, "failed to seal parameter gesture before model replacement");
            self.mark_dirty();
            return;
        }
        // The renewed widget tree owns a new canvas paint slot.
        self.reset_selected_openfx_overlay();
        let window_preview_state = self.window_preview_state.borrow().clone();
        let window_preview_snapshot =
            WindowPreviewSnapshot::new(&window_preview_state, self.preview_service.as_ref());
        self.root.refresh_from_app_state_with_preferences_thumbnails_and_preview(
            &self.app_state.borrow(),
            &self.preferences,
            Some(&self.asset_thumbnails),
            Some(&window_preview_snapshot),
            Some(self.waveform_service.source()),
        );
        if self.root.needs_title_font_catalog() {
            self.preview_service.request_title_font_catalog();
        }
    }

    pub fn has_transient_interaction(&self) -> bool {
        widget_tree_has_transient_interaction(self.active_root())
    }

    fn refresh_preview_state_without_rebuild(&mut self) {
        self.refresh_window_preview_state();
        let window_preview_state = self.window_preview_state.borrow().clone();
        let window_preview_snapshot =
            WindowPreviewSnapshot::new(&window_preview_state, self.preview_service.as_ref());
        let state = self.app_state.borrow();
        self.root
            .refresh_playback_frame_from_app_state(&state, Some(&window_preview_snapshot));
    }

    pub(crate) fn sync_native_visual_gui_presence(&self) {
        let registry = self.root.native_visual_gui_registry();
        let (allow_inspector, needs_new_still_ticket) = {
            let state = self.app_state.borrow();
            // Preview may admit work before the next widget rebuild. Both
            // paths must observe the same author generation for existing controls.
            registry.refresh_author_views(state.authoring.as_ref());
            (
                self.mode == AppUiMode::Workspace && !state.project_lifecycle_blocks_actions(),
                !state.is_playing() && state.pending_playback_frame_demand_identity().is_none(),
            )
        };
        let active_panel = allow_inspector
            && self.root.is_panel_active(mondrian_editor_state::state::PanelKind::Inspector);
        if self.preview_service.set_native_visual_gui_registry(registry, active_panel)
            && allow_inspector
            && needs_new_still_ticket
            && let Err(error) = self.renew_still_frame_demand_after_output_retirement()
        {
            tracing::warn!(%error, "native Inspector refresh could not renew the still picture");
        }
    }

    /// Read actual Preview admission facts without issuing work or a presentation ticket.
    #[cfg(feature = "validation")]
    pub(crate) fn validation_question_preview_observation(&self, pixels_per_point: f32) -> String {
        let state = self.app_state.borrow();
        let diagnostics = self.preview_service.diagnostics();
        format!(
            "mode={:?}; inspector={}; viewer_geometry={:?}; viewer_state={:?}; demand={:?}; playing={}; runtime_scale={:?}; gui_presence={:?}; render_requests={}; gpu_requests={}; gpu_loading={}; gpu_unavailable={}; last_gpu_loading={:?}; unavailability={:?}; visual_failed={}; callbacks={:?}; generation={}",
            self.mode,
            self.root.is_panel_active(PanelKind::Inspector),
            self.viewer_presentation_geometry(pixels_per_point),
            self.window_preview_state.borrow(),
            state.pending_playback_frame_demand_identity(),
            state.is_playing(),
            state.playback_preview_resolution_scale(),
            self.root.native_visual_gui_registry().validation_presence(),
            diagnostics.render_requests,
            diagnostics.gpu_preview_candidate_requests,
            diagnostics.gpu_preview_candidate_loading,
            diagnostics.gpu_preview_candidate_unavailable,
            diagnostics.last_gpu_loading_reason,
            diagnostics.unavailability,
            diagnostics.visual_execution_health_failed,
            diagnostics.work_callbacks,
            diagnostics.preview_execution_generation,
        )
    }

    /// Poll background host tasks without conflating repaint and drain policy.
    pub(crate) fn poll_background_tasks(&mut self, bounds: Rect) -> AppUiBackgroundTaskPollOutcome {
        self.sync_native_visual_gui_presence();
        let resource_inspection_changed = self.poll_resource_inspection();
        // Keep the waveform service's library reference in sync with the
        // current app state (e.g. when a new project opens).
        if self.quiescing_close_action.is_some() {
            self.waveform_service.set_library(None);
        } else {
            self.waveform_service
                .set_library(self.app_state.borrow().asset_library_handle());
        }
        let resize_still = apply_execution_resource_policy(
            &self.app_state.borrow(),
            &self.asset_thumbnails,
            &self.waveform_service,
            self.preview_service.as_ref(),
        );
        // A new resource floor can invalidate an already displayed picture
        // without changing the playhead. Preserve any unconsumed demand.
        if resize_still
            && self.mode == AppUiMode::Workspace
            && let Err(error) = self.renew_still_frame_demand_after_output_retirement()
        {
            tracing::warn!(%error, "could not renew the resized still picture");
        }
        let project_path_before_persistence =
            self.app_state.borrow().current_project_path().map(std::path::Path::to_path_buf);
        let native_persistence_changed = self.poll_openfx_state_command();
        let persistence_changed =
            self.app_state.borrow_mut().poll_project_persistence() || native_persistence_changed;
        let audio_input_observations_changed =
            self.app_state.borrow_mut().poll_audio_processor_input_observations();
        let project_open_changed = self.app_state.borrow_mut().poll_project_open().is_some();
        let native_audio_catalog_changed =
            self.app_state.borrow_mut().poll_native_audio_catalog_restore();
        let openfx_catalog_changed = self.app_state.borrow_mut().poll_openfx_catalog();
        let installed_openfx_bundles = self.app_state.borrow_mut().take_completed_openfx_installs();
        if !installed_openfx_bundles.is_empty() {
            for mut selection in installed_openfx_bundles {
                selection.path = std::fs::canonicalize(&selection.path).unwrap_or(selection.path);
                self.preferences.record_openfx_bundle(selection);
            }
            if let Err(error) =
                persist_app_ui_preferences_to(&self.preferences_path, &self.preferences)
            {
                tracing::warn!(%error, "failed to save selected OpenFX bundle");
                self.app_state.borrow_mut().set_status_hint(
                    AppMessage::new("status-plugin-preferences-failed")
                        .with_text("error", error.to_string()),
                    true,
                );
            }
        }
        if persistence_changed || project_open_changed {
            let project_path_after_persistence =
                self.app_state.borrow().current_project_path().map(std::path::Path::to_path_buf);
            if project_path_after_persistence != project_path_before_persistence
                && let Some(path) = project_path_after_persistence
            {
                self.record_recent_project(path);
            }
        }
        let (project_close_changed, quit_requested) = self.poll_quiescing_project_close();
        let clap_port_presets_changed = self.poll_clap_port_preset_query();
        // Report at most one completed publication per poll. Leave the other
        // slot occupied until its status can be delivered.
        let publication = self
            .root
            .poll_extension_save()
            .map(|result| ("status-extension-saved", result))
            .or_else(|| {
                self.root
                    .poll_extension_copy()
                    .map(|result| ("status-extension-copied", result))
            });
        if let Some((success, result)) = publication {
            self.app_state.borrow_mut().set_status_hint(
                AppMessage::new(result.err().unwrap_or(success)),
                result.is_err(),
            );
        }
        let outcome = self.root.poll_extension_job(&self.app_state.borrow());
        let extension_changed = outcome.unwrap_or_else(|error| {
            // A runtime fault can replace the provider and invalidate menu
            // actions without changing the project's author generation.
            self.force_model_refresh();
            self.app_state.borrow_mut().set_status_hint(
                AppMessage::new("status-shell-action-failed").with_text("err", error.to_string()),
                true,
            );
            true
        });
        // A quiescing Project remains readable for UI projection, but no
        // Project-scoped worker result may commit while its Session admission
        // is frozen. Final close invalidates their generations in one place.
        let project_execution_frozen = self.app_state.borrow().project_lifecycle_blocks_actions();
        let (
            media_imports_changed,
            media_asset_mutations_changed,
            proxy_generation_changed,
            visual_tracking_changed,
            clip_analysis_changed,
        ) = if project_execution_frozen {
            (false, false, false, false, false)
        } else {
            let mut state = self.app_state.borrow_mut();
            (
                state.poll_media_imports(),
                state.poll_media_asset_mutations(),
                state.poll_proxy_generation(),
                state.poll_visual_tracking(),
                state.poll_clip_analysis(),
            )
        };
        let export_queue_changed = self.app_state.borrow_mut().poll_export_queue();
        if export_queue_changed && self.mode == AppUiMode::Workspace {
            // Queue progress must keep moving even during a path edit. An encoder
            // tick does not invalidate the timeline, Inspector or preview frame.
            self.root.refresh_export_queue(&self.app_state.borrow());
        }
        let portable_package_changed = self.app_state.borrow_mut().poll_portable_project_export();
        let thumbnails_changed = self.asset_thumbnails.poll_finished();
        let audio_devices_changed = self.audio_device_catalog.poll_finished();
        if audio_devices_changed {
            self.root
                .set_audio_output_device_catalog(self.audio_device_catalog.state().clone());
        }
        self.synchronize_preview_raster_requirement();
        let mut preview_outcome = pump_playback_preview(
            &mut self.app_state.borrow_mut(),
            self.preview_service.as_ref(),
        );
        preview_outcome.visible_change |= resize_still && self.mode == AppUiMode::Workspace;
        if self.root.needs_title_font_catalog() {
            self.preview_service.request_title_font_catalog();
        }
        let title_catalog_changed =
            self.root.set_title_font_catalog(self.preview_service.title_font_catalog());
        let cache_preferences_changed = self.refresh_cache_preferences(false);
        let native_question_changed = self.poll_native_visual_questions();
        let relink_changed = self.mode == AppUiMode::Workspace
            && self.root.sync_relink_review(&self.app_state.borrow());
        let waveform_changed = self.waveform_service.poll_finished();
        let audio_notice_changed =
            self.root.refresh_audio_playback_notice(&self.app_state.borrow());
        let transport_model_changed = preview_outcome.transport_change;
        if transport_model_changed {
            self.refresh_transport_state_without_preview();
        }
        if preview_outcome.visible_change {
            self.preview_dirty.set(true);
        }
        let full_model_changed = title_catalog_changed
            || relink_changed
            || resource_inspection_changed
            || extension_changed
            || publication.is_some()
            || clap_port_presets_changed
            || audio_input_observations_changed
            || native_audio_catalog_changed
            || openfx_catalog_changed
            || persistence_changed
            || project_open_changed
            || project_close_changed
            || media_imports_changed
            || media_asset_mutations_changed
            || proxy_generation_changed
            || visual_tracking_changed
            || clip_analysis_changed
            || portable_package_changed
            || thumbnails_changed
            || waveform_changed;
        let mut outcome =
            AppUiBackgroundTaskPollOutcome::from_changes(full_model_changed, preview_outcome);
        outcome.repaint_required |= export_queue_changed
            || audio_devices_changed
            || audio_notice_changed
            || native_question_changed
            || cache_preferences_changed;
        outcome.repaint_required |= self.openfx_overlay_selection.is_some()
            && self.preview_service.has_viewer_overlay_draw();
        outcome.repaint_required |= self.parametric_backgrounds.poll();
        outcome.repaint_required |= self.root.expire_notifications(Instant::now());
        outcome.quit_requested = quit_requested;
        if full_model_changed {
            self.mark_dirty();
        }
        // A Late receipt closes this presentation opportunity. An unrelated
        // catalog or thumbnail completion must not synchronously request its
        // successor. Keep the dirty flags for the scheduled redraw.
        if preview_outcome
            .accepted_delivery
            .is_some_and(|delivery| delivery.kind() == mondrian_playback::FrameDeliveryKind::Late)
            && self.app_state.borrow().is_playing()
        {
            outcome.repaint_required |= self.needs_ui_redraw();
            return outcome;
        }
        if full_model_changed || preview_outcome.visible_change {
            self.refresh_if_dirty(bounds);
        }
        if full_model_changed {
            self.sync_playback_feedback_from_viewer();
        }
        outcome
    }

    fn poll_native_visual_questions(&mut self) -> bool {
        let mut changed = self.root.retire_stale_native_visual_question();
        if let Some(presentation) = self.preview_service.take_native_visual_question() {
            let current_author = self
                .app_state
                .borrow()
                .native_visual_author_view_is_current(presentation.author_view());
            if self.mode == AppUiMode::Workspace
                && current_author
                && self.root.is_panel_active(mondrian_editor_state::state::PanelKind::Inspector)
            {
                changed |= self.root.show_native_visual_question(presentation);
            } else {
                // Service unavailability is a legal native Failed reply. It
                // never fabricates cancellation, faults or authored mutation.
                presentation.dismiss();
            }
        }
        changed
    }

    pub(crate) fn painted_native_visual_question(
        &self,
    ) -> Option<crate::app::preview_native_gui::NativeVisualQuestionPresentation> {
        self.root.painted_native_visual_question()
    }

    /// A paint is not presentation. Only the actual Window surface receipt may
    /// start human-wait budgeting for this original opaque Question delivery.
    pub(crate) fn finish_native_visual_question_surface(
        &self,
        painted: Option<crate::app::preview_native_gui::NativeVisualQuestionPresentation>,
        result: crate::app_ui::rendering::AppUiFrameResult,
    ) {
        let Some(presentation) = painted else {
            return;
        };
        if self.mode != AppUiMode::Workspace
            || !self.root.is_panel_active(mondrian_editor_state::state::PanelKind::Inspector)
            || !self
                .app_state
                .borrow()
                .native_visual_author_view_is_current(presentation.author_view())
        {
            presentation.dismiss();
            return;
        }
        match result {
            crate::app_ui::rendering::AppUiFrameResult::Presented {
                uploaded_resources: false,
                diagnostics,
                ..
            } if diagnostics.text_missing_glyphs == 0 => {
                presentation.presented();
            }
            crate::app_ui::rendering::AppUiFrameResult::Presented {
                uploaded_resources: true,
                diagnostics,
                ..
            } if diagnostics.text_missing_glyphs == 0 => {
                // Existing render policy requests the deterministic atlas
                // follow-up; the service remains Pending until its receipt.
            }
            _ => {
                presentation.dismiss();
            }
        }
    }

    pub(crate) fn native_audio_control_next_wake_delay(&self) -> Option<Duration> {
        (self.clap_port_preset_query.is_some()
            || self.app_state.borrow().has_native_audio_control_work())
        .then_some(Duration::from_millis(25))
    }

    fn poll_clap_port_preset_query(&mut self) -> bool {
        self.root.poll_clap_port_preset_dialog(
            &self.app_state.borrow(),
            &mut self.clap_port_preset_query,
        )
    }

    pub(crate) fn resource_inspection_next_wake_delay(&self) -> Option<Duration> {
        self.resource_inspector
            .as_ref()
            .filter(|service| service.has_work())
            .map(|_| Duration::from_millis(10))
    }

    #[cfg(test)]
    pub(crate) fn set_resource_inspection_helper_for_test(&mut self, helper: PathBuf) {
        self.resource_inspector = Some(crate::resource_inspection::PathInspectionService::new(
            helper,
        ));
    }

    fn poll_resource_inspection(&mut self) -> bool {
        let ticket = self.root.resource_inspection_ticket(&self.app_state.borrow());
        let Some(service) = self.resource_inspector.as_mut() else {
            return false;
        };
        service.cancel_except(ticket);
        let Some((ticket, outcome)) = service.poll() else {
            return false;
        };
        let action =
            self.root.finish_resource_inspection(ticket, outcome, &self.app_state.borrow());
        if let Some(action) = action
            && let Err(error) = self.dispatch_editor_action(action)
        {
            tracing::warn!(%error, "resource inspection author action failed");
        }
        true
    }

    fn poll_quiescing_project_close(&mut self) -> (bool, bool) {
        if self.quiescing_close_action.is_none() {
            return (false, false);
        }
        let close_poll = self.app_state.borrow_mut().poll_project_close();
        match close_poll {
            ProjectClosePoll::Inactive | ProjectClosePoll::Pending => (false, false),
            ProjectClosePoll::Closed => {
                let Some(action) = self.quiescing_close_action.take() else {
                    return (true, false);
                };
                self.refresh_recovery_candidates();
                self.mark_dirty();
                match action {
                    PendingCloseAction::CloseProject => (true, false),
                    PendingCloseAction::QuitApp => {
                        self.shutdown_product_services_for_quit();
                        (true, true)
                    }
                }
            }
            ProjectClosePoll::ClosedWithTeardownFailure(reason) => {
                tracing::error!(%reason, "Project closed without proven Reference Output release");
                self.quiescing_close_action = None;
                self.refresh_recovery_candidates();
                self.app_state.borrow_mut().set_status_hint(
                    AppMessage::new("status-reference-release-failed")
                        .with_text("reason", reason.clone()),
                    true,
                );
                self.mark_dirty();
                (true, false)
            }
            ProjectClosePoll::SaveRejected(reason) | ProjectClosePoll::AudioRejected(reason) => {
                tracing::warn!(%reason, "Project close admission was rejected; Project remains open");
                self.quiescing_close_action = None;
                self.waveform_service
                    .set_library(self.app_state.borrow().asset_library_handle());
                self.mark_dirty();
                (true, false)
            }
            ProjectClosePoll::Faulted(reason) => {
                tracing::error!(%reason, "asynchronous Project close failed closed");
                if let Some(action) = self.quiescing_close_action.take() {
                    self.pending_close_action = Some(action);
                    self.root.show_pending_close_dialog(action.dialog_action());
                }
                self.waveform_service
                    .set_library(self.app_state.borrow().asset_library_handle());
                self.mark_dirty();
                (true, false)
            }
        }
    }

    /// Earliest monotonic deadline for the next native resource observation.
    ///
    /// Window scheduling merges this with UI and playback timers so a fully
    /// idle editor cannot leave pressure evidence stale indefinitely.
    pub(crate) fn next_execution_resource_observation_deadline(&self) -> Instant {
        let resource_deadline =
            self.app_state.borrow().next_execution_resource_observation_deadline();
        let resource_deadline = if self.quiescing_close_action.is_some()
            || self.app_state.borrow().has_pending_project_open()
        {
            resource_deadline.min(Instant::now() + Duration::from_millis(16))
        } else {
            resource_deadline
        };
        self.root.next_notification_deadline().map_or(resource_deadline, |deadline| {
            resource_deadline.min(deadline)
        })
    }

    /// Advance active playback and refresh UI models when the visible frame changes.
    pub fn advance_playback_clock(&mut self, observed_at: Instant, bounds: Rect) -> bool {
        let (playback_changed, frame_advance) = {
            let mut state = self.app_state.borrow_mut();
            // Audio Device Clock is the authority while available. Apply its
            // latest coherent callback fact before asking the Engine to derive
            // a new frame target/deadline; otherwise callback age can mint an
            // unnecessarily expired demand that a fresh observation is not
            // allowed to extend.
            let previous_frame = state.viewer_frame();
            let previous_demand = state.pending_playback_frame_demand_identity();
            let was_playing = state.is_playing();
            let audio_result = state.pump_audio_output();
            let frame_after_audio = state.viewer_frame();
            // The pump can reanchor the mapping at its newly captured device
            // point. Sample the tick after that operation, never before it.
            let observed_at = Instant::now().max(observed_at);
            let advance = state.advance_playback_clock_at(observed_at);
            // Audio observations can already advance the Engine before tick
            // captures its own previous frame. Observe the whole owner turn,
            // otherwise those authoritative frame changes never repaint.
            let crossed_frame = state.viewer_frame() != previous_frame;
            let pending_demand = state.pending_playback_frame_demand_identity();
            let replaced_demand =
                pending_demand.is_some_and(|demand| Some(demand) != previous_demand);
            let changed = advance.requires_refresh()
                || crossed_frame
                || replaced_demand
                || was_playing != state.is_playing();
            if crossed_frame {
                tracing::trace!(
                    previous_frame,
                    frame_after_audio,
                    current_frame = state.viewer_frame(),
                    tick_frames_advanced = advance.frames_advanced,
                    "Window observed Playback frame change across audio pump and tick"
                );
            }
            if let Err(error) = audio_result {
                tracing::error!(%error, "audio output pump failed closed");
            }
            let frame_advance =
                pending_demand.filter(|_| crossed_frame).map(|demand| (demand, observed_at));
            (changed, frame_advance)
        };
        if let Some(frame_advance) = frame_advance {
            self.last_playback_frame_advance.set(Some(frame_advance));
        }
        if !playback_changed {
            return false;
        }
        {
            self.refresh_window_preview_state();
            let window_preview_state = self.window_preview_state.borrow().clone();
            let window_preview_snapshot =
                WindowPreviewSnapshot::new(&window_preview_state, self.preview_service.as_ref());
            let state = self.app_state.borrow();
            self.root
                .refresh_playback_frame_from_app_state(&state, Some(&window_preview_snapshot));
        }
        self.sync_playback_feedback_from_viewer();
        TreeWalker::layout(self.active_root_mut(), bounds);
        true
    }

    /// Absolute owner-derived Clock or bounded-priming wake.
    pub fn playback_next_wake_deadline(&self) -> Option<Instant> {
        self.app_state.borrow().playback_next_wake_deadline()
    }

    /// Whether transport currently requires the Window playback coordinator.
    pub(crate) fn is_playback_active(&self) -> bool {
        self.app_state.borrow().is_playing()
    }

    /// Whether current-frame work is pending in the Viewer Adapter.
    pub(crate) fn is_playback_frame_pending(&self) -> bool {
        self.app_state.borrow().is_playing()
            && self.playback_feedback == ViewerPlaybackFeedback::Loading
    }

    /// Project Viewer feedback and independently observe production video preroll.
    fn sync_playback_feedback_from_viewer(&mut self) -> bool {
        let raw_feedback = self.root.viewer_playback_feedback();
        // Ready and Blocked are projections of work already evaluated by
        // Preview. Payload-free Widget feedback has no demand identity and
        // must never mint or infer terminal authority for whichever demand is
        // current now.
        let feedback_changed = raw_feedback != self.playback_feedback;
        self.playback_feedback = raw_feedback;
        let transport_changed = self.observe_playback_video_preroll();
        if transport_changed {
            self.refresh_transport_state_without_preview();
        }
        feedback_changed || transport_changed
    }

    /// Drain queued widget actions through shell-local handling and `AppState`.
    pub fn drain_pending_actions(
        &mut self,
        pending_actions: &PendingUiActions,
        bounds: Rect,
        platform: &dyn PlatformService,
    ) -> AppUiShellCommands {
        let mut commands = AppUiShellCommands::default();
        let window_mode = self.mode;
        let mut actions = pending_actions.take_all();
        if self.mode == AppUiMode::Workspace && !actions.is_empty() {
            let state = self.app_state.borrow();
            actions.retain_mut(|a| super::extensions::shortcuts::bind(a, &state));
        }
        if actions.is_empty() {
            self.refresh_if_dirty(bounds);
            return commands;
        }

        let mut needs_layout = false;
        let mut actions = actions
            .into_iter()
            .map(|action| (action, None))
            .collect::<std::collections::VecDeque<_>>();
        let mut clip_menu = None;
        while let Some((action, recorded)) = actions.pop_front() {
            // Selection rebuilds the dock. Open only on the resulting model,
            // and never let a later queued input inherit this right click.
            let action = if let Some(request) = super::clip_menu::Request::decode(&action) {
                let Ok(request) = request else { continue };
                if self.mode != AppUiMode::Workspace
                    || !actions.is_empty()
                    || !self.root.clip_menu_current(&request, &self.app_state.borrow())
                {
                    continue;
                }
                let select = request.select();
                clip_menu = Some(request);
                select
            } else {
                action
            };
            if self.mode == AppUiMode::Workspace && super::extensions::is_request(&action) {
                let result =
                    self.root.extension_request(&action, &self.app_state.borrow(), platform);
                match result {
                    Ok(super::shell::ExtensionDispatch::Refresh(steps)) => {
                        for step in steps.into_iter().rev() {
                            actions.push_front((step, None));
                        }
                        self.force_model_refresh();
                    }
                    Ok(super::shell::ExtensionDispatch::Record(steps, intent)) => {
                        // Only the final authoring action owns this public
                        // intent, even when focus/workspace actions precede it.
                        let mut intent = Some(intent);
                        for step in steps.into_iter().rev() {
                            actions.push_front((step, intent.take()));
                        }
                        self.force_model_refresh();
                    }
                    Ok(super::shell::ExtensionDispatch::Local) => {}
                    Ok(super::shell::ExtensionDispatch::Ignored) => continue,
                    // A queued click on an old bitmap must not rebuild the
                    // workbench and discard edits in the replacement form.
                    Err(error) if error.is::<super::extensions::InactivePanelControl>() => {
                        tracing::debug!("inactive extension panel input ignored");
                        continue;
                    }
                    Err(error) => {
                        self.app_state.borrow_mut().set_status_hint(
                            AppMessage::new("status-shell-action-failed")
                                .with_text("err", error.to_string()),
                            true,
                        );
                    }
                }
                self.mark_dirty();
                needs_layout = true;
                continue;
            }
            if self.take_pending_close_response(&mut commands, &action) {
                if commands.quit {
                    return commands;
                }
                needs_layout = true;
                continue;
            }
            if self.take_guarded_close_or_quit(&mut commands, &action) {
                if commands.quit {
                    return commands;
                }
                needs_layout = true;
                continue;
            }
            if take_shell_window_command(&mut commands, &action) {
                continue;
            }
            if self.take_startup_action(&action, bounds, platform) {
                needs_layout = true;
                continue;
            }
            if self.take_cache_preferences_action(&action, platform) {
                needs_layout = true;
                continue;
            }
            if self.take_preferences_update(&action, bounds) {
                needs_layout = true;
                continue;
            }
            if let Action::Custom { namespace, name, payload } = &action
                && namespace == APP_SHELL_NAMESPACE
                && name == SELECT_LAYER_CURVE_CHANNEL
            {
                match serde_json::from_value::<LayerCurveChannel>(payload.clone()) {
                    Ok(channel) if self.root.set_layer_curve_channel(channel) => self.mark_dirty(),
                    Ok(_) => {}
                    Err(error) => tracing::warn!(%error, "invalid Layer curve channel selection"),
                }
                needs_layout = true;
                continue;
            }
            if self.take_asset_browser_navigation(&action, bounds) {
                needs_layout = true;
                continue;
            }
            if self.take_gallery_capture_current(&action) {
                needs_layout = true;
                continue;
            }

            let action = match super::inspector_choice::InstanceChoiceSelection::decode(&action) {
                None => action,
                Some(Ok(selection)) => {
                    let state = self.app_state.borrow();
                    let Some(author) =
                        self.root.resolve_instance_choice(selection, &state, |effect| {
                            self.presented_native_effect_frame(effect.into())
                        })
                    else {
                        // The menu was superseded before the queued click drained.
                        needs_layout = true;
                        continue;
                    };
                    author
                }
                Some(Err(error)) => {
                    tracing::warn!(%error, "invalid Inspector choice action");
                    continue;
                }
            };
            use super::clap_port_preset_dialog::{OPEN, SELECT};
            let action = match action {
                Action::Custom { namespace, name, payload }
                    if namespace == APP_SHELL_NAMESPACE && name == OPEN =>
                {
                    if window_mode == AppUiMode::Workspace && self.clap_port_preset_query.is_none()
                    {
                        match serde_json::from_value(payload) {
                            Ok(request) => match self
                                .root
                                .start_clap_port_preset_query(&self.app_state.borrow(), request)
                            {
                                Ok(query) => self.clap_port_preset_query = query,
                                Err(error) => {
                                    tracing::warn!(%error, "failed to start CLAP port preset query")
                                }
                            },
                            Err(error) => {
                                tracing::warn!(%error, "invalid CLAP port preset request")
                            }
                        }
                    }
                    needs_layout = true;
                    continue;
                }
                Action::Custom { namespace, name, payload }
                    if namespace == APP_SHELL_NAMESPACE && name == SELECT =>
                {
                    needs_layout = true;
                    let Some(action) = serde_json::from_value(payload).ok().and_then(|choice| {
                        self.root.select_clap_port_preset(&self.app_state.borrow(), choice)
                    }) else {
                        continue;
                    };
                    action
                }
                action => action,
            };

            // Resolve the gesture against the current selection before testing
            // authoring permissions. Local overlay changes only need layout.
            if self.app_state.borrow_mut().try_set_repair_preference(&action) {
                self.mark_dirty();
                needs_layout = true;
                continue;
            }
            let action =
                match self.root.try_handle_mask_editor_action(&action, &self.app_state.borrow()) {
                    None => action,
                    Some(Some(author_action)) => author_action,
                    Some(None) => {
                        needs_layout = true;
                        continue;
                    }
                };
            let action = match self.root.try_handle_resource_action(
                &action,
                &self.app_state.borrow(),
                platform,
            ) {
                Ok(crate::app_ui::resource_dialog::ResourceActionOutcome::Inspect(request)) => {
                    match std::env::current_exe() {
                        Ok(helper) => {
                            self.resource_inspector
                                .get_or_insert_with(|| {
                                    crate::resource_inspection::PathInspectionService::new(helper)
                                })
                                .submit(request.ticket, request.path);
                        }
                        Err(_) => {
                            self.root.finish_resource_inspection(
                                request.ticket,
                                crate::resource_inspection::PathInspectionOutcome::Unavailable,
                                &self.app_state.borrow(),
                            );
                        }
                    }
                    needs_layout = true;
                    continue;
                }
                Ok(crate::app_ui::resource_dialog::ResourceActionOutcome::Unhandled) => action,
                Ok(crate::app_ui::resource_dialog::ResourceActionOutcome::Handled(Some(
                    author,
                ))) => author,
                Ok(crate::app_ui::resource_dialog::ResourceActionOutcome::Handled(None)) => {
                    needs_layout = true;
                    continue;
                }
                Err(error) => {
                    tracing::warn!(%error, "resource editor action failed");
                    needs_layout = true;
                    continue;
                }
            };
            if !self.is_action_enabled(&action) {
                tracing::debug!(?action, "disabled custom UI action ignored");
                continue;
            }

            if let Action::Custom { namespace, name, payload } = &action
                && namespace == APP_SHELL_NAMESPACE
                && name == crate::app::clip_analysis::qualifier_pick::ACTION
            {
                let mut state = self.app_state.borrow_mut();
                if let Ok(pick) = serde_json::from_value(payload.clone())
                    && let Err(error) = state.start_qualifier_pick(pick)
                {
                    state.set_status_hint(
                        AppMessage::new("viewer-qualifier-failed")
                            .with_text("err", error.to_string()),
                        true,
                    );
                }
                self.mark_dirty();
                needs_layout = true;
                continue;
            }
            let action = match action {
                Action::Custom { namespace, name, .. }
                    if namespace == APP_SHELL_NAMESPACE
                        && super::project_prompt::is_command(&name) =>
                {
                    needs_layout = true;
                    let Some(resolved) =
                        self.root.project_prompt_action(&name, &self.app_state.borrow())
                    else {
                        continue;
                    };
                    resolved
                }
                action => action,
            };
            let workspace_before = self.root.workspace_preset();
            let cache_page_before = self.root.cache_preferences_open();
            let current_project_path =
                self.app_state.borrow().current_project_path().map(std::path::Path::to_path_buf);
            let action = match self.root.try_handle_shell_action(
                action,
                platform,
                current_project_path.as_deref(),
            ) {
                Ok(Some(action)) => {
                    self.persist_root_workspace_change(workspace_before);
                    action
                }
                Ok(None) => {
                    self.persist_root_workspace_change(workspace_before);
                    if !cache_page_before && self.root.cache_preferences_open() {
                        self.refresh_cache_preferences(true);
                    }
                    // Shell actions can mount a previously closed extension
                    // without rebuilding the authoring models.
                    self.root.refresh_extension_cursor(&self.app_state.borrow(), true);
                    needs_layout = true;
                    continue;
                }
                Err(err) => {
                    tracing::warn!("custom UI shell action failed: {err}");
                    self.app_state.borrow_mut().set_status_hint(
                        AppMessage::new("status-shell-action-failed")
                            .with_text("err", err.to_string()),
                        true,
                    );
                    self.mark_dirty();
                    needs_layout = true;
                    continue;
                }
            };

            if !self.is_action_enabled(&action) {
                tracing::debug!(?action, "disabled resolved custom UI action ignored");
                continue;
            }
            tracing::debug!(?action, "custom UI action");
            let parameter_gesture_action =
                crate::app::parameter_gesture::ParameterGestureAction::decode(&action)
                    .ok()
                    .flatten();
            if self.inspector_native_parameter_action_blocked(
                &action,
                parameter_gesture_action.as_ref(),
            ) {
                self.cancel_disabled_inspector_gesture();
                needs_layout = true;
                continue;
            }
            let parameter_gesture = parameter_gesture_action.is_some();
            let begins_parameter_gesture = matches!(
                parameter_gesture_action,
                Some(
                    crate::app::parameter_gesture::ParameterGestureAction::Begin { .. }
                        | crate::app::parameter_gesture::ParameterGestureAction::BeginCurve { .. }
                )
            );
            let ends_parameter_gesture = match &parameter_gesture_action {
                Some(
                    crate::app::parameter_gesture::ParameterGestureAction::Finish { gesture_id }
                    | crate::app::parameter_gesture::ParameterGestureAction::Cancel { gesture_id },
                ) => self.app_state.borrow().parameter_gesture_owns(*gesture_id),
                _ => false,
            };
            let generation_before = self
                .app_state
                .borrow()
                .authoring
                .as_ref()
                .map(mondrian_editor_state::AuthoringSession::author_generation);
            let source_before = self.app_state.borrow().source_monitor_id();
            let lightweight_transport_refresh =
                action_prefers_transport_refresh_without_preview(&action);
            use super::extensions::macro_recording::{GestureEvent, Intent, RecordedEdit};
            let recording = self.root.recording_macro();
            let recorded = recorded.or_else(|| {
                if recording {
                    RecordedEdit::editor_action(&action, &self.app_state.borrow())
                        .map(Intent::Replay)
                } else {
                    None
                }
            });
            let gesture = if recording {
                parameter_gesture_action
                    .as_ref()
                    .and_then(|action| GestureEvent::from_action(action, &self.app_state.borrow()))
            } else {
                None
            };
            // External effects are deliberately absent from generated source.
            let unsupported = matches!(
                &action,
                Action::SaveProject
                    | Action::SaveProjectAs(_)
                    | Action::ImportMedia(_)
                    | Action::Copy
                    | Action::Cut
                    | Action::Paste
            );
            match self.dispatch_editor_action(action) {
                Ok(()) if recording => {
                    let state = self.app_state.borrow();
                    let changed = state
                        .authoring
                        .as_ref()
                        .map(mondrian_editor_state::AuthoringSession::author_generation)
                        != generation_before;
                    if let Some(event) = gesture {
                        self.root.observe_macro_gesture(event, &state, changed);
                    } else {
                        self.root.observe_macro_action(recorded, &state, changed, unsupported);
                    }
                }
                Ok(()) => {}
                Err(err) => {
                    clip_menu = None;
                    tracing::warn!("custom UI action failed: {err}");
                    if parameter_gesture {
                        self.force_model_refresh();
                    }
                }
            }
            if begins_parameter_gesture && !self.app_state.borrow().parameter_gesture_is_current() {
                // A rejected start still owns a locally captured stale control.
                self.force_model_refresh();
            }
            let transport_intent = self.app_state.borrow().preview_transport_intent();
            self.preview_service.synchronize_transport_intent(transport_intent);
            if lightweight_transport_refresh
                && source_before == self.app_state.borrow().source_monitor_id()
            {
                self.refresh_transport_intent_without_preview();
            } else if !parameter_gesture
                || ends_parameter_gesture
                || self
                    .app_state
                    .borrow()
                    .authoring
                    .as_ref()
                    .map(mondrian_editor_state::AuthoringSession::author_generation)
                    != generation_before
            {
                self.mark_dirty();
            }
            needs_layout = true;
        }

        self.refresh_if_dirty(bounds);
        if needs_layout && self.mode == window_mode {
            TreeWalker::layout(self.active_root_mut(), bounds);
            if let Some(request) = clip_menu
                && self.model_refresh.get() == ModelRefresh::Clean
            {
                self.root.show_clip_menu(request, &self.app_state.borrow());
            }
        }
        commands
    }

    fn refresh_transport_state_without_preview(&mut self) {
        let state = self.app_state.borrow();
        self.root.refresh_playback_frame_from_app_state(&state, None);
    }

    fn refresh_transport_intent_without_preview(&mut self) {
        self.mark_window_preview_pending();
        let state = self.app_state.borrow();
        self.root.refresh_transport_intent_from_app_state(&state);
    }

    fn is_action_enabled(&self, action: &Action) -> bool {
        app_state_action_enabled(action, &self.app_state.borrow())
    }

    fn take_gallery_capture_current(&self, action: &Action) -> bool {
        let Action::Custom { namespace, name, .. } = action else {
            return false;
        };
        if namespace != APP_SHELL_NAMESPACE || name != APP_SHELL_GALLERY_CAPTURE_CURRENT {
            return false;
        }
        if !self.app_state.borrow().has_open_project() {
            self.app_state
                .borrow_mut()
                .set_status_hint(AppMessage::new("status-gallery-no-viewer"), true);
            return true;
        }
        let name = format!(
            "Still {}",
            self.app_state
                .borrow()
                .project_gallery()
                .map_or(1, |gallery| gallery.stills.len() + 1)
        );
        if let Some(payload) = self.preview_service.gallery_capture_payload(name.clone()) {
            let action = crate::app::ui_actions::gallery_capture_still_action(payload);
            let result = self.app_state.borrow_mut().dispatch_action(action);
            match result {
                Ok(()) => {
                    self.app_state
                        .borrow_mut()
                        .set_status_hint(AppMessage::new("status-gallery-captured"), false);
                    self.preview_service.clear_viewer_cpu_fallback();
                }
                Err(error) => self.app_state.borrow_mut().set_status_hint(
                    AppMessage::new("status-gallery-capture-failed")
                        .with_text("error", error.to_string()),
                    true,
                ),
            }
            self.mark_dirty();
        } else {
            self.pending_gallery_capture_name.borrow_mut().replace(name);
            self.preview_service.request_viewer_cpu_fallback(
                "Gallery Still requires exact working-linear evidence",
            );
            self.app_state
                .borrow_mut()
                .set_status_hint(AppMessage::new("status-gallery-preparing"), false);
            self.mark_dirty();
        }
        true
    }

    fn complete_pending_gallery_capture(&self) {
        let Some(name) = self.pending_gallery_capture_name.borrow().clone() else {
            return;
        };
        let Some(payload) = self.preview_service.gallery_capture_payload(name) else {
            return;
        };
        self.pending_gallery_capture_name.borrow_mut().take();
        let action = crate::app::ui_actions::gallery_capture_still_action(payload);
        let result = self.app_state.borrow_mut().dispatch_action(action);
        match result {
            Ok(()) => {
                self.app_state
                    .borrow_mut()
                    .set_status_hint(AppMessage::new("status-gallery-captured"), false);
                self.preview_service.clear_viewer_cpu_fallback();
            }
            Err(error) => self.app_state.borrow_mut().set_status_hint(
                AppMessage::new("status-gallery-capture-failed")
                    .with_text("error", error.to_string()),
                true,
            ),
        }
        self.mark_dirty();
    }

    pub fn sync_workspace_layout_from_root(&mut self) {
        if self.mode != AppUiMode::Workspace {
            return;
        }
        if self.root.sync_custom_workspace_layout_from_dock()
            || self.preferences.floating_tools != self.root.floating_layouts()
            || &self.preferences.named_workspaces != self.root.named_workspaces()
        {
            self.persist_workspace_preferences_from_root();
        }
    }

    fn persist_root_workspace_change(&mut self, previous: WorkspacePreset) {
        let current = self.root.workspace_preset();
        if current != previous
            || self.preferences.floating_tools != self.root.floating_layouts()
            || self.preferences.custom_workspace_layout
                != self.root.custom_workspace_layout().cloned()
            || &self.preferences.named_workspaces != self.root.named_workspaces()
        {
            self.persist_workspace_preferences_from_root();
        }
    }

    fn persist_workspace_preferences_from_root(&mut self) {
        let preset = self.root.workspace_preset();
        let custom_workspace_layout = self.root.custom_workspace_layout().cloned();
        let named_workspaces = self.root.named_workspaces().clone();
        let floating_tools = self.root.floating_layouts();
        if self.preferences.workspace_preset == preset
            && self.preferences.floating_tools == floating_tools
            && self.preferences.custom_workspace_layout == custom_workspace_layout
            && self.preferences.named_workspaces == named_workspaces
        {
            return;
        }
        self.preferences.workspace_preset = preset;
        self.preferences.floating_tools = floating_tools;
        self.preferences.custom_workspace_layout = custom_workspace_layout;
        self.preferences.named_workspaces = named_workspaces;
        if let Err(err) = persist_app_ui_preferences_to(&self.preferences_path, &self.preferences) {
            tracing::warn!("failed to persist app UI workspace preference: {err}");
            self.app_state.borrow_mut().set_status_hint(
                AppMessage::new("status-workspace-save-failed").with_text("err", err.to_string()),
                true,
            );
            self.mark_dirty();
        }
    }

    fn take_startup_action(
        &mut self,
        action: &Action,
        bounds: Rect,
        platform: &dyn PlatformService,
    ) -> bool {
        if self.mode != AppUiMode::Startup {
            return false;
        }

        if is_startup_local_shell_action(action) {
            match self.startup.try_handle_shell_action(action.clone(), platform) {
                Ok(Some(resolved)) => {
                    if let Err(err) = self.dispatch_editor_action(resolved) {
                        tracing::warn!("startup local action failed: {err}");
                    }
                    self.mark_dirty();
                    self.refresh_if_dirty(bounds);
                }
                Ok(None) => {
                    TreeWalker::layout(self.active_root_mut(), bounds);
                }
                Err(err) => {
                    tracing::warn!("startup local shell action failed: {err}");
                    self.app_state.borrow_mut().set_status_hint(
                        AppMessage::new("status-startup-action-failed")
                            .with_text("err", err.to_string()),
                        true,
                    );
                    self.mark_dirty();
                }
            }
            return true;
        }

        if !is_startup_project_action(action) {
            return false;
        }

        let locale =
            self.preferences.locale_preference.resolve(sys_locale::get_locale().as_deref());
        let localizer = Localizer::new(locale).expect("bundled UI catalogs must be valid");
        match try_resolve_app_shell_action(action.clone(), platform, None, &localizer) {
            Ok(Some(resolved)) => {
                if let Err(err) = self.dispatch_editor_action(resolved) {
                    tracing::warn!("startup action failed: {err}");
                }
                self.mark_dirty();
                self.refresh_if_dirty(bounds);
            }
            Ok(None) => {}
            Err(err) => {
                tracing::warn!("startup shell action failed: {err}");
                self.app_state.borrow_mut().set_status_hint(
                    AppMessage::new("status-startup-action-failed")
                        .with_text("err", err.to_string()),
                    true,
                );
                self.mark_dirty();
            }
        }
        true
    }

    fn dispatch_editor_action(&mut self, action: Action) -> mondrian_core::Result<()> {
        let previous = self.app_state.borrow().status_publication_id();
        match self.begin_openfx_state_command(&action) {
            Ok(true) => Ok(()),
            Ok(false) => self.dispatch_settled_editor_action(action),
            Err(error) => {
                self.set_unreported_action_error_status(previous, &error);
                Err(error)
            }
        }
    }

    fn dispatch_settled_editor_action(&mut self, action: Action) -> mondrian_core::Result<()> {
        let product_action = ProductAction::decode_external(&action);
        let refresh_recovery_after_failure = matches!(
            &product_action,
            Ok(Some(ProductAction::Project(
                ProjectProductAction::RecoverFromAutosave(_)
            )))
        );
        let installed_plugin = match product_action {
            Ok(Some(ProductAction::Audio(AudioProductAction::InstallClapLibrary(payload)))) => {
                Some(NativeAudioPluginSelection {
                    format: NativeAudioPluginFormat::Clap,
                    path: payload.path,
                })
            }
            Ok(Some(ProductAction::Audio(AudioProductAction::InstallVst3Plugin(payload)))) => {
                Some(NativeAudioPluginSelection {
                    format: NativeAudioPluginFormat::Vst3,
                    path: payload.path,
                })
            }
            _ => None,
        };
        let previous_project_path =
            self.app_state.borrow().current_project_path().map(std::path::Path::to_path_buf);
        let previous_publication = self.app_state.borrow().status_publication_id();
        let result = self.app_state.borrow_mut().dispatch_action(action);
        if result.is_ok() {
            let had_installed_plugin = installed_plugin.is_some();
            if let Some(selection) = installed_plugin {
                let canonical_path =
                    std::fs::canonicalize(&selection.path).unwrap_or(selection.path);
                self.preferences.record_native_audio_plugin(selection.format, canonical_path);
            }
            if had_installed_plugin
                && let Err(error) =
                    persist_app_ui_preferences_to(&self.preferences_path, &self.preferences)
            {
                tracing::warn!(%error, "failed to save selected native plugin");
                self.app_state.borrow_mut().set_status_hint(
                    AppMessage::new("status-plugin-preferences-failed")
                        .with_text("error", error.to_string()),
                    true,
                );
            }
            let current_project_path =
                self.app_state.borrow().current_project_path().map(std::path::Path::to_path_buf);
            // Recovery choices are consumed by Welcome. Closing the Project
            // refreshes them before returning there; Open and Save As do not
            // need to scan every other Project's runtime while in Workspace.
            if current_project_path != previous_project_path
                && let Some(path) = current_project_path
            {
                self.record_recent_project(path);
            }
        } else if let Err(err) = &result {
            self.set_unreported_action_error_status(previous_publication, err);
            if refresh_recovery_after_failure {
                self.refresh_recovery_candidates();
            }
        }
        result
    }

    fn set_unreported_action_error_status(
        &self,
        previous_publication: crate::app::StatusPublicationId,
        err: &mondrian_core::MondrianError,
    ) {
        let mut state = self.app_state.borrow_mut();
        let has_new_error = state.status_hint().is_some_and(|(_, is_error)| *is_error)
            && state.status_publication_id() != previous_publication;
        if !has_new_error {
            state.set_status_hint(
                AppMessage::new("status-action-failed")
                    .with_message("err", AppMessage::from_error(err)),
                true,
            );
        }
    }

    fn record_recent_project(&mut self, project_file: PathBuf) {
        self.preferences.record_recent_project(project_file);
        self.sync_startup_recent_projects();
        if let Err(err) = persist_app_ui_preferences_to(&self.preferences_path, &self.preferences) {
            tracing::warn!("failed to persist app UI recent projects: {err}");
            self.app_state.borrow_mut().set_status_hint(
                AppMessage::new("status-recent-save-failed").with_text("err", err.to_string()),
                true,
            );
            self.mark_dirty();
        }
    }

    fn sync_startup_recent_projects(&mut self) {
        self.startup
            .set_recent_projects(startup_recent_projects_from_preferences(&self.preferences));
    }

    fn refresh_recovery_candidates(&mut self) {
        self.recovery_candidates = discover_crash_recovery_candidates();
        self.startup.set_recovery_projects(startup_recovery_projects_from_candidates(
            &self.recovery_candidates,
        ));
    }

    fn cache_policy_path(&self) -> std::io::Result<std::path::PathBuf> {
        self.preferences_path
            .parent()
            .and_then(crate::app::preview_cache_policy::policy_path_in)
            .ok_or_else(|| std::io::Error::other("no absolute preferences directory available"))
    }

    fn refresh_cache_preferences(&mut self, reload_saved: bool) -> bool {
        if !self.root.cache_preferences_open() {
            return false;
        }
        let mut model = self.root.cache_preferences_model();
        if reload_saved || model.saved.is_none() {
            model.saved = Some(
                self.cache_policy_path()
                    .and_then(|path| crate::app::preview_cache_policy::read_policy(&path))
                    .map_err(|error| error.to_string()),
            );
            model.error = None;
        }
        model.runtime = self.preview_service.preview_cache_status();
        self.root.set_cache_preferences_model(model)
    }

    fn take_cache_preferences_action(
        &mut self,
        action: &Action,
        platform: &dyn mondrian_platform::PlatformService,
    ) -> bool {
        use crate::app::preview_cache_policy::{
            read_policy, update_policy, PreviewCachePolicyChange,
        };
        use crate::app::ui_actions::{
            PreviewCachePreferencesAction, APP_SHELL_PREVIEW_CACHE_PREFERENCES,
        };
        let Action::Custom { namespace, name, payload } = action else {
            return false;
        };
        if namespace != APP_SHELL_NAMESPACE || name != APP_SHELL_PREVIEW_CACHE_PREFERENCES {
            return false;
        }
        if !self.root.cache_preferences_open() {
            return true;
        }
        let mut model = self.root.cache_preferences_model();
        model.error = None;
        let intent = serde_json::from_value::<PreviewCachePreferencesAction>(payload.clone());
        let change = match intent {
            Ok(PreviewCachePreferencesAction::Change(change)) => Some(change),
            Ok(PreviewCachePreferencesAction::Clear) => {
                self.preview_service.request_preview_cache_clear();
                None
            }
            Ok(PreviewCachePreferencesAction::BrowseDirectory) => {
                let locale =
                    self.preferences.locale_preference.resolve(sys_locale::get_locale().as_deref());
                let localizer =
                    crate::app_ui::localization::Localizer::new(locale).expect("bundled UI locale");
                match platform.open_folder_dialog(&localizer.text("preferences-cache-browse")) {
                    Ok(mondrian_platform::FileDialogOutcome::Selected(path)) => {
                        Some(PreviewCachePolicyChange::Directory(Some(path)))
                    }
                    Ok(mondrian_platform::FileDialogOutcome::Cancelled) => None,
                    Err(error) => {
                        model.error = Some(error.to_string());
                        None
                    }
                }
            }
            Err(error) => {
                model.error = Some(error.to_string());
                None
            }
        };
        if let Some(change) = change {
            match self.cache_policy_path() {
                Ok(path) => match update_policy(&path, change) {
                    Ok(saved) => model.saved = Some(Ok(saved)),
                    Err(error) => {
                        model.error = Some(error.to_string());
                        model.saved = Some(read_policy(&path).map_err(|error| error.to_string()));
                    }
                },
                Err(error) => model.error = Some(error.to_string()),
            }
        }
        model.runtime = self.preview_service.preview_cache_status();
        self.root.set_cache_preferences_model(model);
        true
    }

    fn take_preferences_update(&mut self, action: &Action, bounds: Rect) -> bool {
        let Some(result) = parse_preferences_update(action) else {
            return false;
        };
        match result {
            Ok(update) => {
                match update {
                    PreferencesUpdate::Theme(payload) => {
                        self.preferences.theme_preference = payload.preference;
                        set_theme_preset(
                            self.preferences.theme_preference.resolve(self.system_theme_preset),
                        );
                    }
                    PreferencesUpdate::Locale(payload) => {
                        self.preferences.locale_preference = payload.preference;
                        self.startup.set_locale(
                            payload.preference.resolve(sys_locale::get_locale().as_deref()),
                        );
                    }
                    PreferencesUpdate::InspectorScaleLinked(linked) => {
                        self.preferences.inspector_scale_linked = linked;
                    }
                    PreferencesUpdate::WaveformDisplay(payload) => {
                        self.preferences.waveform_display = payload.mode;
                    }
                    PreferencesUpdate::ViewerBackground(payload) => {
                        self.preferences.viewer_canvas_background = payload.background;
                    }
                    PreferencesUpdate::VideoScopes(payload) => {
                        self.preferences.video_scopes = payload.settings;
                        self.preview_service.set_viewer_signal_monitoring(
                            payload.settings.tap,
                            payload.settings.monitoring,
                        );
                    }
                    PreferencesUpdate::AudioOutputDevice(payload) => {
                        self.preferences.audio_output_device = payload.selection.clone();
                        self.app_state
                            .borrow()
                            .set_audio_output_device_selection(payload.selection);
                    }
                    PreferencesUpdate::AudioOutputLayout(layout) => {
                        self.preferences.audio_output_layout = layout;
                    }
                    PreferencesUpdate::DisplayManagement(payload) => {
                        self.preferences.display_management = payload.policy.clone();
                        self.app_state.borrow_mut().set_viewer_display_management(payload.policy);
                    }
                    PreferencesUpdate::RefreshAudioOutputDevices => {
                        self.audio_device_catalog.request_refresh();
                        self.root.set_audio_output_device_catalog(
                            self.audio_device_catalog.state().clone(),
                        );
                        TreeWalker::layout(&mut self.root, bounds);
                        return true;
                    }
                    PreferencesUpdate::ShortcutDisabled(payload) => {
                        if !is_known_shortcut_id(&payload.id) {
                            self.app_state.borrow_mut().set_status_hint(
                                AppMessage::new("status-shortcut-preference-invalid"),
                                true,
                            );
                            self.mark_dirty();
                            return true;
                        }
                        self.preferences.shortcut_overrides.retain(|entry| entry.id != payload.id);
                        self.preferences
                            .shortcut_overrides
                            .push(AppUiShortcutOverride { id: payload.id, binding: None });
                    }
                    PreferencesUpdate::ShortcutReset(payload) => {
                        self.preferences.shortcut_overrides.retain(|entry| entry.id != payload.id);
                    }
                    PreferencesUpdate::ShortcutRebound(payload) => {
                        if !is_known_shortcut_id(&payload.id) {
                            self.app_state.borrow_mut().set_status_hint(
                                AppMessage::new("status-shortcut-preference-invalid"),
                                true,
                            );
                            self.mark_dirty();
                            return true;
                        }
                        let Some(key) = AppUiShortcutKey::from_preference_name(&payload.key) else {
                            self.app_state.borrow_mut().set_status_hint(
                                AppMessage::new("status-shortcut-key-invalid"),
                                true,
                            );
                            self.mark_dirty();
                            return true;
                        };
                        apply_shortcut_rebind(
                            &mut self.preferences.shortcut_overrides,
                            payload.id,
                            AppUiShortcutBinding {
                                key,
                                ctrl: payload.ctrl,
                                alt: payload.alt,
                                shift: payload.shift,
                                meta: payload.meta,
                            },
                        );
                    }
                }
                if let Err(err) =
                    persist_app_ui_preferences_to(&self.preferences_path, &self.preferences)
                {
                    tracing::warn!("failed to persist app UI preferences: {err}");
                    self.app_state.borrow_mut().set_status_hint(
                        AppMessage::new("status-preferences-save-failed")
                            .with_text("err", err.to_string()),
                        true,
                    );
                }
                self.refresh_window_preview_state();
                self.refresh_root_models();
                TreeWalker::layout(&mut self.root, bounds);
                true
            }
            Err(err) => {
                tracing::warn!("invalid app UI preferences action: {err}");
                self.app_state.borrow_mut().set_status_hint(
                    AppMessage::new("status-preferences-action-failed")
                        .with_text("err", err.to_string()),
                    true,
                );
                self.mark_dirty();
                true
            }
        }
    }

    fn take_asset_browser_navigation(&mut self, action: &Action, bounds: Rect) -> bool {
        let Some(result) = parse_asset_browser_navigation(action) else {
            return false;
        };
        match result {
            Ok(payload) => {
                let folder_id = self.valid_asset_folder_id(payload.folder_id);
                self.root.set_asset_folder_id(folder_id);
                self.refresh_window_preview_state();
                self.refresh_root_models();
                TreeWalker::layout(&mut self.root, bounds);
                true
            }
            Err(err) => {
                tracing::warn!("invalid app UI asset browser action: {err}");
                self.app_state.borrow_mut().set_status_hint(
                    AppMessage::new("status-asset-browser-action-failed")
                        .with_text("err", err.to_string()),
                    true,
                );
                self.mark_dirty();
                true
            }
        }
    }

    fn valid_asset_folder_id(&self, folder_id: Option<String>) -> Option<String> {
        let folder_id = folder_id?;
        let exists = {
            let app_state = self.app_state.borrow();
            app_state
                .asset_library()
                .and_then(|library| match library.list_folders() {
                    Ok(folders) => Some(folders.iter().any(|folder| folder.id == folder_id)),
                    Err(err) => {
                        tracing::warn!("failed to list asset folders for navigation: {err}");
                        None
                    }
                })
                .unwrap_or(false)
        };
        exists.then_some(folder_id)
    }

    fn normalize_asset_folder_selection(&mut self) {
        let current = self.root.asset_folder_id().map(str::to_owned);
        let valid = self.valid_asset_folder_id(current.clone());
        if valid != current {
            self.root.set_asset_folder_id(valid);
        }
    }

    fn take_guarded_close_or_quit(
        &mut self,
        commands: &mut AppUiShellCommands,
        action: &Action,
    ) -> bool {
        let Some(pending) = close_request_from_action(action) else {
            return false;
        };
        // An issued publication outlives project edits, but normal app exit
        // must not abandon an in-flight publication or its terminal status.
        if pending == PendingCloseAction::QuitApp {
            // A cancelled paste no longer owns UI state, but its OS handle
            // must close before the desktop event loop exits.
            let pending_io = if self.root.has_extension_save() {
                Some("status-extension-saving")
            } else if self.root.has_extension_copy() || super::extensions::clipboard_busy() {
                Some("status-extension-clipboard-busy")
            } else {
                None
            };
            if let Some(message) = pending_io {
                self.app_state.borrow_mut().set_status_hint(AppMessage::new(message), false);
                self.mark_dirty();
                return true;
            }
        }
        if self.quiescing_close_action.is_some() {
            return true;
        }
        self.preview_service.cancel_all_work_for_lifecycle();

        let has_unsaved_changes = self.app_state.borrow().has_unsaved_project_changes();
        if has_unsaved_changes {
            self.pending_close_action = Some(pending);
            self.root.show_pending_close_dialog(pending.dialog_action());
            return true;
        }

        self.execute_pending_close_action(commands, pending, None);
        true
    }

    fn take_pending_close_response(
        &mut self,
        commands: &mut AppUiShellCommands,
        action: &Action,
    ) -> bool {
        let Action::Custom { namespace, name, .. } = action else {
            return false;
        };
        if namespace != APP_SHELL_NAMESPACE {
            return false;
        }

        match name.as_str() {
            APP_SHELL_PENDING_CLOSE_SAVE_CONTINUE => {
                let Some(pending) = self.pending_close_action else {
                    self.root.close_pending_close_dialog();
                    return true;
                };
                // Queue the save and immediately place a FIFO close barrier
                // behind it. The barrier, not a UI-thread wait loop, proves
                // the save has published and released its heavy ownership.
                let save_request = match self.app_state.borrow_mut().request_project_save() {
                    Ok(request_id) => request_id,
                    Err(err) => {
                        tracing::warn!("closing project after save failed: {err}");
                        self.app_state.borrow_mut().set_status_hint(
                            AppMessage::new("status-save-failed")
                                .with_text("error", err.to_string()),
                            true,
                        );
                        self.mark_dirty();
                        return true;
                    }
                };
                self.pending_close_action = None;
                self.root.close_pending_close_dialog();
                self.execute_pending_close_action(commands, pending, Some(save_request));
                true
            }
            APP_SHELL_PENDING_CLOSE_DISCARD => {
                let Some(pending) = self.pending_close_action.take() else {
                    self.root.close_pending_close_dialog();
                    return true;
                };
                self.root.close_pending_close_dialog();
                self.execute_pending_close_action(commands, pending, None);
                true
            }
            APP_SHELL_PENDING_CLOSE_CANCEL => {
                self.pending_close_action = None;
                self.root.close_pending_close_dialog();
                true
            }
            _ => false,
        }
    }

    fn execute_pending_close_action(
        &mut self,
        commands: &mut AppUiShellCommands,
        pending: PendingCloseAction,
        required_save: Option<crate::app::ProjectPersistenceRequestId>,
    ) {
        if self.quiescing_close_action.is_some() {
            return;
        }
        self.preview_service.cancel_all_work_for_lifecycle();
        self.waveform_service.set_library(None);
        if self.app_state.borrow().has_project_close_fault() {
            let forced = self.app_state.borrow_mut().force_close_project_after_fault();
            match forced {
                Ok(()) => {
                    self.pending_close_action = None;
                    self.root.close_pending_close_dialog();
                    if pending == PendingCloseAction::QuitApp {
                        self.shutdown_product_services_for_quit();
                        commands.quit = true;
                    } else {
                        self.refresh_recovery_candidates();
                        self.mark_dirty();
                    }
                }
                Err(err) => {
                    if !self.app_state.borrow().has_project_close_fault() {
                        self.pending_close_action = None;
                        self.root.close_pending_close_dialog();
                        self.refresh_recovery_candidates();
                        self.app_state.borrow_mut().set_status_hint(
                            AppMessage::new("status-reference-release-failed")
                                .with_text("reason", err.to_string()),
                            true,
                        );
                        self.mark_dirty();
                        return;
                    }
                    self.waveform_service
                        .set_library(self.app_state.borrow().asset_library_handle());
                    self.app_state.borrow_mut().set_status_hint(
                        AppMessage::new("status-close-abandon-failed")
                            .with_text("err", err.to_string()),
                        true,
                    );
                    self.mark_dirty();
                }
            }
            return;
        }
        let close_start = match required_save {
            Some(request_id) => {
                self.app_state.borrow_mut().begin_project_close_after_save(request_id)
            }
            None => self.app_state.borrow_mut().begin_project_close(),
        };
        match close_start {
            Ok(true) => {
                self.quiescing_close_action = Some(pending);
                self.mark_dirty();
            }
            Ok(false) => {
                if pending == PendingCloseAction::QuitApp {
                    self.shutdown_product_services_for_quit();
                    commands.quit = true;
                } else {
                    self.refresh_recovery_candidates();
                    self.mark_dirty();
                }
            }
            Err(err) => {
                tracing::warn!("guarded Project close failed to start: {err}");
                self.waveform_service
                    .set_library(self.app_state.borrow().asset_library_handle());
                self.app_state.borrow_mut().set_status_hint(
                    AppMessage::new("status-close-start-failed").with_text("err", err.to_string()),
                    true,
                );
                self.mark_dirty();
            }
        }
    }

    fn begin_auxiliary_services_shutdown(&mut self) {
        self.root.cancel_extension_job();
        self.waveform_service.begin_shutdown();
        self.asset_thumbnails.begin_shutdown();
        self.audio_device_catalog.begin_shutdown();
        self.app_state.get_mut().cancel_native_audio_catalog_restore();
        if let Some(query) = &self.clap_port_preset_query {
            query.cancel();
        }
    }

    fn shutdown_product_services_for_quit(&mut self) {
        #[cfg(not(test))]
        super::window::arm_process_exit_watchdog();
        self.preview_service.begin_endurance_shutdown();
        self.begin_auxiliary_services_shutdown();
        // The Window transaction performs the sole bounded wait after native
        // event-loop admission stops. Keeping this hook begin-only prevents a
        // nested deadline from consuming or hiding the final typed receipt.
    }
}

/// Typed consuming closure for the execution services owned by one Window Host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct AppUiServiceShutdownEvidence {
    pub(crate) preview: PreviewRuntimeShutdownEvidence,
    pub(crate) auxiliary: AppUiAuxiliaryShutdownEvidence,
}

impl AppUiServiceShutdownEvidence {
    pub(crate) fn all_resources_released(self) -> bool {
        self.preview.all_workers_terminated() && self.auxiliary.all_resources_released()
    }
}

/// Exact auxiliary owner receipts shared by ordinary quit and validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct AppUiAuxiliaryShutdownEvidence {
    waveform: AudioWaveformShutdownEvidence,
    thumbnails: Result<
        crate::app::thumbnail_service::ThumbnailShutdownEvidence,
        crate::app::thumbnail_service::ThumbnailShutdownUnavailable,
    >,
    catalog: crate::app_ui::audio_device_catalog::AudioDeviceCatalogShutdownEvidence,
    clap_port_preset_query_joined: bool,
    native_audio_discovery_joined: bool,
}

impl AppUiAuxiliaryShutdownEvidence {
    fn all_resources_released(self) -> bool {
        self.waveform.all_resources_released()
            && self.thumbnails.is_ok_and(|receipt| receipt.all_resources_released())
            && self.catalog.all_resources_released()
            && self.clap_port_preset_query_joined
            && self.native_audio_discovery_joined
    }
}

fn close_auxiliary_services_until(
    waveform: &AudioWaveformService,
    thumbnails: &AssetThumbnailAdapter,
    catalog: &mut AudioOutputDeviceCatalogAdapter,
    clap_port_preset_query: Option<&mut super::clap_port_preset_dialog::PresetQuery>,
    state: &mut AppState,
    deadline: Instant,
) -> AppUiAuxiliaryShutdownEvidence {
    AppUiAuxiliaryShutdownEvidence {
        waveform: waveform.shutdown_until(deadline),
        thumbnails: thumbnails.shutdown_until(deadline),
        catalog: catalog.shutdown_until(deadline),
        clap_port_preset_query_joined: clap_port_preset_query
            .is_none_or(|query| query.finish_until(deadline)),
        native_audio_discovery_joined: state.finish_native_audio_catalog_restore_until(deadline),
    }
}

// Report a settled Viewer whose existing presentation no longer matches the new scale.
fn apply_execution_resource_policy(
    state: &AppState,
    thumbnails: &AssetThumbnailAdapter,
    waveforms: &AudioWaveformService,
    preview: &WindowPreviewAdapter,
) -> bool {
    let thumbnail = thumbnails.diagnostics();
    let waveform = waveforms.diagnostics();
    let decision = state.coordinate_execution_resource_decision(ExternalExecutionResourceDemand {
        thumbnail: ExecutionDomainDemand {
            queued: thumbnail.queued_requests,
            running: thumbnail.running_requests,
            user_initiated: 0,
            terminal_generation: thumbnail
                .completions
                .saturating_add(thumbnail.failures)
                .saturating_add(thumbnail.cancellations)
                .saturating_add(thumbnail.superseded),
        },
        waveform: ExecutionDomainDemand {
            queued: waveform.queued_sources,
            running: waveform.running_sources,
            user_initiated: 0,
            terminal_generation: waveform
                .completions
                .saturating_add(waveform.failures)
                .saturating_add(waveform.cancellations)
                .saturating_add(waveform.superseded_completions),
        },
    });
    let closing = decision.heavy_slots.domains_to_close();
    if closing
        .contains(crate::app::execution_resource_slots::ExecutionResourceSlotDomain::Thumbnail)
    {
        let mut closed = decision.thumbnail;
        closed.dispatch_enabled = false;
        thumbnails.apply_resource_decision(&closed);
        let acknowledged = state.acknowledge_external_execution_resource_domain_closed(
            &decision,
            crate::app::execution_resource_slots::ExecutionResourceSlotDomain::Thumbnail,
        );
        debug_assert!(
            acknowledged,
            "Thumbnail close acknowledgement lost its transition"
        );
    }
    if closing.contains(crate::app::execution_resource_slots::ExecutionResourceSlotDomain::Waveform)
    {
        waveforms.set_resource_policy(
            decision.waveform.automatic_admission_enabled,
            false,
            decision.waveform.cache_budget_bytes,
        );
        let acknowledged = state.acknowledge_external_execution_resource_domain_closed(
            &decision,
            crate::app::execution_resource_slots::ExecutionResourceSlotDomain::Waveform,
        );
        debug_assert!(
            acknowledged,
            "Waveform close acknowledgement lost its transition"
        );
    }
    state.apply_internal_execution_resource_projection(&decision);
    thumbnails.apply_resource_decision(&decision.thumbnail);
    waveforms.set_resource_policy(
        decision.waveform.automatic_admission_enabled,
        decision.waveform.dispatch_enabled,
        decision.waveform.cache_budget_bytes,
    );
    let resize_still = preview.resource_change_resizes_still(&decision.preview)
        && !state.is_playing()
        && !state.project_lifecycle_blocks_actions()
        && state.pending_playback_frame_demand_identity().is_none();
    preview.apply_resource_decision(&decision.preview);
    if let Err(error) = mondrian_ui_widgets::vector_icon::configure_vector_icon_raster_cache(
        decision.ui.vector_icon_cache_entries,
        decision.ui.vector_icon_cache_bytes,
    ) {
        tracing::warn!(%error, "failed to apply bounded vector-icon raster policy");
    }
    resize_still
}

fn action_prefers_transport_refresh_without_preview(action: &Action) -> bool {
    matches!(
        action,
        Action::Play
            | Action::Pause
            | Action::TogglePlay
            | Action::ShuttleReverse
            | Action::ShuttleStop
            | Action::ShuttleForward
            | Action::Seek(_)
            | Action::StepForward
            | Action::StepBack
            | Action::GoToStart
            | Action::GoToEnd
    ) || (matches!(action, Action::Custom { namespace, name, .. }
        if namespace == crate::app::product_action::VIEWER_NAMESPACE && name == crate::app::product_action::VIEWER_CONTROL_SOURCE)
        && matches!(
            ProductAction::decode_external(action),
            Ok(Some(ProductAction::Viewer(crate::app::product_action::ViewerProductAction::ControlSource(payload))))
                if matches!(payload.command,
                    crate::app::product_action::ViewerSourceCommand::Seek { .. }
                    | crate::app::product_action::ViewerSourceCommand::Scrub { .. }
                    | crate::app::product_action::ViewerSourceCommand::StepBack
                    | crate::app::product_action::ViewerSourceCommand::StepForward
                    | crate::app::product_action::ViewerSourceCommand::JumpStart
                    | crate::app::product_action::ViewerSourceCommand::JumpEnd
                    | crate::app::product_action::ViewerSourceCommand::TogglePlayback)
        ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingCloseAction {
    CloseProject,
    QuitApp,
}

impl PendingCloseAction {
    fn dialog_action(self) -> PendingCloseDialogAction {
        match self {
            Self::CloseProject => PendingCloseDialogAction::CloseProject,
            Self::QuitApp => PendingCloseDialogAction::QuitApp,
        }
    }
}

fn close_request_from_action(action: &Action) -> Option<PendingCloseAction> {
    match action {
        Action::CloseProject => Some(PendingCloseAction::CloseProject),
        Action::Custom { namespace, name, .. }
            if namespace == APP_SHELL_NAMESPACE && name == APP_SHELL_QUIT =>
        {
            Some(PendingCloseAction::QuitApp)
        }
        _ => None,
    }
}

fn mode_for_app_state(state: &AppState) -> AppUiMode {
    if state.has_open_project() {
        AppUiMode::Workspace
    } else {
        AppUiMode::Startup
    }
}

fn widget_tree_has_transient_interaction(widget: &dyn Widget) -> bool {
    widget.has_transient_interaction()
        || (widget.accepts_text_input() && !widget.can_inspect_text_draft())
        || widget.has_active_pointer_interaction()
        || widget.overlay_hit_test(Point::new(-1_000_000.0, -1_000_000.0))
        || (0..widget.child_count())
            .any(|index| widget.child(index).is_some_and(widget_tree_has_transient_interaction))
}

fn is_startup_project_action(action: &Action) -> bool {
    matches!(
        action,
        Action::Custom { namespace, name, .. }
            if namespace == APP_SHELL_NAMESPACE
                && (name == APP_SHELL_OPEN_PROJECT_DIALOG
                    || name == APP_SHELL_OPEN_RECENT_PROJECT)
    )
}

fn is_startup_local_shell_action(action: &Action) -> bool {
    matches!(
        action,
        Action::Custom { namespace, name, .. }
            if namespace == APP_SHELL_NAMESPACE
                && (name == APP_SHELL_NEW_PROJECT_DIALOG
                    || name == APP_SHELL_NEW_PROJECT_DRAFT_CHANGED
                    || name == APP_SHELL_CANCEL_NEW_PROJECT_DIALOG
                    || name == APP_SHELL_CONFIRM_NEW_PROJECT_DIALOG
                    || name == APP_SHELL_RECOVERY_DIALOG
                    || name == APP_SHELL_CONFIRM_RECOVERY_DIALOG
                    || name == APP_SHELL_CLOSE_MODAL)
    )
}

fn startup_recent_projects_from_preferences(
    preferences: &AppUiPreferences,
) -> Vec<StartupRecentProject> {
    preferences
        .recent_projects
        .iter()
        .map(|project_file| {
            let metadata = std::fs::metadata(project_file).ok();
            StartupRecentProject {
                project_file: project_file.clone(),
                title: recent_project_title(project_file),
                modified_at_unix_ms: metadata.as_ref().and_then(|metadata| {
                    metadata
                        .modified()
                        .ok()?
                        .duration_since(std::time::UNIX_EPOCH)
                        .ok()
                        .and_then(|duration| u64::try_from(duration.as_millis()).ok())
                }),
                size_bytes: metadata.map(|metadata| metadata.len()),
            }
        })
        .collect()
}

fn startup_recovery_projects_from_candidates(
    candidates: &[CrashRecoveryCandidate],
) -> Vec<StartupRecoveryProject> {
    candidates
        .iter()
        .map(|candidate| StartupRecoveryProject {
            candidate: candidate.clone(),
            title: recent_project_title(&candidate.project_file),
            location: candidate.project_file.display().to_string(),
        })
        .collect()
}

fn recent_project_title(project_file: &Path) -> String {
    project_file
        .file_stem()
        .or_else(|| project_file.file_name())
        .and_then(|name| name.to_str())
        .filter(|name| !name.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| project_file.display().to_string())
}

fn take_shell_window_command(commands: &mut AppUiShellCommands, action: &Action) -> bool {
    match action {
        Action::ToggleFullscreen => {
            commands.toggle_fullscreen = true;
            true
        }
        Action::Custom { namespace, name, .. }
            if namespace == APP_SHELL_NAMESPACE && name == APP_SHELL_QUIT =>
        {
            commands.quit = true;
            true
        }
        Action::Custom { namespace, name, .. }
            if namespace == APP_SHELL_NAMESPACE && name == APP_SHELL_WINDOW_MINIMIZE =>
        {
            commands.minimize = true;
            true
        }
        Action::Custom { namespace, name, .. }
            if namespace == APP_SHELL_NAMESPACE && name == APP_SHELL_WINDOW_TOGGLE_MAXIMIZE =>
        {
            commands.toggle_maximize = true;
            true
        }
        Action::Custom { namespace, name, .. }
            if namespace == APP_SHELL_NAMESPACE && name == APP_SHELL_WINDOW_DRAG =>
        {
            commands.begin_window_drag = true;
            true
        }
        _ => false,
    }
}

fn apply_shortcut_rebind(
    overrides: &mut Vec<AppUiShortcutOverride>,
    id: String,
    binding: AppUiShortcutBinding,
) {
    let core_binding = binding.to_core();
    overrides.retain(|entry| {
        entry.id != id
            && entry.binding.map(|existing| existing.to_core() != core_binding).unwrap_or(true)
    });

    let defaults = default_shortcuts();
    for shortcut in &defaults {
        if shortcut.id == id || shortcut.binding != core_binding {
            continue;
        }
        if !overrides.iter().any(|entry| entry.id == shortcut.id) {
            overrides.push(AppUiShortcutOverride { id: shortcut.id.to_string(), binding: None });
        }
    }

    if defaults
        .iter()
        .find(|shortcut| shortcut.id == id)
        .is_some_and(|shortcut| shortcut.binding == core_binding)
    {
        return;
    }

    overrides.push(AppUiShortcutOverride { id, binding: Some(binding) });
}

enum PreferencesUpdate {
    Theme(PreferencesThemePayload),
    Locale(PreferencesLocalePayload),
    WaveformDisplay(PreferencesWaveformDisplayPayload),
    InspectorScaleLinked(bool),
    ViewerBackground(PreferencesViewerBackgroundPayload),
    VideoScopes(ScopesSettingsPayload),
    AudioOutputDevice(PreferencesAudioOutputDevicePayload),
    AudioOutputLayout(mondrian_core::AudioChannelLayout),
    DisplayManagement(PreferencesDisplayManagementPayload),
    RefreshAudioOutputDevices,
    ShortcutDisabled(PreferencesShortcutPayload),
    ShortcutReset(PreferencesShortcutPayload),
    ShortcutRebound(PreferencesShortcutReboundPayload),
}

fn parse_preferences_update(
    action: &Action,
) -> Option<Result<PreferencesUpdate, serde_json::Error>> {
    match action {
        Action::Custom { namespace, name, payload }
            if namespace == APP_SHELL_NAMESPACE && name == APP_SHELL_PREFERENCES_THEME_CHANGED =>
        {
            Some(serde_json::from_value(payload.clone()).map(PreferencesUpdate::Theme))
        }
        Action::Custom { namespace, name, payload }
            if namespace == APP_SHELL_NAMESPACE && name == APP_SHELL_PREFERENCES_LOCALE_CHANGED =>
        {
            Some(serde_json::from_value(payload.clone()).map(PreferencesUpdate::Locale))
        }
        Action::Custom { namespace, name, payload }
            if namespace == APP_SHELL_NAMESPACE
                && name == APP_SHELL_INSPECTOR_SCALE_LINK_CHANGED =>
        {
            Some(
                serde_json::from_value(payload.clone())
                    .map(PreferencesUpdate::InspectorScaleLinked),
            )
        }
        Action::Custom { namespace, name, payload }
            if namespace == APP_SHELL_NAMESPACE
                && name == APP_SHELL_PREFERENCES_WAVEFORM_DISPLAY_CHANGED =>
        {
            Some(serde_json::from_value(payload.clone()).map(PreferencesUpdate::WaveformDisplay))
        }
        Action::Custom { namespace, name, payload }
            if namespace == APP_SHELL_NAMESPACE
                && name == APP_SHELL_PREFERENCES_VIEWER_BACKGROUND_CHANGED =>
        {
            Some(serde_json::from_value(payload.clone()).map(PreferencesUpdate::ViewerBackground))
        }
        Action::Custom { namespace, name, payload }
            if namespace == APP_SHELL_NAMESPACE && name == APP_SHELL_SCOPES_SETTINGS_CHANGED =>
        {
            Some(serde_json::from_value(payload.clone()).map(PreferencesUpdate::VideoScopes))
        }
        Action::Custom { namespace, name, payload }
            if namespace == APP_SHELL_NAMESPACE
                && name == APP_SHELL_PREFERENCES_AUDIO_OUTPUT_DEVICE_CHANGED =>
        {
            Some(serde_json::from_value(payload.clone()).map(PreferencesUpdate::AudioOutputDevice))
        }
        Action::Custom { namespace, name, payload }
            if namespace == APP_SHELL_NAMESPACE
                && name == APP_SHELL_PREFERENCES_AUDIO_OUTPUT_LAYOUT_CHANGED =>
        {
            Some(serde_json::from_value(payload.clone()).map(PreferencesUpdate::AudioOutputLayout))
        }
        Action::Custom { namespace, name, payload }
            if namespace == APP_SHELL_NAMESPACE
                && name == APP_SHELL_PREFERENCES_DISPLAY_MANAGEMENT_CHANGED =>
        {
            Some(serde_json::from_value(payload.clone()).map(PreferencesUpdate::DisplayManagement))
        }
        Action::Custom { namespace, name, .. }
            if namespace == APP_SHELL_NAMESPACE
                && name == APP_SHELL_PREFERENCES_REFRESH_AUDIO_OUTPUT_DEVICES =>
        {
            Some(Ok(PreferencesUpdate::RefreshAudioOutputDevices))
        }
        Action::Custom { namespace, name, payload }
            if namespace == APP_SHELL_NAMESPACE
                && name == APP_SHELL_PREFERENCES_SHORTCUT_DISABLED =>
        {
            Some(serde_json::from_value(payload.clone()).map(PreferencesUpdate::ShortcutDisabled))
        }
        Action::Custom { namespace, name, payload }
            if namespace == APP_SHELL_NAMESPACE && name == APP_SHELL_PREFERENCES_SHORTCUT_RESET =>
        {
            Some(serde_json::from_value(payload.clone()).map(PreferencesUpdate::ShortcutReset))
        }
        Action::Custom { namespace, name, payload }
            if namespace == APP_SHELL_NAMESPACE
                && name == APP_SHELL_PREFERENCES_SHORTCUT_REBOUND =>
        {
            Some(serde_json::from_value(payload.clone()).map(PreferencesUpdate::ShortcutRebound))
        }
        _ => None,
    }
}

fn parse_asset_browser_navigation(
    action: &Action,
) -> Option<Result<AssetsOpenFolderPayload, serde_json::Error>> {
    match action {
        Action::Custom { namespace, name, payload }
            if namespace == APP_SHELL_NAMESPACE && name == APP_SHELL_ASSET_BROWSER_OPEN_FOLDER =>
        {
            Some(serde_json::from_value(payload.clone()))
        }
        _ => None,
    }
}

/// Window work selection; successor preparation never grants presentation authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ViewerGpuPreparation {
    /// Build a candidate under the current presentation preflight.
    Current,
    /// Prepare the exact next frame without a current presentation ticket.
    Successor,
}

#[cfg(test)]
mod tests;
