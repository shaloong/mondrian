//! Mondrian app UI winit/wgpu product window.
//!
//! Binary entrypoints stay thin and call this module. The product shell owns
//! native event-loop wiring, renderer setup, shell command application, and the
//! bridge between widget-dispatched actions and `AppState`.

mod display_contract;
mod gesture;
mod redraw;
use display_contract::*;
mod viewer_diagnostics;
use viewer_diagnostics::*;
mod viewer_completion;
use viewer_completion::*;
mod viewer_presentation;
#[cfg(test)]
pub(super) use viewer_presentation::take_window_viewer_gpu_candidate;
use viewer_presentation::*;
#[cfg(feature = "validation")]
mod reopen_validation;
#[cfg(feature = "validation")]
pub use reopen_validation::*;

#[cfg(feature = "validation")]
use std::cell::RefCell;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

#[cfg(feature = "validation")]
use crate::app::endurance_recovery::EnduranceRecoveryOperationReceipt;
use crate::app::preview_execution::{
    PreviewGpuFrame, PreviewGpuFrameStaging, PreviewGpuFrameState,
    PreviewGpuHeterogeneousExecution, PreviewGpuWorkingInput,
};
use crate::app::preview_gpu_output_blocker::{
    PreviewGpuOutputBlocker, PreviewGpuOutputBlockerBreakdown,
};
use crate::app::preview_runtime::{PreviewColorRejection, PreviewVisualGpuCompletionDisposition};
use crate::app::preview_work_notification::{PreviewWorkRevision, PreviewWorkWatch};
use crate::app::ui_actions::app_shell_quit_action;
#[cfg(feature = "validation")]
use crate::app::viewer_gpu_device_progress::ViewerGpuDeviceGenerationTerminalKind;
use crate::app::viewer_gpu_device_progress::{
    ViewerGpuDeviceGenerationId, ViewerGpuDeviceGenerationMember,
    ViewerGpuDeviceGenerationRetirement, ViewerGpuDeviceGenerationTerminal,
    ViewerGpuDeviceProgressObservation, ViewerGpuDeviceProgressOwner,
    ViewerGpuDeviceProgressReserveError, ViewerGpuDeviceProgressShutdownEvidence,
    ViewerGpuDeviceProgressWake,
};
use crate::app::viewer_gpu_output_health::{
    classify_viewer_gpu_output_health,
    ViewerGpuOutputAttemptOutcome as AppUiViewerGpuOutputOutcome,
    ViewerGpuOutputHealthCounts as AppUiViewerGpuOutputHealthCounts,
    ViewerGpuOutputHealthStatus as AppUiViewerGpuOutputHealthStatus,
    ViewerGpuOutputHealthSummary as AppUiViewerGpuOutputHealthSummary,
};
use crate::app::viewer_gpu_output_residency::{
    declared_viewer_gpu_output_residency,
    executed_viewer_gpu_output_residency as preview_gpu_composite_frame_residency,
    ViewerGpuOutputFrameResidency as AppUiViewerGpuOutputFrameResidency,
};
use crate::app::viewer_gpu_publication::{ViewerGpuPhysicalPublication, ViewerGpuPublicationSlots};
use crate::app::viewer_gpu_submission::{
    ViewerGpuCompletedSubmission, ViewerGpuSubmissionAdmissionError, ViewerGpuSubmissionId,
    ViewerGpuSubmissionLifecycle, ViewerGpuSubmissionPoll, ViewerGpuSubmissionQuarantine,
    ViewerGpuSubmissionQuarantineReason,
};
use crate::app::AppEnduranceShutdownEvidence;
use crate::app::{AppState, FramePresentationDisposition};
use crate::app_ui::action_queue::PendingUiActions;
use crate::app_ui::background_runtime::AppUiBackgroundRuntimeOwner;
#[cfg(feature = "validation")]
pub use crate::app_ui::event_loop_owner::{
    AppUiEventLoopConstructionFailure, AppUiEventLoopConstructionFailureKind,
    AppUiEventLoopShutdownEvidence, AppUiEventLoopShutdownReceipt,
    AppUiEventLoopShutdownReceiptError,
};
use crate::app_ui::host::AppUiServiceShutdownEvidence;
use crate::app_ui::host::{
    AppUiBackgroundTaskPollOutcome, AppUiHost, AppUiMode, AppUiShellCommands, ViewerGpuPreparation,
};
use crate::app_ui::product_logging::init_product_tracing;
#[cfg(test)]
use crate::app_ui::product_logging::DEFAULT_APP_UI_LOG_FILTER;
#[cfg(not(test))]
use crate::app_ui::product_logging::FORCED_PROCESS_EXIT_CODE;
use crate::app_ui::rendering::{
    AppUiBackendEvent, AppUiFrameMetrics, AppUiFramePressure, AppUiFrameRenderer,
    AppUiRenderDiagnosticReporter,
};
use crate::app_ui::runtime::{
    winit_cursor_icon_for_ui_state, winit_modifiers_to_ui_modifiers,
    winit_mouse_button_to_ui_button, UiWindowCoordinates, WinitUiRuntime,
};
use crate::app_ui::shortcuts::{register_shortcuts, AppUiShortcutOverride};
use crate::app_ui::startup::{STARTUP_WINDOW_HEIGHT, STARTUP_WINDOW_WIDTH};
use crate::app_ui::surface_acquisition::{
    SurfaceAcquisition, SurfaceAcquisitionShutdown, SurfaceAcquisitionsShutdown,
};
#[cfg(feature = "validation")]
use crate::app_ui::window_outer_receipt::AppUiWindowNativeReturnEvidence;
#[cfg(feature = "validation")]
use crate::app_ui::window_outer_receipt::AppUiWindowOuterShutdownEvidence;
#[cfg(feature = "validation")]
pub use crate::app_ui::window_outer_receipt::{
    AppUiWindowClosedEvidence, AppUiWindowClosedOutcome, AppUiWindowClosedReceipt,
    AppUiWindowClosedReceiptError, AppUiWindowRunReceipt, AppUiWindowRunReceiptError,
};
use mondrian_core::types::ColorSpace;
use mondrian_core::{ProgramScopeScale, ProgramScopesTap, SignalComplianceContract, WaveformMode};
use mondrian_editor_state::state::PanelKind;
use mondrian_platform::SystemPlatformService;
#[cfg(test)]
use mondrian_renderer::color::ProgramOutputBoundary;
use mondrian_renderer::{
    color::{
        ProgramOutputRole, RenderColorStageDiagnostics, RenderGpuOutputBoundaryRuntimeDiagnostics,
        RenderGpuOutputRuntimeDiagnosticsReport, RenderGpuOutputStageDiagnosticsReport,
    },
    native_video_texture_device_features, ocio_lut_filtering_device_features,
    product_gpu_working_texture_device_features, request_adapter_with_native_video_preference,
    GpuProgramScopesRequest, GpuSignalMonitorRequest, RenderMonitorAdaptation,
    ViewerGpuExecutionCpuStageTimings, ViewerGpuExecutionError, ViewerGpuExecutionRequest,
    ViewerGpuExecutionRuntime, ViewerGpuOutputPrecision, ViewerGpuPresentationOutputLease,
    ViewerHeterogeneousGpuCompletedBatch, ViewerSourceRect,
};
use mondrian_ui_core::focus::FocusManager;
use mondrian_ui_core::shortcut::{ShortcutManager, ShortcutScope};
use mondrian_ui_core::types::*;
use mondrian_ui_core::TreeWalker;
use mondrian_ui_events::EventRouter;
use mondrian_ui_renderer::{command::DrawEncoder, ExternalTextureKey, ExternalTextureTransfer};
use mondrian_ui_theme::ThemePreset;
use mondrian_ui_tooltip::TooltipManagerImpl;
use mondrian_ui_widgets::{VideoScopesSettings, ViewerExternalTexturePresentation};
use sha2::{Digest, Sha256};

const APP_UI_WINDOW_PRODUCT_SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(750);
#[cfg(target_os = "macos")]
const APP_UI_NATIVE_DISPLAY_OBSERVATION_PERIOD: Duration = Duration::from_secs(1);

// The external surface-reopen deadline is a caller-owned consuming budget.
// A Question's operation deadline is not a consuming-shutdown deadline.
fn window_consuming_shutdown_deadline(external: Option<Instant>, now: Instant) -> Instant {
    external
        .unwrap_or_else(|| now.checked_add(APP_UI_WINDOW_PRODUCT_SHUTDOWN_TIMEOUT).unwrap_or(now))
}

fn control_flow_wake_no_later_than(
    current: winit::event_loop::ControlFlow,
    deadline: Instant,
) -> winit::event_loop::ControlFlow {
    use winit::event_loop::ControlFlow;

    match current {
        ControlFlow::Poll => ControlFlow::Poll,
        ControlFlow::Wait => ControlFlow::WaitUntil(deadline),
        ControlFlow::WaitUntil(existing) => ControlFlow::WaitUntil(existing.min(deadline)),
    }
}

fn queue_preview_work_event(pending: &AtomicBool, send: impl FnOnce() -> bool) -> bool {
    if pending
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return false;
    }
    let mut reset = PendingEventResetOnDrop::new(pending);
    if !send() {
        return false;
    }
    reset.disarm();
    true
}

struct PendingEventResetOnDrop<'a> {
    pending: &'a AtomicBool,
    armed: bool,
}

impl<'a> PendingEventResetOnDrop<'a> {
    const fn new(pending: &'a AtomicBool) -> Self {
        Self { pending, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PendingEventResetOnDrop<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.pending.store(false, Ordering::Release);
        }
    }
}

fn rearm_preview_work_event(
    pending: &AtomicBool,
    drain_target_revision: PreviewWorkRevision,
    watch: &PreviewWorkWatch,
    send: impl FnOnce() -> bool,
) -> bool {
    // Publishers retain the pending bit throughout the bounded drain, so a
    // completion burst cannot enqueue one native event per result. Clear only
    // after sampling what that drain could have observed.
    pending.store(false, Ordering::Release);
    if watch.revision() != drain_target_revision {
        return queue_preview_work_event(pending, send);
    }
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ViewerHeterogeneousCompletionPoll {
    Idle,
    Pending,
    TerminalChange,
}

// ═══════════════════════════════════════════════════════════════════════════
// Main
// ═══════════════════════════════════════════════════════════════════════════

const VIEWER_GPU_OUTPUT_DIAGNOSTICS_OUTPUT_ENV: &str = "MONDRIAN_VIEWER_GPU_OUTPUT_OUTPUT";
const VIEWER_QUALIFICATION_RUN_ID_ENV: &str = "MONDRIAN_VIEWER_QUALIFICATION_RUN_ID";
const WORKSPACE_WINDOW_WIDTH: f32 = 1600.0;
const WORKSPACE_WINDOW_HEIGHT: f32 = 900.0;
const WORKSPACE_MIN_WIDTH: f32 = 1024.0;
const WORKSPACE_MIN_HEIGHT: f32 = 600.0;
const APP_UI_DISPLAY_CONTRACT_REFRESH_HISTORY_LIMIT: usize = 8;
const APP_UI_EVENT_LOOP_SLOW_STAGE_BUDGET_US: u64 = 50_000;
const APP_UI_BUFFERING_INTERACTIVE_WAKE_DELAY: Duration = Duration::from_millis(16);
const VIEWER_HETEROGENEOUS_COMPLETION_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(feature = "validation")]
const MAXIMUM_SURFACE_REOPEN_VALIDATION_BATCH_CYCLES: usize = 24;
static NEXT_APP_UI_SURFACE_GENERATION_ID: AtomicU64 = AtomicU64::new(1);

/// Process-local identity of one concrete Window/Surface generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct AppUiSurfaceGenerationId(u64);

impl AppUiSurfaceGenerationId {
    fn next() -> Result<Self, AppUiSurfaceGenerationError> {
        NEXT_APP_UI_SURFACE_GENERATION_ID
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                current.checked_add(1)
            })
            .map(Self)
            .map_err(|_| AppUiSurfaceGenerationError::IdentityExhausted)
    }

    const fn get(self) -> u64 {
        self.0
    }
}

#[derive(Debug, thiserror::Error)]
enum AppUiSurfaceGenerationError {
    #[error("app UI Surface generation identity space is exhausted")]
    IdentityExhausted,
}

/// Owner-derived facts for one real Window/Surface and wgpu Device recovery.
///
/// Construction remains inside this Module because only the Window event-loop
/// owner can observe physical presentation and consume the retiring device.
#[cfg(feature = "validation")]
pub(crate) struct SurfaceDeviceReopenFacts {
    cycle_index: u32,
    operation_id: String,
    sequence_binding_sha256: String,
    surface_generation_before: u64,
    surface_generation_after: u64,
    device_generation_before: u64,
    device_generation_after: u64,
    shutdown_receipt_json: String,
    shutdown_receipt_sha256: String,
    reopened_contract_json: String,
    reopened_contract_sha256: String,
}

#[cfg(feature = "validation")]
impl SurfaceDeviceReopenFacts {
    pub(crate) const fn cycle_index(&self) -> u32 {
        self.cycle_index
    }

    pub(crate) fn operation_id(&self) -> &str {
        &self.operation_id
    }

    pub(crate) fn sequence_binding_sha256(&self) -> &str {
        &self.sequence_binding_sha256
    }

    pub(crate) const fn surface_generation_before(&self) -> u64 {
        self.surface_generation_before
    }

    pub(crate) const fn surface_generation_after(&self) -> u64 {
        self.surface_generation_after
    }

    pub(crate) const fn device_generation_before(&self) -> u64 {
        self.device_generation_before
    }

    pub(crate) const fn device_generation_after(&self) -> u64 {
        self.device_generation_after
    }

    pub(crate) fn shutdown_receipt_sha256(&self) -> &str {
        &self.shutdown_receipt_sha256
    }

    pub(crate) fn shutdown_receipt_json(&self) -> &str {
        &self.shutdown_receipt_json
    }

    pub(crate) fn reopened_contract_sha256(&self) -> &str {
        &self.reopened_contract_sha256
    }

    pub(crate) fn reopened_contract_json(&self) -> &str {
        &self.reopened_contract_json
    }
}

#[cfg(feature = "validation")]
#[derive(Debug, Clone)]
struct AppUiSurfaceDeviceReopenRequest {
    cycle_index: u32,
    operation_id: String,
}

#[cfg(feature = "validation")]
struct AppUiSurfaceDeviceReopenValidation {
    generation_history: Rc<RefCell<super::window_generation_history::WindowGenerationHistory>>,
    state: AppUiSurfaceDeviceReopenValidationState,
    result: Arc<Mutex<Option<Result<EnduranceRecoveryOperationReceipt, String>>>>,
    deadline: Instant,
    recovery_pump: Option<crate::app::endurance_product_runtime::EnduranceSurfaceRecoveryPump>,
    recovery_pump_return:
        Rc<RefCell<Option<crate::app::endurance_product_runtime::EnduranceSurfaceRecoveryPump>>>,
}

#[cfg(feature = "validation")]
impl Drop for AppUiSurfaceDeviceReopenValidation {
    fn drop(&mut self) {
        *self.recovery_pump_return.borrow_mut() = self.recovery_pump.take();
    }
}

#[cfg(feature = "validation")]
enum AppUiValidationWindowShutdown {
    PendingHostActive {
        host: AppUiServiceShutdownEvidence,
        gpu: AppUiActiveWindowGpuShutdownEvidence,
    },
    PendingActive {
        runtime: crate::app_ui::background_runtime::AppUiBackgroundRuntimeShutdownEvidence,
        host: AppUiServiceShutdownEvidence,
        gpu: AppUiActiveWindowGpuShutdownEvidence,
    },
    PendingActivePublicationFailure {
        runtime: crate::app_ui::background_runtime::AppUiBackgroundRuntimeShutdownEvidence,
        host: AppUiServiceShutdownEvidence,
        gpu: AppUiActiveWindowGpuShutdownEvidence,
    },
    IncompleteHostFallback {
        host: AppUiServiceShutdownEvidence,
    },
    Complete(AppUiWindowOuterShutdownEvidence),
}

#[cfg(feature = "validation")]
struct AppUiValidationReturnedState {
    app_state: AppState,
    shutdown: AppUiValidationWindowShutdown,
    // Actual budget already used by the consuming Window owners. The returned
    // App consumes the remainder, never a renewed per-component budget.
    shutdown_deadline: Instant,
}

#[cfg(feature = "validation")]
type AppUiValidationReturnSlot = Rc<RefCell<Option<AppUiValidationReturnedState>>>;

#[derive(Debug, thiserror::Error)]
enum AppUiProductShutdownError {
    #[error("Window App owner did not close cleanly: {evidence:?}")]
    IncompleteApp {
        evidence: Box<AppEnduranceShutdownEvidence>,
    },
}

struct AppUiHostSessionOwner {
    host: Option<AppUiHost>,
    #[cfg(feature = "validation")]
    validation_return: Option<AppUiValidationReturnSlot>,
    #[cfg(feature = "validation")]
    validation_shutdown_deadline: Option<Instant>,
}

impl AppUiHostSessionOwner {
    fn new(
        host: AppUiHost,
        #[cfg(feature = "validation")] validation_return: Option<AppUiValidationReturnSlot>,
        #[cfg(feature = "validation")] validation_shutdown_deadline: Option<Instant>,
    ) -> Self {
        Self {
            host: Some(host),
            #[cfg(feature = "validation")]
            validation_return,
            #[cfg(feature = "validation")]
            validation_shutdown_deadline,
        }
    }

    fn shutdown_until(
        &mut self,
        deadline: Instant,
        gpu_shutdown: AppUiActiveWindowGpuShutdownEvidence,
    ) -> Result<AppUiServiceShutdownEvidence, String> {
        #[cfg(feature = "validation")]
        if let Some(return_slot) = self.validation_return.as_ref()
            && return_slot.borrow().is_some()
        {
            return Err(
                "validation Window return slot was already occupied before Host shutdown"
                    .to_owned(),
            );
        }
        let host = self
            .host
            .take()
            .ok_or_else(|| "Window Host was already consumed before shutdown".to_owned())?;
        let (app_state, ui_shutdown) = host.into_app_state_until(deadline);
        #[cfg(feature = "validation")]
        if let Some(return_slot) = self.validation_return.take() {
            *return_slot.borrow_mut() = Some(AppUiValidationReturnedState {
                app_state,
                shutdown_deadline: deadline,
                shutdown: AppUiValidationWindowShutdown::PendingHostActive {
                    host: ui_shutdown,
                    gpu: gpu_shutdown,
                },
            });
            return Ok(ui_shutdown);
        }
        let _ = gpu_shutdown;
        let app_shutdown = app_state.shutdown_for_endurance(deadline);
        if !app_shutdown.all_resources_released() {
            return Err(AppUiProductShutdownError::IncompleteApp {
                evidence: Box::new(app_shutdown),
            }
            .to_string());
        }
        Ok(ui_shutdown)
    }
}

impl std::ops::Deref for AppUiHostSessionOwner {
    type Target = AppUiHost;

    fn deref(&self) -> &Self::Target {
        let Some(host) = self.host.as_ref() else {
            unreachable!("App UI host session was accessed after consuming return")
        };
        host
    }
}

impl std::ops::DerefMut for AppUiHostSessionOwner {
    fn deref_mut(&mut self) -> &mut Self::Target {
        let Some(host) = self.host.as_mut() else {
            unreachable!("App UI host session was accessed after consuming return")
        };
        host
    }
}

impl Drop for AppUiHostSessionOwner {
    fn drop(&mut self) {
        #[cfg(feature = "validation")]
        if let Some(return_slot) = self.validation_return.take() {
            let Some(host) = self.host.take() else {
                tracing::error!("validation Window lost its App UI host before state return");
                return;
            };
            let deadline = window_consuming_shutdown_deadline(
                self.validation_shutdown_deadline.take(),
                Instant::now(),
            );
            let (app_state, ui_shutdown) = host.into_app_state_until(deadline);
            let mut returned = return_slot.borrow_mut();
            if returned.is_some() {
                tracing::error!(
                    "validation Window attempted to return AppState more than once; retaining duplicate authority"
                );
                std::mem::forget(app_state);
                return;
            }
            *returned = Some(AppUiValidationReturnedState {
                app_state,
                shutdown_deadline: deadline,
                shutdown: AppUiValidationWindowShutdown::IncompleteHostFallback {
                    host: ui_shutdown,
                },
            });
        }
    }
}

#[cfg(feature = "validation")]
fn record_validation_active_runtime_shutdown(
    return_slot: &AppUiValidationReturnSlot,
    runtime: crate::app_ui::background_runtime::AppUiBackgroundRuntimeShutdownEvidence,
) -> Result<(), String> {
    let mut returned = return_slot.borrow_mut();
    let state = returned.as_mut().ok_or_else(|| {
        "validation Window returned no App owner before Runtime shutdown".to_owned()
    })?;
    let (host, gpu) = match &state.shutdown {
        AppUiValidationWindowShutdown::PendingHostActive { host, gpu } => (*host, gpu.clone()),
        AppUiValidationWindowShutdown::PendingActive { .. }
        | AppUiValidationWindowShutdown::PendingActivePublicationFailure { .. } => {
            return Err("validation Window Runtime shutdown was recorded twice".to_owned());
        }
        AppUiValidationWindowShutdown::IncompleteHostFallback { .. } => {
            return Err(
                "validation Window used fallback Host shutdown before Runtime closure".to_owned(),
            );
        }
        AppUiValidationWindowShutdown::Complete(_) => {
            return Err("validation Window shutdown evidence was completed twice".to_owned());
        }
    };
    state.shutdown = AppUiValidationWindowShutdown::PendingActive { runtime, host, gpu };
    Ok(())
}

#[cfg(feature = "validation")]
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
struct AppUiSurfacePictureContract {
    sequence_id: String,
    frame: i64,
    width: u32,
    height: u32,
    output_target: AppUiViewerGpuOutputTarget,
    output_color_space: ColorSpace,
    monitor_color_space: ColorSpace,
    tone_map: bool,
    display_view: Option<AppUiViewerGpuOutputDisplayView>,
    frame_residency: AppUiViewerGpuOutputFrameResidency,
    display_contract_sha256: String,
}

#[cfg(feature = "validation")]
#[derive(Debug)]
enum AppUiSurfaceDeviceReopenValidationState {
    AwaitingOriginalPicture(AppUiSurfaceDeviceReopenRequest),
    AwaitingReopenedPicture(Box<AppUiSurfaceDeviceReopenAwaitingPicture>),
    Complete,
}

#[cfg(feature = "validation")]
#[derive(Debug)]
struct AppUiSurfaceDeviceReopenAwaitingPicture {
    request: AppUiSurfaceDeviceReopenRequest,
    sequence_binding_sha256: String,
    original_picture: AppUiSurfacePictureContract,
    surface_generation_before: u64,
    surface_generation_after: u64,
    device_generation_before: u64,
    device_generation_after: u64,
    shutdown_receipt_json: String,
    shutdown_receipt_sha256: String,
}

#[cfg(feature = "validation")]
#[derive(Debug, serde::Serialize)]
struct AppUiViewerGpuShutdownContract {
    schema_version: u32,
    surface_generation: u64,
    device_generation: u64,
    worker_shutdown: crate::app::owned_worker_lifecycle::OwnedWorkerShutdown,
    wake_callbacks: crate::app::preview_work_notification::PreviewWorkCallbackEvidence,
    native_completion_wake_captures_pending: Option<usize>,
    native_completion_wake_registrations: Option<u64>,
    native_wake_failures: u64,
    wake_registration_rejections: u64,
    worker_started: bool,
    worker_terminated: bool,
    worker_panicked: bool,
    timed_out: bool,
    retirement_requested: bool,
    retirement_handoff_accepted: bool,
    retirement_completed: bool,
    renderer_retirement: Option<mondrian_renderer::ViewerGpuRetirementReceipt>,
    generation_terminal_kind: Option<&'static str>,
    surface_acquisitions: SurfaceAcquisitionsShutdown,
}

#[cfg(feature = "validation")]
#[derive(Debug, serde::Serialize)]
struct AppUiReopenedSurfaceContract<'a> {
    schema_version: u32,
    surface_generation: u64,
    device_generation: u64,
    actual_surface_presented: bool,
    original_picture_sha256: &'a str,
    reopened_picture_json: &'a str,
    reopened_picture_sha256: &'a str,
}

#[cfg(feature = "validation")]
fn canonical_json_and_sha256(
    value: &impl serde::Serialize,
) -> Result<(String, String), serde_json::Error> {
    let canonical_json = serde_json::to_string(value)?;
    let sha256 = Sha256::digest(canonical_json.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok((canonical_json, sha256))
}

#[cfg(feature = "validation")]
fn exact_presented_surface_picture(
    host: &AppUiHost,
    session: &AppUiWindowSession,
    frame_result: crate::app_ui::rendering::AppUiFrameResult,
) -> Option<AppUiSurfacePictureContract> {
    let crate::app_ui::rendering::AppUiFrameResult::Presented { diagnostics, metrics, .. } =
        frame_result
    else {
        return None;
    };
    // UI-shell glyph/raster diagnostics are not evidence about the Viewer
    // picture. The qualification boundary is the external texture batch and
    // its concrete registration/presentation path.
    if diagnostics.external_texture_failures != 0
        || metrics.external_texture_batches == 0
        || metrics.external_texture_failures != 0
        || session.viewer_gpu_device_progress.generation_terminal().is_some()
    {
        return None;
    }
    // The physical publication retains the frame contract that created its
    // move-only GPU lease. A later Current prepare can clear per-invocation
    // telemetry before the Window becomes visible and actually presents it.
    let published = session.viewer_gpu_presentation.published_output()?;
    if host.exact_current_viewer_gpu_output_key().as_ref() != Some(published.output_key())
        || !host.has_external_viewer_frame_artifact(
            published.output_key(),
            published.artifact().texture_key().as_str(),
        )
    {
        return None;
    }
    let context = published.artifact().frame_context();
    if context.external_texture_key != published.artifact().texture_key().as_str() {
        return None;
    }
    let state = host.app_state();
    let sequence = state.active_sequence()?;
    if context.sequence_id != sequence.id.to_string()
        || context.frame != state.current_frame()
        || context.output_target != AppUiViewerGpuOutputTarget::Display
        || context.preview_candidate_state != AppUiViewerGpuOutputPreviewCandidateState::Ready
        || !context.frame_residency.execution_observed
    {
        return None;
    }
    let display_contract_sha256 = session
        .display_snapshot
        .as_ref()?
        .contract_identity()
        .as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Some(AppUiSurfacePictureContract {
        sequence_id: context.sequence_id.clone(),
        frame: context.frame,
        width: context.width,
        height: context.height,
        output_target: context.output_target,
        output_color_space: context.output_color_space,
        monitor_color_space: context.monitor_color_space,
        tone_map: context.tone_map,
        display_view: context.display_view.clone(),
        frame_residency: context.frame_residency.clone(),
        display_contract_sha256,
    })
}

#[cfg(feature = "validation")]
fn seal_clean_viewer_gpu_shutdown(
    evidence: ViewerGpuDeviceProgressShutdownEvidence,
    surface_generation: u64,
    device_generation: u64,
    surface_acquisitions: SurfaceAcquisitionsShutdown,
) -> Result<(String, String), Box<dyn std::error::Error>> {
    if surface_generation == 0
        || device_generation == 0
        || !evidence.qualifies_normal_runtime()
        || !surface_acquisitions.qualifies_for(surface_generation, true)
        || evidence.wake_callbacks.registrations_accepted == 0
    {
        return Err(
            format!("Viewer GPU device generation did not retire cleanly: {evidence:?}").into(),
        );
    }
    canonical_json_and_sha256(&AppUiViewerGpuShutdownContract {
        schema_version: 5,
        surface_generation,
        device_generation,
        worker_shutdown: evidence.worker_shutdown,
        wake_callbacks: evidence.wake_callbacks,
        native_completion_wake_captures_pending: evidence.native_completion_wake_captures_pending,
        native_completion_wake_registrations: evidence.native_completion_wake_registrations,
        native_wake_failures: evidence.native_wake_failures,
        wake_registration_rejections: evidence.wake_registration_rejections,
        worker_started: evidence.worker_started,
        worker_terminated: evidence.worker_terminated,
        worker_panicked: evidence.worker_panicked,
        timed_out: evidence.timed_out,
        retirement_requested: evidence.retirement_requested,
        retirement_handoff_accepted: evidence.retirement_handoff_accepted,
        retirement_completed: evidence.retirement_completed,
        renderer_retirement: evidence.renderer_retirement,
        generation_terminal_kind: evidence.generation_terminal_kind.map(|kind| match kind {
            ViewerGpuDeviceGenerationTerminalKind::DeviceLost => "device_lost",
            ViewerGpuDeviceGenerationTerminalKind::DeviceDestroyed => "device_destroyed",
            ViewerGpuDeviceGenerationTerminalKind::ProgressFailure => "progress_failure",
        }),
        surface_acquisitions,
    })
    .map_err(Into::into)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AppUiWindowRole {
    Startup,
    Workspace,
}

#[derive(Debug)]
enum AppUiUserEvent {
    #[cfg(target_os = "macos")]
    NativeAction,
    ExtensionInventory,
    PreviewWork,
    ViewerGpuCompletion,
    ViewerBackendPreparation,
    Surface {
        surface_generation: u64,
    },
    Accessibility(accesskit_winit::Event),
}

impl From<accesskit_winit::Event> for AppUiUserEvent {
    fn from(event: accesskit_winit::Event) -> Self {
        Self::Accessibility(event)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct WindowChrome {
    title: &'static str,
    width: f32,
    height: f32,
    transparent: bool,
    decorations: bool,
    rounded_corners: bool,
    resizable: bool,
    min_size: Option<(f32, f32)>,
    max_size: Option<(f32, f32)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WindowCornerPreference {
    Default,
    Round,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SurfaceLifecycleReason {
    Resize,
    ScaleFactorChanged,
    #[cfg_attr(
        not(windows),
        allow(
            dead_code,
            reason = "Windows retains the session on role changes; other backends replace it"
        )
    )]
    RoleChanged,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct AppUiViewerGpuOutputTelemetry {
    invocations: u64,
    non_workspace_skips: u64,
    current_skips: u64,
    loading_skips: u64,
    unavailable_skips: u64,
    invalid_texture_keys: u64,
    display_contract_blockers: u64,
    display_contract_hdr_surface_blockers: u64,
    display_contract_surface_color_space_blockers: u64,
    display_presentation_reconfigure_candidates: u64,
    display_presentation_payload_blockers: u64,
    display_presentation_unsupported_contracts: u64,
    display_contract_refreshes: u64,
    display_contract_refresh_generation: u64,
    prepare_attempts_timed: u64,
    accumulated_prepare_duration_us: u64,
    max_prepare_duration_us: u64,
    last_prepare_duration_us: Option<u64>,
    record_failures: u64,
    missing_output_textures: u64,
    registered_frames: u64,
    rejected_external_frames: u64,
    health_counts: AppUiViewerGpuOutputHealthCounts,
    accumulated_stage_diagnostics: RenderColorStageDiagnostics,
    last_stage_diagnostics: Option<RenderColorStageDiagnostics>,
    last_spatial_runtime: Option<mondrian_renderer::GpuViewerSpatialRuntimeDiagnostics>,
    last_compositor_uniform_arena: Option<mondrian_renderer::GpuCompositorUniformArenaDiagnostics>,
    last_compositor_texture_bindings:
        Option<mondrian_renderer::GpuCompositorTextureBindingDiagnostics>,
    last_compositor_creative_luts: Option<mondrian_renderer::GpuCreativeLutCacheDiagnostics>,
    last_frame_context: Option<AppUiViewerGpuOutputFrameContext>,
    last_preview_candidate_id: Option<u64>,
    last_preview_candidate_state: Option<AppUiViewerGpuOutputPreviewCandidateState>,
    last_display_contract_blocker: Option<AppUiDisplayBoundaryBlockerDiagnostics>,
    last_display_presentation_readiness: Option<AppUiDisplayPresentationReadinessDiagnostics>,
    last_display_issue_refresh_generation: Option<u64>,
    recent_display_contract_refreshes: Vec<AppUiDisplayContractRefreshEvent>,
    last_display_contract_refresh: Option<AppUiDisplayContractRefreshEvent>,
    last_outcome: Option<AppUiViewerGpuOutputOutcome>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
struct AppUiViewerGpuOutputDiagnostics {
    /// Supervisor-provided nonce shared by one non-spliceable Viewer run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    qualification_run_id: Option<String>,
    /// Process instance generated once at product startup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    process_instance_id: Option<String>,
    /// OS process ID retained for acquisition correlation, not as identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    process_id: Option<u32>,
    /// Strictly increasing record number inside the process instance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    qualification_record_sequence: Option<u64>,
    /// SHA-256 of the currently executing product image when qualification
    /// diagnostics are enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    runtime_image_sha256: Option<String>,
    /// Exact active wgpu Adapter identity driving the Viewer surface.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    renderer_adapter: Option<AppUiRendererAdapterDiagnostics>,
    /// Exact active Window display target used by the native probes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    display_target: Option<AppUiDisplayTarget>,
    invocations: u64,
    non_workspace_skips: u64,
    current_skips: u64,
    loading_skips: u64,
    unavailable_skips: u64,
    invalid_texture_keys: u64,
    display_contract_blockers: u64,
    display_contract_hdr_surface_blockers: u64,
    display_contract_surface_color_space_blockers: u64,
    display_presentation_reconfigure_candidates: u64,
    display_presentation_payload_blockers: u64,
    display_presentation_unsupported_contracts: u64,
    display_contract_refreshes: u64,
    /// Actual UI presentation path observed on the reported frame.
    ui_surface_carrier_active: bool,
    /// Whether the cached carrier attachments were rebuilt on this frame.
    ui_surface_carrier_target_rebuilt: bool,
    /// External-texture batches actually submitted to the UI composition pass.
    presented_external_texture_batches: usize,
    /// Target-transfer Viewer batches actually submitted.
    presented_surface_code_value_batches: usize,
    /// ICC/device-code Viewer batches actually submitted.
    presented_device_code_value_batches: usize,
    prepare_attempts_timed: u64,
    accumulated_prepare_duration_us: u64,
    max_prepare_duration_us: u64,
    last_prepare_duration_us: Option<u64>,
    record_failures: u64,
    missing_output_textures: u64,
    registered_frames: u64,
    rejected_external_frames: u64,
    stage_total_stages: u64,
    stage_upload_stages: u64,
    stage_gpu_color_stages: u64,
    stage_readback_stages: u64,
    stage_gpu_blockers: u64,
    stage_gpu_shader_module_blockers: u64,
    stage_gpu_ocio_resource_blockers: u64,
    stage_gpu_wrapper_blockers: u64,
    stage_gpu_render_pipeline_blockers: u64,
    stage_pixels: u64,
    accumulated_stage_report: RenderGpuOutputStageDiagnosticsReport,
    last_stage_report: Option<RenderGpuOutputStageDiagnosticsReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    spatial_runtime: Option<mondrian_renderer::GpuViewerSpatialRuntimeDiagnostics>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    compositor_uniform_arena: Option<mondrian_renderer::GpuCompositorUniformArenaDiagnostics>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    compositor_texture_bindings: Option<mondrian_renderer::GpuCompositorTextureBindingDiagnostics>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    compositor_creative_luts: Option<mondrian_renderer::GpuCreativeLutCacheDiagnostics>,
    runtime_report: RenderGpuOutputRuntimeDiagnosticsReport,
    health: AppUiViewerGpuOutputHealthSummary,
    /// Actual Viewer preparation outcomes; redraw snapshots do not advance them.
    #[serde(rename = "outcome_counts")]
    health_counts: AppUiViewerGpuOutputHealthCounts,
    last_frame_context: Option<AppUiViewerGpuOutputFrameContext>,
    last_preview_candidate_id: Option<u64>,
    last_preview_candidate_state: Option<AppUiViewerGpuOutputPreviewCandidateState>,
    last_color_rejection: Option<PreviewColorRejection>,
    last_display_contract_blocker: Option<AppUiDisplayBoundaryBlockerDiagnostics>,
    last_display_presentation_readiness: Option<AppUiDisplayPresentationReadinessDiagnostics>,
    recent_display_contract_refreshes: Vec<AppUiDisplayContractRefreshEvent>,
    last_display_contract_refresh: Option<AppUiDisplayContractRefreshEvent>,
    display_issue_summary: Option<AppUiDisplayIssueSummary>,
    last_outcome: Option<AppUiViewerGpuOutputOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    display_snapshot: Option<DisplaySnapshotDiagnostics>,
    /// Canonical display contract source value retained for qualification
    /// replay; `display_snapshot.contract_sha256` is derived from this value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    display_output_contract: Option<mondrian_core::display_contract::DisplayOutputSnapshot>,
    /// Complete sampled ICC processor/LUT identity used by the Viewer frame.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    display_calibration_identity_sha256: Option<String>,
    /// ICC rendering intent used to build the sampled calibration LUT.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    display_calibration_rendering_intent: Option<mondrian_core::IccRenderingIntent>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
struct AppUiRendererAdapterDiagnostics {
    name: String,
    vendor_id: String,
    device_id: String,
    device_type: String,
    driver: String,
    driver_info: String,
    backend: String,
}

impl AppUiRendererAdapterDiagnostics {
    fn from_adapter(adapter: &wgpu::Adapter) -> Self {
        let info = adapter.get_info();
        Self {
            name: info.name,
            vendor_id: format!("{:04x}", info.vendor),
            device_id: format!("{:04x}", info.device),
            device_type: format!("{:?}", info.device_type),
            driver: info.driver,
            driver_info: info.driver_info,
            backend: format!("{:?}", info.backend),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
struct DisplaySnapshotDiagnostics {
    display_name: Option<String>,
    platform: String,
    scale_factor_ppm: u32,
    surface_format: String,
    surface_color_space: String,
    surface_hdr_mode: String,
    requested_viewer_mode: String,
    resolved_output_color_space: String,
    ocio_display: Option<String>,
    ocio_view: Option<String>,
    monitor_profile_status: String,
    hdr_status: String,
    validation_status: String,
    blocker_count: u64,
    blocker_codes: Vec<String>,
    warning_count: u64,
    /// Complete 256-bit Display Output Contract identity.
    contract_sha256: String,
    contract_diagnostic_key: u64,
}

impl DisplaySnapshotDiagnostics {
    fn from_snapshot(snapshot: &mondrian_core::display_contract::DisplayOutputSnapshot) -> Self {
        Self {
            display_name: snapshot.display_id.name.clone(),
            platform: snapshot.platform.to_string(),
            scale_factor_ppm: snapshot.scale_factor.0,
            surface_format: snapshot.surface_format.clone(),
            surface_color_space: snapshot.surface_color_space.clone(),
            surface_hdr_mode: snapshot.surface_hdr_mode.clone(),
            requested_viewer_mode: snapshot.requested_viewer_mode.clone(),
            resolved_output_color_space: snapshot.resolved_output_color_space.clone(),
            ocio_display: snapshot.ocio_display.clone(),
            ocio_view: snapshot.ocio_view.clone(),
            monitor_profile_status: snapshot.monitor_profile_status.to_string(),
            hdr_status: snapshot.hdr_status.to_string(),
            validation_status: snapshot.validation_status.to_string(),
            blocker_count: snapshot.blockers.len() as u64,
            blocker_codes: snapshot.blockers.iter().map(|b| b.code().to_owned()).collect(),
            warning_count: snapshot.warnings.len() as u64,
            contract_sha256: snapshot
                .contract_identity()
                .as_bytes()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<Vec<_>>()
                .join(""),
            contract_diagnostic_key: snapshot.contract_identity().diagnostic_key(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
struct AppUiViewerGpuOutputFrameContext {
    sequence_id: String,
    frame: i64,
    width: u32,
    height: u32,
    external_texture_key: String,
    output_target: AppUiViewerGpuOutputTarget,
    /// Program Output identity before preview-only monitor adaptation.
    output_color_space: ColorSpace,
    /// Local monitor identity after preview-only colorimetric adaptation.
    monitor_color_space: ColorSpace,
    tone_map: bool,
    preview_candidate_id: Option<u64>,
    preview_candidate_state: AppUiViewerGpuOutputPreviewCandidateState,
    display_view: Option<AppUiViewerGpuOutputDisplayView>,
    frame_residency: AppUiViewerGpuOutputFrameResidency,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
enum AppUiViewerGpuOutputTarget {
    Display,
    Export,
    ReferenceOutput,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
struct AppUiViewerGpuOutputDisplayView {
    display: String,
    view: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
enum AppUiDisplayContractRefreshReasonDiagnostic {
    Resize,
    ScaleFactorChanged,
    RoleChanged,
    WindowMoved,
    DisplayPolicyChanged,
    #[cfg(target_os = "macos")]
    NativeDisplayObservation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
enum AppUiViewerGpuOutputPreviewCandidateState {
    Current,
    Transparent,
    Loading,
    Unavailable,
    Ready,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
struct AppUiDisplayOutputContractSnapshot {
    display_target: AppUiDisplayTarget,
    surface_format: AppUiSurfaceFormatDiagnostic,
    surface_color_space: AppUiSurfaceColorSpaceDiagnostic,
    surface_encoding: AppUiSurfaceEncodingDiagnostic,
    surface_hdr_mode: AppUiSurfaceHdrMode,
    display_tone_map_headroom_ppm: Option<u32>,
    available_surface_formats: Vec<AppUiSurfaceFormatDiagnostic>,
    format_color_spaces: Vec<AppUiSurfaceFormatColorSpacesDiagnostic>,
    present_modes: Vec<AppUiPresentModeDiagnostic>,
    alpha_modes: Vec<AppUiCompositeAlphaModeDiagnostic>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
struct AppUiDisplayContractRefreshEvent {
    reason: AppUiDisplayContractRefreshReasonDiagnostic,
    previous: AppUiDisplayOutputContractSnapshot,
    next: AppUiDisplayOutputContractSnapshot,
    renderer_rebuilt: bool,
    display_target_changed: bool,
    surface_format_changed: bool,
    surface_color_space_changed: bool,
    surface_hdr_mode_changed: bool,
    display_tone_map_headroom_changed: bool,
    available_surface_formats_changed: bool,
    format_color_spaces_changed: bool,
    present_modes_changed: bool,
    alpha_modes_changed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum AppUiPresentModeDiagnostic {
    Fifo,
    FifoRelaxed,
    Immediate,
    Mailbox,
    AutoVsync,
    AutoNoVsync,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum AppUiCompositeAlphaModeDiagnostic {
    Auto,
    Opaque,
    PreMultiplied,
    PostMultiplied,
    Inherit,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
struct AppUiSurfaceFormatColorSpacesDiagnostic {
    format: AppUiSurfaceFormatDiagnostic,
    srgb: bool,
    extended_srgb_linear: bool,
    display_p3: bool,
    bt2100_pq: bool,
    bt2100_hlg: bool,
    extended_srgb: bool,
    extended_display_p3: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
enum AppUiDisplayIssueReason {
    HdrOutputRequiresHdrSurface,
    OutputColorSpaceRequiresSurfaceColorSpace,
    ReconfigurationRequired,
    UnsupportedPresentationIntent,
    UnsupportedSurfaceContract,
    /// OS-level ICC profile, EDR, or HDR behavior is not supported on this
    /// platform. Display management cannot guarantee correct color presentation.
    #[allow(dead_code)] // Used by budget evaluator for forward-compat classification
    OsDisplayProfileUnsupported,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
struct AppUiDisplayIssueSummary {
    reason: AppUiDisplayIssueReason,
    output_color_space: ColorSpace,
    preceding_display_contract_refresh: Option<AppUiDisplayContractRefreshEvent>,
    display_target: Option<AppUiDisplayTarget>,
    current_surface_format: Option<AppUiSurfaceFormatDiagnostic>,
    current_surface_color_space: Option<AppUiSurfaceColorSpaceDiagnostic>,
    current_surface_encoding: Option<AppUiSurfaceEncodingDiagnostic>,
    selected_surface_format: Option<AppUiSurfaceFormatDiagnostic>,
    selected_surface_color_space: Option<AppUiSurfaceColorSpaceDiagnostic>,
    selected_surface_encoding: Option<AppUiSurfaceEncodingDiagnostic>,
    surface_hdr_mode: Option<AppUiSurfaceHdrMode>,
    desired_surface_format: Option<AppUiSurfaceFormatDiagnostic>,
    desired_surface_color_space: Option<AppUiSurfaceColorSpaceDiagnostic>,
    desired_surface_encoding: Option<AppUiSurfaceEncodingDiagnostic>,
    desired_surface_hdr_mode: Option<AppUiSurfaceHdrMode>,
    payload_blocker: Option<AppUiDisplayPresentationPayloadBlocker>,
    supported_surface_color_space_count: Option<u8>,
    target_surface_color_space_supported: Option<bool>,
}

impl AppUiViewerGpuOutputTelemetry {
    fn diagnostics(
        &self,
        runtime_report: RenderGpuOutputRuntimeDiagnosticsReport,
    ) -> AppUiViewerGpuOutputDiagnostics {
        let mut display_issue_summary = display_issue_summary(
            self.last_display_contract_blocker,
            self.last_display_presentation_readiness,
        );
        if self.last_display_issue_refresh_generation
            == Some(self.display_contract_refresh_generation)
            && let Some(issue) = display_issue_summary.as_mut()
        {
            issue.preceding_display_contract_refresh = self.last_display_contract_refresh.clone();
        }
        let health = self.health_summary();
        AppUiViewerGpuOutputDiagnostics {
            qualification_run_id: None,
            process_instance_id: None,
            process_id: None,
            qualification_record_sequence: None,
            runtime_image_sha256: None,
            renderer_adapter: None,
            display_target: None,
            invocations: self.invocations,
            non_workspace_skips: self.non_workspace_skips,
            current_skips: self.current_skips,
            loading_skips: self.loading_skips,
            unavailable_skips: self.unavailable_skips,
            invalid_texture_keys: self.invalid_texture_keys,
            display_contract_blockers: self.display_contract_blockers,
            display_contract_hdr_surface_blockers: self.display_contract_hdr_surface_blockers,
            display_contract_surface_color_space_blockers: self
                .display_contract_surface_color_space_blockers,
            display_presentation_reconfigure_candidates: self
                .display_presentation_reconfigure_candidates,
            display_presentation_payload_blockers: self.display_presentation_payload_blockers,
            display_presentation_unsupported_contracts: self
                .display_presentation_unsupported_contracts,
            display_contract_refreshes: self.display_contract_refreshes,
            ui_surface_carrier_active: false,
            ui_surface_carrier_target_rebuilt: false,
            presented_external_texture_batches: 0,
            presented_surface_code_value_batches: 0,
            presented_device_code_value_batches: 0,
            prepare_attempts_timed: self.prepare_attempts_timed,
            accumulated_prepare_duration_us: self.accumulated_prepare_duration_us,
            max_prepare_duration_us: self.max_prepare_duration_us,
            last_prepare_duration_us: self.last_prepare_duration_us,
            record_failures: self.record_failures,
            missing_output_textures: self.missing_output_textures,
            registered_frames: self.registered_frames,
            rejected_external_frames: self.rejected_external_frames,
            stage_total_stages: self.accumulated_stage_diagnostics.total_stages,
            stage_upload_stages: self.accumulated_stage_diagnostics.upload_stages,
            stage_gpu_color_stages: self.accumulated_stage_diagnostics.gpu_color_stages,
            stage_readback_stages: self.accumulated_stage_diagnostics.readback_stages,
            stage_gpu_blockers: self.accumulated_stage_diagnostics.gpu_blockers,
            stage_gpu_shader_module_blockers: self
                .accumulated_stage_diagnostics
                .gpu_blocker_breakdown
                .shader_module_not_prepared,
            stage_gpu_ocio_resource_blockers: self
                .accumulated_stage_diagnostics
                .gpu_blocker_breakdown
                .ocio_resource_bind_group_not_prepared,
            stage_gpu_wrapper_blockers: self
                .accumulated_stage_diagnostics
                .gpu_blocker_breakdown
                .fullscreen_wrapper_not_prepared,
            stage_gpu_render_pipeline_blockers: self
                .accumulated_stage_diagnostics
                .gpu_blocker_breakdown
                .render_pipeline_not_prepared,
            stage_pixels: self.accumulated_stage_diagnostics.stage_pixels,
            accumulated_stage_report: self.accumulated_stage_diagnostics.into(),
            last_stage_report: self.last_stage_diagnostics.map(Into::into),
            spatial_runtime: self.last_spatial_runtime,
            compositor_uniform_arena: self.last_compositor_uniform_arena,
            compositor_texture_bindings: self.last_compositor_texture_bindings,
            compositor_creative_luts: self.last_compositor_creative_luts,
            runtime_report,
            health,
            health_counts: self.health_counts,
            last_frame_context: self.last_frame_context.clone(),
            last_preview_candidate_id: self.last_preview_candidate_id,
            last_preview_candidate_state: self.last_preview_candidate_state,
            last_color_rejection: None,
            last_display_contract_blocker: self.last_display_contract_blocker,
            last_display_presentation_readiness: self.last_display_presentation_readiness,
            recent_display_contract_refreshes: self.recent_display_contract_refreshes.clone(),
            last_display_contract_refresh: self.last_display_contract_refresh.clone(),
            display_issue_summary,
            last_outcome: self.last_outcome,
            display_snapshot: None,
            display_output_contract: None,
            display_calibration_identity_sha256: None,
            display_calibration_rendering_intent: None,
        }
    }

    fn record_invocation(&mut self) {
        self.invocations = self.invocations.saturating_add(1);
        self.last_stage_diagnostics = None;
        self.last_spatial_runtime = None;
        self.last_compositor_uniform_arena = None;
        self.last_compositor_texture_bindings = None;
        self.last_compositor_creative_luts = None;
        self.last_frame_context = None;
        self.last_preview_candidate_id = None;
        self.last_preview_candidate_state = None;
        self.last_display_contract_blocker = None;
        self.last_display_presentation_readiness = None;
        self.last_display_issue_refresh_generation = None;
        self.last_outcome = None;
    }

    fn health_summary(&self) -> AppUiViewerGpuOutputHealthSummary {
        let presentation_ready = self
            .last_display_presentation_readiness
            .map(|readiness| readiness.status == AppUiDisplayPresentationReadinessStatus::Current)
            .unwrap_or(true);
        classify_viewer_gpu_output_health(
            self.last_outcome,
            presentation_ready,
            self.last_stage_diagnostics,
        )
    }

    fn record_preview_candidate_state(
        &mut self,
        state: AppUiViewerGpuOutputPreviewCandidateState,
        preview_candidate_id: Option<u64>,
    ) {
        self.last_preview_candidate_id = preview_candidate_id;
        self.last_preview_candidate_state = Some(state);
    }

    fn record_frame_context(
        &mut self,
        frame: &PreviewGpuFrame,
        external_texture_key: String,
        frame_residency: AppUiViewerGpuOutputFrameResidency,
    ) {
        self.last_frame_context = Some(AppUiViewerGpuOutputFrameContext::from_frame(
            frame,
            external_texture_key,
            frame_residency,
        ));
    }

    fn record_prepare_duration(&mut self, duration: Duration) {
        let elapsed_us = duration.as_micros().min(u128::from(u64::MAX)) as u64;
        self.prepare_attempts_timed = self.prepare_attempts_timed.saturating_add(1);
        self.accumulated_prepare_duration_us =
            self.accumulated_prepare_duration_us.saturating_add(elapsed_us);
        self.max_prepare_duration_us = self.max_prepare_duration_us.max(elapsed_us);
        self.last_prepare_duration_us = Some(elapsed_us);
    }

    fn record_actual_frame_residency(&mut self, residency: AppUiViewerGpuOutputFrameResidency) {
        if let Some(context) = self.last_frame_context.as_mut() {
            context.frame_residency = residency;
        }
    }

    fn record_spatial_runtime(
        &mut self,
        diagnostics: mondrian_renderer::GpuViewerSpatialRuntimeDiagnostics,
    ) {
        self.last_spatial_runtime = Some(diagnostics);
    }

    fn record_compositor_uniform_arena(
        &mut self,
        diagnostics: mondrian_renderer::GpuCompositorUniformArenaDiagnostics,
    ) {
        self.last_compositor_uniform_arena = Some(diagnostics);
    }

    fn record_compositor_texture_bindings(
        &mut self,
        diagnostics: mondrian_renderer::GpuCompositorTextureBindingDiagnostics,
    ) {
        self.last_compositor_texture_bindings = Some(diagnostics);
    }

    fn record_compositor_creative_luts(
        &mut self,
        diagnostics: mondrian_renderer::GpuCreativeLutCacheDiagnostics,
    ) {
        self.last_compositor_creative_luts = Some(diagnostics);
    }

    fn record_non_workspace_skip(&mut self) {
        self.non_workspace_skips = self.non_workspace_skips.saturating_add(1);
        self.last_outcome = Some(AppUiViewerGpuOutputOutcome::NonWorkspace);
        self.record_health_count(AppUiViewerGpuOutputHealthStatus::Waiting);
    }

    fn record_current_skip(&mut self) {
        self.current_skips = self.current_skips.saturating_add(1);
        self.last_outcome = Some(AppUiViewerGpuOutputOutcome::Current);
        self.record_health_count(AppUiViewerGpuOutputHealthStatus::Waiting);
    }

    fn record_loading_skip(&mut self) {
        self.loading_skips = self.loading_skips.saturating_add(1);
        self.last_outcome = Some(AppUiViewerGpuOutputOutcome::Loading);
        self.record_health_count(AppUiViewerGpuOutputHealthStatus::Waiting);
    }

    fn record_unavailable_skip(&mut self) {
        self.unavailable_skips = self.unavailable_skips.saturating_add(1);
        self.last_outcome = Some(AppUiViewerGpuOutputOutcome::Unavailable);
        self.record_health_count(AppUiViewerGpuOutputHealthStatus::Waiting);
    }

    fn record_invalid_texture_key(&mut self) {
        self.invalid_texture_keys = self.invalid_texture_keys.saturating_add(1);
        self.last_outcome = Some(AppUiViewerGpuOutputOutcome::InvalidTextureKey);
        self.record_health_count(AppUiViewerGpuOutputHealthStatus::Waiting);
    }

    fn record_display_contract_blocker(&mut self, blocker: &AppUiDisplayBoundaryBlocker) {
        self.display_contract_blockers = self.display_contract_blockers.saturating_add(1);
        let diagnostics = blocker.diagnostics();
        match diagnostics.kind {
            AppUiDisplayBoundaryBlockerKind::HdrOutputRequiresHdrSurface => {
                self.display_contract_hdr_surface_blockers =
                    self.display_contract_hdr_surface_blockers.saturating_add(1);
            }
            AppUiDisplayBoundaryBlockerKind::OutputColorSpaceRequiresSurfaceColorSpace => {
                self.display_contract_surface_color_space_blockers =
                    self.display_contract_surface_color_space_blockers.saturating_add(1);
            }
        }
        self.last_display_contract_blocker = Some(diagnostics);
        self.last_display_issue_refresh_generation = Some(self.display_contract_refresh_generation);
        self.last_outcome = Some(AppUiViewerGpuOutputOutcome::DisplayContractBlocked);
        self.record_health_count(AppUiViewerGpuOutputHealthStatus::Blocked);
    }

    fn record_display_presentation_readiness(
        &mut self,
        diagnostics: AppUiDisplayPresentationReadinessDiagnostics,
    ) {
        match diagnostics.status {
            AppUiDisplayPresentationReadinessStatus::Current => {
                self.last_display_issue_refresh_generation = None;
            }
            AppUiDisplayPresentationReadinessStatus::ReconfigurationRequired => {
                self.display_presentation_reconfigure_candidates =
                    self.display_presentation_reconfigure_candidates.saturating_add(1);
                self.last_display_issue_refresh_generation =
                    Some(self.display_contract_refresh_generation);
            }
            AppUiDisplayPresentationReadinessStatus::UnsupportedPresentationIntent
            | AppUiDisplayPresentationReadinessStatus::UnsupportedSurfaceContract => {
                self.display_presentation_unsupported_contracts =
                    self.display_presentation_unsupported_contracts.saturating_add(1);
                self.last_display_issue_refresh_generation =
                    Some(self.display_contract_refresh_generation);
            }
        }
        self.last_display_presentation_readiness = Some(diagnostics);
    }

    fn record_display_contract_refresh(
        &mut self,
        reason: DisplayOutputContractRefreshReason,
        previous: &AppUiDisplayOutputContract,
        next: &AppUiDisplayOutputContract,
        renderer_rebuilt: bool,
    ) {
        self.display_contract_refreshes = self.display_contract_refreshes.saturating_add(1);
        self.display_contract_refresh_generation =
            self.display_contract_refresh_generation.saturating_add(1);
        let event = AppUiDisplayContractRefreshEvent::new(reason, previous, next, renderer_rebuilt);
        if self.recent_display_contract_refreshes.len()
            >= APP_UI_DISPLAY_CONTRACT_REFRESH_HISTORY_LIMIT
        {
            self.recent_display_contract_refreshes.remove(0);
        }
        self.recent_display_contract_refreshes.push(event.clone());
        self.last_display_contract_refresh = Some(event);
    }

    fn record_record_failure(&mut self) {
        self.record_failures = self.record_failures.saturating_add(1);
        self.last_outcome = Some(AppUiViewerGpuOutputOutcome::RecordFailed);
        self.record_health_count(AppUiViewerGpuOutputHealthStatus::Failed);
    }

    fn record_missing_output_texture(&mut self) {
        self.missing_output_textures = self.missing_output_textures.saturating_add(1);
        self.last_outcome = Some(AppUiViewerGpuOutputOutcome::OutputTextureMissing);
        self.record_health_count(AppUiViewerGpuOutputHealthStatus::Failed);
    }

    fn record_registered_frame(&mut self, diagnostics: RenderColorStageDiagnostics) {
        self.registered_frames = self.registered_frames.saturating_add(1);
        self.accumulated_stage_diagnostics.accumulate(diagnostics);
        self.last_stage_diagnostics = Some(diagnostics);
        self.last_outcome = Some(AppUiViewerGpuOutputOutcome::Registered);
        self.record_health_count(self.health_summary().status);
    }

    fn record_rejected_external_frame(&mut self, diagnostics: RenderColorStageDiagnostics) {
        self.rejected_external_frames = self.rejected_external_frames.saturating_add(1);
        self.accumulated_stage_diagnostics.accumulate(diagnostics);
        self.last_stage_diagnostics = Some(diagnostics);
        self.last_outcome = Some(AppUiViewerGpuOutputOutcome::ExternalFrameRejected);
        self.record_health_count(AppUiViewerGpuOutputHealthStatus::Rejected);
    }

    fn record_health_count(&mut self, status: AppUiViewerGpuOutputHealthStatus) {
        self.health_counts.record(status);
    }
}

impl AppUiViewerGpuOutputFrameContext {
    fn from_frame(
        frame: &PreviewGpuFrame,
        external_texture_key: String,
        frame_residency: AppUiViewerGpuOutputFrameResidency,
    ) -> Self {
        Self {
            sequence_id: frame.sequence_id.to_string(),
            frame: frame.frame,
            width: frame.width,
            height: frame.height,
            external_texture_key,
            output_target: AppUiViewerGpuOutputTarget::from(frame.program_output_boundary.target()),
            output_color_space: frame.program_output_boundary.output_color_space(),
            monitor_color_space: frame.monitor_adaptation.monitor_color_space(),
            tone_map: frame.program_output_boundary.tone_map(),
            preview_candidate_id: Some(frame.candidate_id()),
            preview_candidate_state: AppUiViewerGpuOutputPreviewCandidateState::Ready,
            display_view: frame.program_output_boundary.ocio_display_view().map(|display_view| {
                AppUiViewerGpuOutputDisplayView {
                    display: display_view.display.clone(),
                    view: display_view.view.clone(),
                }
            }),
            frame_residency,
        }
    }
}

impl From<ProgramOutputRole> for AppUiViewerGpuOutputTarget {
    fn from(target: ProgramOutputRole) -> Self {
        match target {
            ProgramOutputRole::Display => Self::Display,
            ProgramOutputRole::Export => Self::Export,
            ProgramOutputRole::ReferenceOutput => Self::ReferenceOutput,
        }
    }
}

fn display_issue_summary(
    blocker: Option<AppUiDisplayBoundaryBlockerDiagnostics>,
    readiness: Option<AppUiDisplayPresentationReadinessDiagnostics>,
) -> Option<AppUiDisplayIssueSummary> {
    if let Some(blocker) = blocker {
        return Some(AppUiDisplayIssueSummary::from_contract_blocker(blocker));
    }
    readiness.and_then(AppUiDisplayIssueSummary::from_presentation_readiness)
}

impl AppUiDisplayIssueSummary {
    fn from_contract_blocker(blocker: AppUiDisplayBoundaryBlockerDiagnostics) -> Self {
        let reason = match blocker.kind {
            AppUiDisplayBoundaryBlockerKind::HdrOutputRequiresHdrSurface => {
                AppUiDisplayIssueReason::HdrOutputRequiresHdrSurface
            }
            AppUiDisplayBoundaryBlockerKind::OutputColorSpaceRequiresSurfaceColorSpace => {
                AppUiDisplayIssueReason::OutputColorSpaceRequiresSurfaceColorSpace
            }
        };
        Self {
            reason,
            output_color_space: blocker.output_color_space,
            preceding_display_contract_refresh: None,
            display_target: None,
            current_surface_format: None,
            current_surface_color_space: None,
            current_surface_encoding: None,
            selected_surface_format: Some(blocker.selected_surface_format),
            selected_surface_color_space: Some(blocker.selected_surface_color_space),
            selected_surface_encoding: Some(blocker.selected_surface_encoding),
            surface_hdr_mode: Some(blocker.surface_hdr_mode),
            desired_surface_format: None,
            desired_surface_color_space: target_display_surface_color_space(
                blocker.output_color_space,
            ),
            desired_surface_encoding: target_display_surface_color_space(
                blocker.output_color_space,
            )
            .map(|_| {
                app_ui_surface_encoding_for_intent(AppUiSurfacePresentationIntent::DisplayOutput(
                    blocker.output_color_space,
                ))
            })
            .map(app_ui_surface_encoding_diagnostic),
            desired_surface_hdr_mode: target_display_surface_color_space(
                blocker.output_color_space,
            )
            .map(|_| app_ui_surface_hdr_mode_for_output(blocker.output_color_space)),
            payload_blocker: None,
            supported_surface_color_space_count: Some(blocker.supported_surface_color_space_count),
            target_surface_color_space_supported: Some(
                blocker.supports_output_surface_color_space(),
            ),
        }
    }

    fn from_presentation_readiness(
        readiness: AppUiDisplayPresentationReadinessDiagnostics,
    ) -> Option<Self> {
        let reason = match readiness.status {
            AppUiDisplayPresentationReadinessStatus::Current => return None,
            AppUiDisplayPresentationReadinessStatus::ReconfigurationRequired => {
                AppUiDisplayIssueReason::ReconfigurationRequired
            }
            AppUiDisplayPresentationReadinessStatus::UnsupportedPresentationIntent => {
                AppUiDisplayIssueReason::UnsupportedPresentationIntent
            }
            AppUiDisplayPresentationReadinessStatus::UnsupportedSurfaceContract => {
                AppUiDisplayIssueReason::UnsupportedSurfaceContract
            }
        };
        Some(Self {
            reason,
            output_color_space: readiness.output_color_space,
            preceding_display_contract_refresh: None,
            display_target: None,
            current_surface_format: Some(readiness.current_surface_format),
            current_surface_color_space: Some(readiness.current_surface_color_space),
            current_surface_encoding: Some(readiness.current_surface_encoding),
            selected_surface_format: None,
            selected_surface_color_space: None,
            selected_surface_encoding: None,
            surface_hdr_mode: Some(readiness.current_surface_hdr_mode),
            desired_surface_format: readiness.desired_surface_format,
            desired_surface_color_space: readiness.desired_surface_color_space,
            desired_surface_encoding: readiness.desired_surface_encoding,
            desired_surface_hdr_mode: readiness.desired_surface_hdr_mode,
            payload_blocker: readiness.payload_blocker,
            supported_surface_color_space_count: None,
            target_surface_color_space_supported: readiness
                .desired_surface_color_space
                .map(|desired| desired != AppUiSurfaceColorSpaceDiagnostic::Other),
        })
    }
}

impl AppUiDisplayOutputContractSnapshot {
    fn from_contract(contract: &AppUiDisplayOutputContract) -> Self {
        Self {
            display_target: contract.display_target.clone(),
            surface_format: app_ui_surface_format_diagnostic(contract.surface_color.format),
            surface_color_space: app_ui_surface_color_space_diagnostic(
                contract.surface_color.color_space,
            ),
            surface_encoding: app_ui_surface_encoding_diagnostic(contract.surface_color.encoding),
            surface_hdr_mode: contract.surface_color.hdr_mode,
            display_tone_map_headroom_ppm: app_ui_display_tone_map_headroom_ppm(
                &contract.display_hdr_info,
            ),
            available_surface_formats: contract
                .available_formats
                .iter()
                .copied()
                .map(app_ui_surface_format_diagnostic)
                .collect(),
            format_color_spaces: contract
                .format_color_spaces
                .iter()
                .map(AppUiSurfaceFormatColorSpacesDiagnostic::from_contract)
                .collect(),
            present_modes: contract
                .present_modes
                .iter()
                .copied()
                .map(app_ui_present_mode_diagnostic)
                .collect(),
            alpha_modes: contract
                .alpha_modes
                .iter()
                .copied()
                .map(app_ui_composite_alpha_mode_diagnostic)
                .collect(),
        }
    }
}

impl AppUiDisplayContractRefreshEvent {
    fn new(
        reason: DisplayOutputContractRefreshReason,
        previous: &AppUiDisplayOutputContract,
        next: &AppUiDisplayOutputContract,
        renderer_rebuilt: bool,
    ) -> Self {
        Self {
            reason: AppUiDisplayContractRefreshReasonDiagnostic::from_reason(reason),
            previous: AppUiDisplayOutputContractSnapshot::from_contract(previous),
            next: AppUiDisplayOutputContractSnapshot::from_contract(next),
            renderer_rebuilt,
            display_target_changed: previous.display_target != next.display_target,
            surface_format_changed: previous.surface_color.format != next.surface_color.format,
            surface_color_space_changed: previous.surface_color.color_space
                != next.surface_color.color_space,
            surface_hdr_mode_changed: previous.surface_color.hdr_mode
                != next.surface_color.hdr_mode,
            display_tone_map_headroom_changed: app_ui_display_tone_map_headroom_ppm(
                &previous.display_hdr_info,
            ) != app_ui_display_tone_map_headroom_ppm(
                &next.display_hdr_info,
            ),
            available_surface_formats_changed: previous.available_formats != next.available_formats,
            format_color_spaces_changed: previous.format_color_spaces != next.format_color_spaces,
            present_modes_changed: previous.present_modes != next.present_modes,
            alpha_modes_changed: previous.alpha_modes != next.alpha_modes,
        }
    }
}

impl AppUiSurfaceFormatColorSpacesDiagnostic {
    fn from_contract(value: &AppUiSurfaceFormatColorSpaces) -> Self {
        Self {
            format: app_ui_surface_format_diagnostic(value.format),
            srgb: value.srgb,
            extended_srgb_linear: value.extended_srgb_linear,
            display_p3: value.display_p3,
            bt2100_pq: value.bt2100_pq,
            bt2100_hlg: value.bt2100_hlg,
            extended_srgb: value.extended_srgb,
            extended_display_p3: value.extended_display_p3,
        }
    }
}

impl AppUiDisplayBoundaryBlockerDiagnostics {
    fn supports_output_surface_color_space(self) -> bool {
        match target_display_surface_color_space(self.output_color_space) {
            Some(AppUiSurfaceColorSpaceDiagnostic::Srgb) => self.supports_srgb,
            Some(AppUiSurfaceColorSpaceDiagnostic::DisplayP3) => self.supports_display_p3,
            Some(AppUiSurfaceColorSpaceDiagnostic::ExtendedSrgbLinear) => {
                self.supports_extended_srgb_linear
            }
            Some(AppUiSurfaceColorSpaceDiagnostic::ExtendedSrgb) => self.supports_extended_srgb,
            Some(AppUiSurfaceColorSpaceDiagnostic::ExtendedDisplayP3) => {
                self.supports_extended_display_p3
            }
            Some(AppUiSurfaceColorSpaceDiagnostic::Bt2100Pq) => self.supports_bt2100_pq,
            Some(AppUiSurfaceColorSpaceDiagnostic::Bt2100Hlg) => self.supports_bt2100_hlg,
            Some(AppUiSurfaceColorSpaceDiagnostic::Other) | None => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DisplayOutputContractRefreshReason {
    SurfaceLifecycle(SurfaceLifecycleReason),
    WindowMoved,
    DisplayPolicyChanged,
    #[cfg(target_os = "macos")]
    NativeDisplayObservation,
}

impl AppUiDisplayContractRefreshReasonDiagnostic {
    fn from_reason(reason: DisplayOutputContractRefreshReason) -> Self {
        match reason {
            DisplayOutputContractRefreshReason::SurfaceLifecycle(
                SurfaceLifecycleReason::Resize,
            ) => Self::Resize,
            DisplayOutputContractRefreshReason::SurfaceLifecycle(
                SurfaceLifecycleReason::ScaleFactorChanged,
            ) => Self::ScaleFactorChanged,
            DisplayOutputContractRefreshReason::SurfaceLifecycle(
                SurfaceLifecycleReason::RoleChanged,
            ) => Self::RoleChanged,
            DisplayOutputContractRefreshReason::WindowMoved => Self::WindowMoved,
            DisplayOutputContractRefreshReason::DisplayPolicyChanged => Self::DisplayPolicyChanged,
            #[cfg(target_os = "macos")]
            DisplayOutputContractRefreshReason::NativeDisplayObservation => {
                Self::NativeDisplayObservation
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct SurfaceLifecycleUpdate {
    reconfigure_surface: bool,
    relayout_root: bool,
    request_redraw: bool,
    bounds: Option<Rect>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AppUiEventLoopStage {
    DrainActions,
    RedrawRequested,
    PrepareViewerGpuPreview,
    RefreshIfDirty,
    PaintAndRender,
    PollBackgroundTasks,
    AdvancePlaybackClock,
}

impl AppUiEventLoopStage {
    const COUNT: usize = 7;

    const fn index(self) -> usize {
        match self {
            Self::DrainActions => 0,
            Self::RedrawRequested => 1,
            Self::PrepareViewerGpuPreview => 2,
            Self::RefreshIfDirty => 3,
            Self::PaintAndRender => 4,
            Self::PollBackgroundTasks => 5,
            Self::AdvancePlaybackClock => 6,
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::DrainActions => "drain_actions",
            Self::RedrawRequested => "redraw_requested",
            Self::PrepareViewerGpuPreview => "prepare_viewer_gpu_preview",
            Self::RefreshIfDirty => "refresh_if_dirty",
            Self::PaintAndRender => "paint_and_render",
            Self::PollBackgroundTasks => "poll_background_tasks",
            Self::AdvancePlaybackClock => "advance_playback_clock",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct AppUiEventLoopStageStats {
    calls: u64,
    slow_calls: u64,
    accumulated_duration_us: u64,
    max_duration_us: u64,
    last_duration_us: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct AppUiEventLoopTelemetry {
    stages: [AppUiEventLoopStageStats; AppUiEventLoopStage::COUNT],
}

impl AppUiEventLoopTelemetry {
    fn record_stage_duration(&mut self, stage: AppUiEventLoopStage, duration: Duration) {
        let duration_us = duration.as_micros().min(u128::from(u64::MAX)) as u64;
        let stats = &mut self.stages[stage.index()];
        let previous_max = stats.max_duration_us;
        stats.calls = stats.calls.saturating_add(1);
        stats.accumulated_duration_us = stats.accumulated_duration_us.saturating_add(duration_us);
        stats.max_duration_us = stats.max_duration_us.max(duration_us);
        stats.last_duration_us = Some(duration_us);
        if duration_us >= APP_UI_EVENT_LOOP_SLOW_STAGE_BUDGET_US {
            stats.slow_calls = stats.slow_calls.saturating_add(1);
            if duration_us >= previous_max {
                tracing::warn!(
                    stage = stage.as_str(),
                    duration_us,
                    max_duration_us = stats.max_duration_us,
                    slow_calls = stats.slow_calls,
                    budget_us = APP_UI_EVENT_LOOP_SLOW_STAGE_BUDGET_US,
                    "app UI event loop stage exceeded responsiveness budget"
                );
            }
        }
    }

    #[cfg(test)]
    fn stage_stats(&self, stage: AppUiEventLoopStage) -> AppUiEventLoopStageStats {
        self.stages[stage.index()]
    }
}

struct AppUiWindowSession {
    // Move-only generation members are transferred to the non-UI progress
    // domain by explicit shutdown. `Drop` is fallback-only; the Window thread
    // never directly joins or cancels GPU work.
    viewer_gpu_device_progress: ViewerGpuDeviceGenerationMember<ViewerGpuDeviceProgressOwner>,
    surface_generation_id: AppUiSurfaceGenerationId,
    role: AppUiWindowRole,
    workspace_placement: WorkspaceWindowPlacement,
    accessibility: Option<super::accessibility::WindowAccessibility>,
    event_loop_proxy: Option<winit::event_loop::EventLoopProxy<AppUiUserEvent>>,
    window: Arc<winit::window::Window>,
    surface: Arc<wgpu::Surface<'static>>,
    surface_acquisition: Option<SurfaceAcquisition>,
    retiring_surface_acquisitions: Vec<SurfaceAcquisition>,
    surface_acquisition_receipts: Vec<SurfaceAcquisitionShutdown>,
    config: wgpu::SurfaceConfiguration,
    display_output_contract: AppUiDisplayOutputContract,
    display_snapshot: Option<mondrian_core::display_contract::DisplayOutputSnapshot>,
    #[cfg(target_os = "macos")]
    next_native_display_observation: Instant,
    display_calibration: Option<Arc<mondrian_core::display_calibration::DisplayCalibrationLut3d>>,
    renderer_adapter: AppUiRendererAdapterDiagnostics,
    color_engine: mondrian_core::ColorEngine,
    display_management_policy: mondrian_core::color_models::DisplayManagementPolicy,
    frame_renderer: AppUiFrameRenderer,
    web_panels: super::extensions::web::Panels,
    renderer_device: wgpu::Device,
    renderer_queue: wgpu::Queue,
    viewer_gpu_execution: ViewerGpuDeviceGenerationMember<ViewerGpuExecutionRuntime>,
    viewer_gpu_profile: Option<mondrian_renderer::profile::GpuTimestampQueryRing>,
    viewer_gpu_presentation: WindowViewerGpuPresentationState,
    viewer_gpu_submissions: ViewerGpuSubmissionLifecycle<
        WindowViewerGpuSubmissionOwner,
        ViewerHeterogeneousGpuCompletedBatch,
    >,
    /// Bounded CPU-complete ticketless horizon. It owns no GPU submission or
    /// presentation lease; an exact entry may either become the immediate
    /// successor or acquire the current Frame Demand after a clock jump.
    staged_viewer_gpu_successors: PreviewGpuFrameStaging,
    /// Capacity-one current candidate waiting for device cache preparation.
    /// Retains the original ticket, Broker lease and media guards locally.
    pending_viewer_backend_frame: Option<Box<PreviewGpuFrame>>,
    viewer_gpu_deferred_cleanup: WindowViewerGpuDeferredCleanup,
    program_scopes_registered: bool,
    program_scopes_submission_id: Option<ViewerGpuSubmissionId>,
    program_scopes_refresh_requested: bool,
    program_scopes_analysis_identity: Option<(WaveformMode, ProgramScopeScale, ProgramScopesTap)>,
    viewer_gpu_output_telemetry: AppUiViewerGpuOutputTelemetry,
    render_diagnostic_reporter: AppUiRenderDiagnosticReporter,
    router: EventRouter,
    ui_runtime: WinitUiRuntime,
    last_cursor: Point,
    gestures: gesture::GestureInput,
    openfx_input: super::openfx_input::OpenFxViewerInput,
    last_window_cursor_icon: Option<winit::window::CursorIcon>,
    current_bounds: std::cell::Cell<Rect>,
    modifiers_state: Modifiers,
    pending_initial_redraw: bool,
    event_loop_failure: Option<String>,
    event_loop_telemetry: AppUiEventLoopTelemetry,
    playback_thread_scheduling: mondrian_platform::PlaybackThreadScheduling,
}

fn attach_window_accessibility(
    session: &mut AppUiWindowSession,
    event_loop: &winit::event_loop::ActiveEventLoop,
) {
    let proxy = session
        .event_loop_proxy
        .as_ref()
        .expect("active window has an accessibility event proxy")
        .clone();
    session.accessibility = Some(super::accessibility::WindowAccessibility::new(
        event_loop,
        &session.window,
        proxy,
    ));
}

fn synchronize_playback_thread_scheduling(host: &AppUiHost, session: &mut AppUiWindowSession) {
    if let Err(error) = session.playback_thread_scheduling.synchronize(host.is_playback_active()) {
        tracing::warn!(%error, "native playback thread scheduling unavailable");
    }
}

#[cfg(feature = "validation")]
const fn validation_window_advances_playback(surface_reopen_active: bool) -> bool {
    !surface_reopen_active
}

fn drive_window_playback_clock(
    host: &mut AppUiHost,
    session: &mut AppUiWindowSession,
    advance: bool,
) -> bool {
    let started = Instant::now();
    let changed = if advance {
        synchronize_playback_thread_scheduling(host, session);
        let changed = host.advance_playback_clock(Instant::now(), session.current_bounds.get());
        synchronize_playback_thread_scheduling(host, session);
        changed
    } else {
        false
    };
    session
        .event_loop_telemetry
        .record_stage_duration(AppUiEventLoopStage::AdvancePlaybackClock, started.elapsed());
    changed
}

fn poll_window_background_tasks(
    host: &mut AppUiHost,
    session: &mut AppUiWindowSession,
) -> AppUiBackgroundTaskPollOutcome {
    let poll_started = Instant::now();
    let outcome = host.poll_background_tasks(session.current_bounds.get());
    // A submitted heterogeneous batch may still reference every allocation
    // owned by this runtime. Product-policy trim/reconfigure decisions remain
    // pending until exact GPU completion retires that batch.
    if !session.viewer_gpu_submissions.is_occupied() {
        host.apply_preview_execution_resource_decision(&mut *session.viewer_gpu_execution);
    }
    session.event_loop_telemetry.record_stage_duration(
        AppUiEventLoopStage::PollBackgroundTasks,
        poll_started.elapsed(),
    );
    outcome
}

/// Window-owned state retained from queue submission through actual GPU
/// completion.
///
/// The complete frame remains here because its media-protection leases are the
/// Frame Store's native-resource ledger authority. A renderer-retained AVFrame
/// protects the physical decoder object but cannot replace those leases.
struct WindowViewerGpuSubmissionOwner {
    frame: Box<PreviewGpuFrame>,
    #[cfg(feature = "validation")]
    frame_context: AppUiViewerGpuOutputFrameContext,
    terminal: Option<PreviewGpuHeterogeneousExecution>,
    texture_key: ExternalTextureKey,
    texture_registered: bool,
    output_lease: Option<ViewerGpuPresentationOutputLease>,
    presentation: ViewerExternalTexturePresentation,
    stage_diagnostics: RenderColorStageDiagnostics,
    program_scopes: Option<mondrian_renderer::GpuProgramScopesRecord>,
    program_scopes_requested: bool,
    program_scopes_analysis_identity: Option<(WaveformMode, ProgramScopeScale, ProgramScopesTap)>,
}

impl WindowViewerGpuSubmissionOwner {
    fn publication_artifact(&self) -> WindowViewerGpuArtifact {
        WindowViewerGpuArtifact {
            texture_key: self.texture_key.clone(),
            program_scopes: self.program_scopes.clone(),
            program_scopes_requested: self.program_scopes_requested,
            program_scopes_analysis_identity: self.program_scopes_analysis_identity,
            #[cfg(feature = "validation")]
            frame_context: self.frame_context.clone(),
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum WindowViewerGpuDeferredCleanup {
    #[default]
    None,
    ClearFrameResources,
    Reset,
}

struct WindowViewerGpuArtifact {
    texture_key: ExternalTextureKey,
    program_scopes: Option<mondrian_renderer::GpuProgramScopesRecord>,
    program_scopes_requested: bool,
    program_scopes_analysis_identity: Option<(WaveformMode, ProgramScopeScale, ProgramScopesTap)>,
    #[cfg(feature = "validation")]
    frame_context: AppUiViewerGpuOutputFrameContext,
}

impl WindowViewerGpuArtifact {
    fn texture_key(&self) -> &ExternalTextureKey {
        &self.texture_key
    }

    #[cfg(feature = "validation")]
    fn frame_context(&self) -> &AppUiViewerGpuOutputFrameContext {
        &self.frame_context
    }
}

type WindowViewerGpuPublishedOutput = ViewerGpuPhysicalPublication<
    crate::app::preview_execution::PreviewOutputKey,
    WindowViewerGpuArtifact,
    ViewerGpuPresentationOutputLease,
>;

type WindowViewerGpuPublicationSlots = ViewerGpuPublicationSlots<
    crate::app::preview_execution::PreviewOutputKey,
    WindowViewerGpuArtifact,
    ViewerGpuPresentationOutputLease,
>;

/// Window-only ownership of the texture registration currently published by the Viewer.
#[derive(Default)]
struct WindowViewerGpuPresentationState {
    publications: WindowViewerGpuPublicationSlots,
    presentation: Option<ViewerExternalTexturePresentation>,
    backdrop: Option<mondrian_renderer::GpuDisplayCalibrationBackdrop>,
}

impl WindowViewerGpuPresentationState {
    fn published_output(&self) -> Option<&WindowViewerGpuPublishedOutput> {
        self.publications.current()
    }

    fn take_published_output_for_submission(
        &mut self,
        submission_id: ViewerGpuSubmissionId,
    ) -> Option<WindowViewerGpuPublishedOutput> {
        self.publications.take_for_submission(submission_id)
    }

    fn presentation(&self) -> Option<ViewerExternalTexturePresentation> {
        self.presentation
    }

    fn set_presentation(
        &mut self,
        presentation: ViewerExternalTexturePresentation,
        backdrop: Option<mondrian_renderer::GpuDisplayCalibrationBackdrop>,
    ) {
        self.presentation = Some(presentation);
        self.backdrop = backdrop;
    }

    fn take_presentation(&mut self) -> bool {
        self.backdrop = None;
        self.presentation.take().is_some()
    }

    fn clear(&mut self) -> [Option<WindowViewerGpuPublishedOutput>; 2] {
        self.presentation = None;
        self.backdrop = None;
        self.publications.drain()
    }
}

struct WindowViewerGpuGenerationRetirement {
    runtime: mondrian_renderer::ViewerGpuExecutionRetirement,
    profile: Option<mondrian_renderer::profile::GpuTimestampQueryRing>,
    device_generation: ViewerGpuDeviceGenerationId,
    lifecycle: ViewerGpuSubmissionLifecycle<
        WindowViewerGpuSubmissionOwner,
        ViewerHeterogeneousGpuCompletedBatch,
    >,
    _presentation: WindowViewerGpuPresentationState,
    _renderer_device: wgpu::Device,
    _renderer_queue: wgpu::Queue,
    _deferred_cleanup: WindowViewerGpuDeferredCleanup,
    _completed_submissions: Vec<
        ViewerGpuCompletedSubmission<
            WindowViewerGpuSubmissionOwner,
            ViewerHeterogeneousGpuCompletedBatch,
        >,
    >,
    _lost_submission_owners: Vec<WindowViewerGpuSubmissionOwner>,
    native_retirement_error_logged: bool,
    profiling_retirement_error_logged: bool,
}

#[derive(Debug, thiserror::Error)]
enum WindowViewerGpuGenerationRetirementTakeError {
    #[error("Window Viewer GPU generation has no live progress owner")]
    MissingProgressOwner,
    #[error("Window Viewer GPU generation lost its execution runtime")]
    MissingExecutionRuntime,
}

impl ViewerGpuDeviceGenerationRetirement for WindowViewerGpuGenerationRetirement {
    fn label(&self) -> &'static str {
        "Window Viewer GPU device generation"
    }

    fn poll_retirement(
        &mut self,
        terminal: Option<&ViewerGpuDeviceGenerationTerminal>,
    ) -> Option<crate::app::viewer_gpu_device_progress::ViewerGpuDeviceGenerationRetirementReceipt>
    {
        let renderer = match self.runtime.poll() {
            Ok(receipt) => receipt,
            Err(error) => {
                if !self.native_retirement_error_logged {
                    tracing::error!(
                        %error,
                        "Window Viewer GPU retirement could not prove native copy-fence progress"
                    );
                    self.native_retirement_error_logged = true;
                }
                None
            }
        };

        match self.lifecycle.poll(Instant::now()) {
            ViewerGpuSubmissionPoll::Completed(completed) => {
                self._completed_submissions.push(completed);
            }
            ViewerGpuSubmissionPoll::RetiredAfterQuarantine(retired) => {
                tracing::warn!(
                    submission_id = retired.submission_id.get(),
                    reason = ?retired.reason,
                    "Window Viewer force-retired a quarantined GPU submission whose completion callback was lost"
                );
                self._lost_submission_owners.push(retired.owner);
            }
            ViewerGpuSubmissionPoll::Idle
            | ViewerGpuSubmissionPoll::Pending { .. }
            | ViewerGpuSubmissionPoll::QuarantineStarted(_) => {}
        }

        // Actual wgpu loss is safe terminal evidence for wgpu work only. The
        // independent D3D decoder-copy fence above must still be ready before
        // the media/lifecycle owner can move out of the callback slot.
        if renderer.is_some()
            && terminal.is_some_and(ViewerGpuDeviceGenerationTerminal::wgpu_work_is_terminal)
            && self.lifecycle.is_occupied()
        {
            self._lost_submission_owners
                .extend(self.lifecycle.retire_owners_after_wgpu_device_loss());
        }

        // Actual device loss invalidates query work as it does other wgpu
        // work. Do not submit counter resolution to a lost device. Ordinary
        // progress/telemetry errors still require a real retirement receipt.
        if let Some(profile) = &mut self.profile
            && !terminal.is_some_and(ViewerGpuDeviceGenerationTerminal::wgpu_work_is_terminal)
        {
            let ready = match profile.poll_after_device_progress() {
                Ok(ready) => ready,
                Err(error) => {
                    if !self.profiling_retirement_error_logged {
                        tracing::error!(%error, "Window GPU profiling retirement failed");
                        self.profiling_retirement_error_logged = true;
                    }
                    false
                }
            };
            trace_window_gpu_profile_samples(profile, Some(self.device_generation));
            if !ready {
                return None;
            }
        }
        if self.lifecycle.is_occupied() {
            return None;
        }
        renderer.map(|renderer| {
            crate::app::viewer_gpu_device_progress::ViewerGpuDeviceGenerationRetirementReceipt {
                renderer: Some(renderer),
            }
        })
    }
}

impl Drop for AppUiWindowSession {
    fn drop(&mut self) {
        if self.viewer_gpu_device_progress.generation_id().is_none() {
            // A replacement shell has not yet received the shared generation;
            // it has no execution runtime or upload worker to retire.
            return;
        }
        match self.take_viewer_gpu_generation_retirement() {
            Ok((progress, retirement)) => progress.retire_device_generation(retirement),
            Err(error) => tracing::error!(%error),
        }
    }
}

/// Independent publication and device-generation closure facts for an active
/// Window session. Publication cleanup failure never suppresses the raw GPU
/// worker/Renderer receipt.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AppUiActiveWindowGpuShutdownEvidence {
    surface_generation: u64,
    device_generation: Option<u64>,
    publication_cleanup: Result<(), String>,
    retirement: AppUiWindowGpuRetirementEvidence,
    surface_acquisitions: Result<SurfaceAcquisitionsShutdown, String>,
}

impl AppUiActiveWindowGpuShutdownEvidence {
    pub(super) fn qualifies_normal_runtime(&self) -> bool {
        self.surface_generation != 0
            && self.device_generation.is_some_and(|generation| generation != 0)
            && self.publication_cleanup.is_ok()
            && self
                .surface_acquisitions
                .as_ref()
                .is_ok_and(|evidence| evidence.qualifies_for(self.surface_generation, false))
            && matches!(
                &self.retirement,
                AppUiWindowGpuRetirementEvidence::Retired(evidence)
                    if evidence.qualifies_created_inventory(true)
                        && evidence.wake_callbacks.registrations_accepted > 0
            )
    }

    fn qualification_failure(&self) -> Option<String> {
        (!self.qualifies_normal_runtime())
            .then(|| format!("Window Viewer GPU generation did not close cleanly: {self:?}"))
    }

    #[cfg(any(test, feature = "validation"))]
    pub(super) const fn generation_identity(&self) -> Option<(u64, u64)> {
        match self.device_generation {
            Some(device_generation) if self.surface_generation != 0 && device_generation != 0 => {
                Some((self.surface_generation, device_generation))
            }
            Some(_) | None => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum AppUiWindowGpuRetirementEvidence {
    Retired(ViewerGpuDeviceProgressShutdownEvidence),
    OwnershipFault(AppUiWindowGpuOwnershipFault),
    ShutdownPanicked(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
enum AppUiWindowGpuOwnershipFault {
    MissingProgressOwner,
    MissingExecutionRuntime,
}

#[cfg(feature = "validation")]
struct AppUiSurfaceDeviceReopenTransition {
    surface_generation_before: u64,
    surface_generation_after: u64,
    device_generation_before: u64,
    device_generation_after: u64,
    shutdown_receipt_json: String,
    shutdown_receipt_sha256: String,
}

pub(super) fn request_app_ui_device(
    adapter: &wgpu::Adapter,
) -> Result<mondrian_renderer::GpuContext, mondrian_core::MondrianError> {
    let working_texture_features =
        product_gpu_working_texture_device_features(adapter).map_err(|error| {
            mondrian_core::MondrianError::GpuInitFailed { reason: error.to_string() }
        })?;
    let descriptor = wgpu::DeviceDescriptor {
        required_features: native_video_texture_device_features(adapter.features())
            | ocio_lut_filtering_device_features(adapter.features())
            | mondrian_renderer::program_scopes_device_features(adapter.features())
            | working_texture_features
            | if mondrian_renderer::profile::profiling_enabled() {
                adapter.features() & wgpu::Features::TIMESTAMP_QUERY
            } else {
                wgpu::Features::empty()
            },
        ..wgpu::DeviceDescriptor::default()
    };
    pollster::block_on(mondrian_renderer::GpuContext::open_on(adapter, &descriptor))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum AppUiPreActiveWindowStartupStage {
    HostOwned,
    WindowCreated,
    SurfaceCreated,
    AdapterSelected,
    DeviceQueueCreated,
    ViewerGpuProgressStarted,
    PreviewWakerInstalled,
    WindowPrepared,
    WindowActivated,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum AppUiPreActiveViewerGpuShutdownEvidence {
    NotStarted,
    Shutdown(Option<crate::app::viewer_gpu_startup::ViewerGpuStartupShutdownEvidence>),
    ShutdownPanicked(String),
}

impl AppUiPreActiveViewerGpuShutdownEvidence {
    fn all_created_resources_released(&self) -> bool {
        match self {
            Self::NotStarted => true,
            Self::Shutdown(Some(evidence)) => evidence.all_created_resources_released(),
            Self::Shutdown(None) | Self::ShutdownPanicked(_) => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct AppUiPreActiveWindowShutdownEvidence {
    last_stage: AppUiPreActiveWindowStartupStage,
    rust_native_authority_released_on_event_loop_thread: bool,
    viewer_gpu: AppUiPreActiveViewerGpuShutdownEvidence,
}

impl AppUiPreActiveWindowShutdownEvidence {
    pub(super) fn all_created_resources_released(&self) -> bool {
        self.rust_native_authority_released_on_event_loop_thread
            && self.viewer_gpu.all_created_resources_released()
    }
}

struct AppUiPreActiveWindowStartupFailure {
    primary: String,
    shutdown: Box<AppUiPreActiveWindowShutdownEvidence>,
}

struct AppUiInitialWindowCandidate {
    preview_work_event_proxy: winit::event_loop::EventLoopProxy<AppUiUserEvent>,
    preview_work_watch: PreviewWorkWatch,
    preview_work_event_pending: Arc<AtomicBool>,
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
    session: AppUiWindowSession,
    session_bounds: Rect,
}

fn prepare_initial_window_candidate(
    event_loop: &winit::event_loop::ActiveEventLoop,
    preview_work_event_proxy: winit::event_loop::EventLoopProxy<AppUiUserEvent>,
    host: &AppUiHost,
    deadline: Instant,
) -> Result<AppUiInitialWindowCandidate, AppUiPreActiveWindowStartupFailure> {
    // The initial native carrier must match the already-owned Host mode.
    // An opened Project must not allocate and immediately replace a Startup surface.
    let role = window_role_for_mode(host.mode());
    catch_pre_active_window_construction(deadline, |last_stage, viewer_gpu_startup| {
        let startup_window = Arc::new(
            event_loop
                .create_window(window_attributes_for_role(role, event_loop, None))
                .map_err(|error| format!("could not create startup Window: {error}"))?,
        );
        *last_stage = AppUiPreActiveWindowStartupStage::WindowCreated;
        #[cfg(windows)]
        fit_window_to_work_area(&startup_window, role, WorkspaceWindowPlacement::default());

        let instance_desc = wgpu::InstanceDescriptor::new_without_display_handle_from_env();
        let instance = wgpu::Instance::new(instance_desc);
        let startup_surface = instance
            .create_surface(startup_window.clone())
            .map_err(|error| format!("could not create startup Surface: {error}"))?;
        *last_stage = AppUiPreActiveWindowStartupStage::SurfaceCreated;

        let adapter = pollster::block_on(request_adapter_with_native_video_preference(
            &instance,
            &wgpu::RequestAdapterOptions {
                compatible_surface: Some(&startup_surface),
                power_preference: wgpu::PowerPreference::HighPerformance,
                ..Default::default()
            },
        ))
        .map_err(|_| "No suitable GPU adapter".to_owned())?;
        *last_stage = AppUiPreActiveWindowStartupStage::AdapterSelected;

        let adapter_info = adapter.get_info();
        crate::app_ui::about_dialog::SYSTEM_INFO
            .set(crate::app_ui::about_dialog::AboutSystemInfo {
                pkg_version: env!("CARGO_PKG_VERSION").to_owned(),
                rust_version: env!("CARGO_PKG_RUST_VERSION").to_owned(),
                os: if cfg!(windows) {
                    "Windows"
                } else {
                    std::env::consts::OS
                }
                .to_owned(),
                arch: std::env::consts::ARCH.to_owned(),
                os_version: String::new(),
                wgpu_backend: format!("{:?}", adapter_info.backend),
                gpu_name: adapter_info.name,
            })
            .ok();

        let context = request_app_ui_device(&adapter)
            .map_err(|error| format!("could not create startup Device/Queue: {error}"))?;
        let device = (*context.device).clone();
        let queue = (*context.queue).clone();
        *last_stage = AppUiPreActiveWindowStartupStage::DeviceQueueCreated;

        #[cfg(any(target_os = "linux", target_os = "windows"))]
        host.observe_viewer_gpu_device_local_bytes(
            mondrian_renderer::query_gpu_device_memory_capacity(&device)
                .map(mondrian_renderer::GpuDeviceMemoryCapacity::device_local_bytes),
        );

        *viewer_gpu_startup = Some(
            crate::app::viewer_gpu_startup::ViewerGpuStartupOwner::new(
                &device,
                &queue,
                ViewerGpuDeviceProgressWake::default(),
            )
            .map_err(|error| format!("could not start Viewer GPU progress: {error}"))?,
        );
        *last_stage = AppUiPreActiveWindowStartupStage::ViewerGpuProgressStarted;
        let viewer_gpu_completion_event_proxy = preview_work_event_proxy.clone();
        viewer_gpu_startup
            .as_ref()
            .ok_or("startup GPU owner missing")?
            .install_native_waker(move || {
                viewer_gpu_completion_event_proxy
                    .send_event(AppUiUserEvent::ViewerGpuCompletion)
                    .is_ok()
            });

        let preview_work_watch = host.preview_work_watch();
        let preview_work_event_pending = Arc::new(AtomicBool::new(false));
        let worker_event_pending = Arc::clone(&preview_work_event_pending);
        let worker_event_proxy = preview_work_event_proxy.clone();
        if let Err(failure) = preview_work_watch.install_waker(move || {
            queue_preview_work_event(&worker_event_pending, || {
                worker_event_proxy.send_event(AppUiUserEvent::PreviewWork).is_ok()
            });
        }) {
            let (reason, callback) = failure.into_parts();
            drop(callback);
            return Err(reason.to_string());
        }
        *last_stage = AppUiPreActiveWindowStartupStage::PreviewWakerInstalled;

        let startup = viewer_gpu_startup
            .as_mut()
            .ok_or_else(|| "Viewer GPU startup owner was lost before preparation".to_owned())?;
        let prepared_session = AppUiPreparedWindowSession::prepare(
            role,
            startup_window,
            startup_surface,
            &adapter,
            &device,
            &queue,
            host,
            Some((startup, &context)),
        )
        .map_err(|error| error.to_string())?;
        *last_stage = AppUiPreActiveWindowStartupStage::WindowPrepared;
        let activated_session =
            prepared_session.activate(Some(startup)).map_err(|error| error.to_string())?;
        *last_stage = AppUiPreActiveWindowStartupStage::WindowActivated;
        let (session, session_bounds) = activated_session.into_parts();

        Ok::<_, String>(AppUiInitialWindowCandidate {
            preview_work_event_proxy,
            preview_work_watch,
            preview_work_event_pending,
            instance,
            adapter,
            device,
            queue,
            session,
            session_bounds,
        })
    })
}

fn publish_initial_window_candidate(
    host: &mut AppUiHost,
    candidate: &AppUiInitialWindowCandidate,
) -> Result<(), String> {
    let session = &candidate.session;
    let session_bounds = candidate.session_bounds;
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        publish_active_window_session(host, session, session_bounds)
            .map_err(|error| error.to_string())?;
        let _ = host.set_system_theme_preset(winit_theme_to_theme_preset(session.window.theme()));
        tracing::info!(
            surface_generation = session.surface_generation_id.get(),
            device_generation = session
                .viewer_gpu_device_progress
                .generation_id()
                .map(ViewerGpuDeviceGenerationId::get),
            "UI initialized — {}x{}",
            session.config.width,
            session.config.height
        );
        Ok::<_, String>(())
    }))
    .map_err(|payload| {
        crate::app::execution_panic_diagnostic::execution_panic_diagnostic(
            payload,
            "initial Window Host publication",
        )
        .to_string()
    })?
}

fn catch_pre_active_window_construction<T>(
    deadline: Instant,
    build: impl FnOnce(
        &mut AppUiPreActiveWindowStartupStage,
        &mut Option<crate::app::viewer_gpu_startup::ViewerGpuStartupOwner>,
    ) -> Result<T, String>,
) -> Result<T, AppUiPreActiveWindowStartupFailure> {
    let mut last_stage = AppUiPreActiveWindowStartupStage::HostOwned;
    let mut viewer_gpu_startup = None;
    let build = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        build(&mut last_stage, &mut viewer_gpu_startup)
    }));
    match build {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(primary)) => Err(close_pre_active_native_construction(
            primary,
            last_stage,
            viewer_gpu_startup,
            deadline,
        )),
        Err(payload) => Err(close_pre_active_native_construction(
            crate::app::execution_panic_diagnostic::execution_panic_diagnostic(
                payload,
                "pre-active Window construction",
            )
            .to_string(),
            last_stage,
            viewer_gpu_startup,
            deadline,
        )),
    }
}

fn close_pre_active_native_construction(
    primary: String,
    last_stage: AppUiPreActiveWindowStartupStage,
    viewer_gpu_startup: Option<crate::app::viewer_gpu_startup::ViewerGpuStartupOwner>,
    deadline: Instant,
) -> AppUiPreActiveWindowStartupFailure {
    let viewer_gpu = match viewer_gpu_startup {
        None => AppUiPreActiveViewerGpuShutdownEvidence::NotStarted,
        Some(startup) => match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            startup.shutdown_until(deadline)
        })) {
            Ok(evidence) => AppUiPreActiveViewerGpuShutdownEvidence::Shutdown(evidence),
            Err(payload) => AppUiPreActiveViewerGpuShutdownEvidence::ShutdownPanicked(
                crate::app::execution_panic_diagnostic::execution_panic_diagnostic(
                    payload,
                    "pre-active Viewer GPU shutdown",
                )
                .to_string(),
            ),
        },
    };
    AppUiPreActiveWindowStartupFailure {
        primary,
        shutdown: Box::new(AppUiPreActiveWindowShutdownEvidence {
            last_stage,
            // The construction closure has returned or unwound before this
            // evidence is built, so its Window/Surface/Adapter/Device owners
            // have been consumed on the event-loop thread. This is not a claim
            // that the OS compositor or native driver reported termination.
            rust_native_authority_released_on_event_loop_thread: true,
            viewer_gpu,
        }),
    }
}

#[cfg(feature = "validation")]
#[allow(clippy::too_many_arguments)]
fn reopen_window_surface_and_device(
    elwt: &winit::event_loop::ActiveEventLoop,
    instance: &wgpu::Instance,
    adapter: &wgpu::Adapter,
    device: &mut wgpu::Device,
    queue: &mut wgpu::Queue,
    host: &mut AppUiHost,
    session: &mut AppUiWindowSession,
    event_proxy: &winit::event_loop::EventLoopProxy<AppUiUserEvent>,
    deadline: Instant,
    history: &RefCell<super::window_generation_history::WindowGenerationHistory>,
) -> Result<AppUiSurfaceDeviceReopenTransition, Box<dyn std::error::Error>> {
    let surface_generation_before = session.surface_generation_id.get();
    let device_generation_before = session
        .viewer_gpu_device_progress
        .generation_id()
        .ok_or("Window Viewer GPU device generation is missing")?
        .get();

    use super::window_generation_history::WindowGenerationEvent;
    history.borrow_mut().push(WindowGenerationEvent::Began {
        surface_generation: surface_generation_before,
        device_generation: device_generation_before,
    });
    // Keep the partial owner outside the caught construction scope, exactly as
    // initial Window startup does. Errors and panics retain the same raw receipt.
    let candidate = catch_pre_active_window_construction(deadline, |stage, startup_owner| {
        let next_window = Arc::new(
            elwt.create_window(window_attributes_for_role(
                session.role,
                elwt,
                Some(session),
            ))
            .map_err(|error| error.to_string())?,
        );
        *stage = AppUiPreActiveWindowStartupStage::WindowCreated;
        let next_surface = instance
            .create_surface(next_window.clone())
            .map_err(|error| error.to_string())?;
        *stage = AppUiPreActiveWindowStartupStage::SurfaceCreated;
        let context = request_app_ui_device(adapter).map_err(|error| error.to_string())?;
        let next_device = (*context.device).clone();
        let next_queue = (*context.queue).clone();
        *stage = AppUiPreActiveWindowStartupStage::DeviceQueueCreated;
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        host.observe_viewer_gpu_device_local_bytes(
            mondrian_renderer::query_gpu_device_memory_capacity(&next_device)
                .map(mondrian_renderer::GpuDeviceMemoryCapacity::device_local_bytes),
        );
        *startup_owner = Some(
            crate::app::viewer_gpu_startup::ViewerGpuStartupOwner::new(
                &next_device,
                &next_queue,
                ViewerGpuDeviceProgressWake::default(),
            )
            .map_err(|error| error.to_string())?,
        );
        *stage = AppUiPreActiveWindowStartupStage::ViewerGpuProgressStarted;
        let startup = startup_owner.as_mut().ok_or("candidate GPU startup owner missing")?;
        let completion_proxy = event_proxy.clone();
        startup.install_native_waker(move || {
            completion_proxy.send_event(AppUiUserEvent::ViewerGpuCompletion).is_ok()
        });
        let prepared = AppUiPreparedWindowSession::prepare(
            session.role,
            next_window,
            next_surface,
            adapter,
            &next_device,
            &next_queue,
            host,
            Some((startup, &context)),
        )
        .map_err(|error| error.to_string())?;
        *stage = AppUiPreActiveWindowStartupStage::WindowPrepared;
        let after_surface = prepared.surface_generation_id().get();
        let after_device = startup.generation_id().get();
        if after_surface == surface_generation_before || after_device == device_generation_before {
            return Err("Surface/device recovery reused a consumed generation identity".to_owned());
        }
        let activated = prepared.activate(Some(startup)).map_err(|error| error.to_string())?;
        *stage = AppUiPreActiveWindowStartupStage::WindowActivated;
        Ok((
            activated,
            next_device,
            next_queue,
            after_surface,
            after_device,
        ))
    });
    let (activated, next_device, next_queue, surface_generation_after, device_generation_after) =
        match candidate {
            Ok(candidate) => candidate,
            Err(failure) => {
                history
                    .borrow_mut()
                    .push(WindowGenerationEvent::CandidateFailed { shutdown: *failure.shutdown });
                return Err(failure.primary.into());
            }
        };
    let (mut retired_session, bounds) = activated.into_parts();
    retired_session.workspace_placement = session.workspace_placement;
    // After this swap the outer session owns the candidate even if retirement
    // or publication fails. Always close the old owner before inspecting facts.
    let (shutdown_receipt_json, shutdown_receipt_sha256) = with_window_candidate_installed(
        session,
        &mut retired_session,
        |active_session, retired_session| {
            history.borrow_mut().push(WindowGenerationEvent::Activated {
                surface_generation: surface_generation_after,
                device_generation: device_generation_after,
            });
            let shutdown = catch_window_viewer_gpu_shutdown(retired_session, host, deadline);
            history
                .borrow_mut()
                .push(WindowGenerationEvent::Retired { shutdown: shutdown.clone() });
            if let Some(error) = shutdown.qualification_failure() {
                return Err::<_, Box<dyn std::error::Error>>(error.into());
            }
            let AppUiWindowGpuRetirementEvidence::Retired(raw) = shutdown.retirement else {
                return Err("old Window generation has no raw GPU retirement".into());
            };
            let sealed = seal_clean_viewer_gpu_shutdown(
                raw,
                surface_generation_before,
                device_generation_before,
                shutdown.surface_acquisitions.map_err(|error| {
                    format!("old Surface acquisition shutdown missing: {error}")
                })?,
            )?;
            retired_session.window.set_visible(false);
            publish_active_window_session(host, active_session, bounds)?;
            Ok::<_, Box<dyn std::error::Error>>(sealed)
        },
    )?;
    session.event_loop_proxy = retired_session.event_loop_proxy.take();
    attach_window_accessibility(session, elwt);
    session.window.set_visible(true);
    session.window.request_redraw();
    *device = next_device;
    *queue = next_queue;
    drop(retired_session);
    Ok(AppUiSurfaceDeviceReopenTransition {
        surface_generation_before,
        surface_generation_after,
        device_generation_before,
        device_generation_after,
        shutdown_receipt_json,
        shutdown_receipt_sha256,
    })
}

#[cfg(feature = "validation")]
fn publish_surface_reopen_validation_failure(
    validation: &AppUiSurfaceDeviceReopenValidation,
    error: impl Into<String>,
) {
    let error = error.into();
    match validation.result.lock() {
        Ok(mut result) if result.is_none() => *result = Some(Err(error)),
        Ok(_) => {}
        Err(_) => tracing::error!("Surface/device reopen result lock poisoned"),
    }
}

#[cfg(feature = "validation")]
#[allow(clippy::too_many_arguments)]
fn advance_surface_device_reopen_validation(
    validation: &mut AppUiSurfaceDeviceReopenValidation,
    frame_result: crate::app_ui::rendering::AppUiFrameResult,
    elwt: &winit::event_loop::ActiveEventLoop,
    instance: &wgpu::Instance,
    adapter: &wgpu::Adapter,
    device: &mut wgpu::Device,
    queue: &mut wgpu::Queue,
    host: &mut AppUiHost,
    session: &mut AppUiWindowSession,
    event_proxy: &winit::event_loop::EventLoopProxy<AppUiUserEvent>,
) -> Result<bool, Box<dyn std::error::Error>> {
    if Instant::now() >= validation.deadline {
        return Err("Surface/device reopen validation deadline elapsed".into());
    }
    let Some(picture) = exact_presented_surface_picture(host, session, frame_result) else {
        return Ok(false);
    };
    let phase = std::mem::replace(
        &mut validation.state,
        AppUiSurfaceDeviceReopenValidationState::Complete,
    );
    match phase {
        AppUiSurfaceDeviceReopenValidationState::AwaitingOriginalPicture(request) => {
            let sequence_binding_sha256 = {
                let app = host.app_state();
                crate::app::endurance_playback::current_sequence_binding_sha256(&app)
                    .ok_or("Surface/device reopen requires one active Sequence")?
            };
            let transition = reopen_window_surface_and_device(
                elwt,
                instance,
                adapter,
                device,
                queue,
                host,
                session,
                event_proxy,
                validation.deadline,
                &validation.generation_history,
            )?;
            validation.state = AppUiSurfaceDeviceReopenValidationState::AwaitingReopenedPicture(
                Box::new(AppUiSurfaceDeviceReopenAwaitingPicture {
                    request,
                    sequence_binding_sha256,
                    original_picture: picture,
                    surface_generation_before: transition.surface_generation_before,
                    surface_generation_after: transition.surface_generation_after,
                    device_generation_before: transition.device_generation_before,
                    device_generation_after: transition.device_generation_after,
                    shutdown_receipt_json: transition.shutdown_receipt_json,
                    shutdown_receipt_sha256: transition.shutdown_receipt_sha256,
                }),
            );
            Ok(false)
        }
        AppUiSurfaceDeviceReopenValidationState::AwaitingReopenedPicture(awaiting) => {
            let AppUiSurfaceDeviceReopenAwaitingPicture {
                request,
                sequence_binding_sha256,
                original_picture,
                surface_generation_before,
                surface_generation_after,
                device_generation_before,
                device_generation_after,
                shutdown_receipt_json,
                shutdown_receipt_sha256,
            } = *awaiting;
            let current_binding = {
                let app = host.app_state();
                crate::app::endurance_playback::current_sequence_binding_sha256(&app)
                    .ok_or("reopened Surface lost its active Sequence binding")?
            };
            let current_surface_generation = session.surface_generation_id.get();
            let current_device_generation = session
                .viewer_gpu_device_progress
                .generation_id()
                .ok_or("reopened Surface lost its device generation owner")?
                .get();
            if current_binding != sequence_binding_sha256
                || picture != original_picture
                || current_surface_generation != surface_generation_after
                || current_device_generation != device_generation_after
            {
                return Err(
                    "reopened Surface did not present the exact original Timeline picture contract"
                        .into(),
                );
            }
            let (_, original_picture_sha256) = canonical_json_and_sha256(&original_picture)?;
            let (reopened_picture_json, reopened_picture_sha256) =
                canonical_json_and_sha256(&picture)?;
            if original_picture_sha256 != reopened_picture_sha256 {
                return Err(
                    "reopened Surface picture digest differs from the original presentation".into(),
                );
            }
            let (reopened_contract_json, reopened_contract_sha256) =
                canonical_json_and_sha256(&AppUiReopenedSurfaceContract {
                    schema_version: 2,
                    surface_generation: surface_generation_after,
                    device_generation: device_generation_after,
                    actual_surface_presented: true,
                    original_picture_sha256: &original_picture_sha256,
                    reopened_picture_json: &reopened_picture_json,
                    reopened_picture_sha256: &reopened_picture_sha256,
                })?;
            let receipt = EnduranceRecoveryOperationReceipt::from_surface_device_reopen_facts(
                SurfaceDeviceReopenFacts {
                    cycle_index: request.cycle_index,
                    operation_id: request.operation_id,
                    sequence_binding_sha256,
                    surface_generation_before,
                    surface_generation_after,
                    device_generation_before,
                    device_generation_after,
                    shutdown_receipt_json,
                    shutdown_receipt_sha256,
                    reopened_contract_json,
                    reopened_contract_sha256,
                },
            )?;
            let mut result = validation
                .result
                .lock()
                .map_err(|_| "Surface/device reopen result lock poisoned")?;
            if result.is_some() {
                return Err("Surface/device reopen validation produced duplicate evidence".into());
            }
            *result = Some(Ok(receipt));
            validation.state = AppUiSurfaceDeviceReopenValidationState::Complete;
            Ok(true)
        }
        AppUiSurfaceDeviceReopenValidationState::Complete => {
            Err("Surface/device reopen validation advanced after completion".into())
        }
    }
}

/// Run the app UI Mondrian editor window.
pub fn run_app_ui() -> Result<(), Box<dyn std::error::Error>> {
    if let Err(error) = super::extensions::reload() {
        tracing::warn!(%error, "extensions unavailable, starting with built-ins");
    }
    use super::preferences_store::{app_ui_preferences_path, load_app_ui_preferences_from};
    let path = app_ui_preferences_path();
    let preferences = load_app_ui_preferences_from(&path);
    let state = AppState::new_with_audio_output_layout(preferences.audio_output_layout);
    run_app_ui_with_initial_state(state, (preferences, path))
}

/// Run the real product Window/modal/router/native Question qualification.
///
/// The request names existing author data, not an editor capability. The ordinary
/// Inspector/Preview/bank paths must issue all actual service ownership. This
/// command prints one bounded JSON report and consumes Window/App/EventLoop
/// owners. Float pixel acceptance and physical OS termination are separate gates.
#[cfg(feature = "validation")]
pub fn run_app_ui_native_question_validation_file(
    request_path: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    use super::native_question_validation::{
        NativeQuestionWindowPump, NativeQuestionWindowReport, NativeQuestionWindowRequest,
    };
    let mut bytes = Vec::new();
    File::open(request_path)?.take(16 * 1024 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > 16 * 1024 {
        return Err("Question validation request exceeds 16 KiB".into());
    }
    let request: NativeQuestionWindowRequest = serde_json::from_slice(&bytes)?;
    let _ = request.deadline(Instant::now())?;
    let mut app = AppState::new();
    let setup = (|| -> anyhow::Result<()> {
        use crate::app::product_action::{
            ProductAction, VisualEffectInstallOpenFxBundlePayload, VisualEffectProductAction,
            VisualEffectTargetPayload,
        };
        anyhow::ensure!(
            request.project.is_absolute() && request.bundle.is_absolute(),
            "validation project and bundle must be explicit absolute paths"
        );
        app.open_project_file(request.project.clone())?;
        anyhow::ensure!(
            app.active_sequence_id() == Some(request.sequence),
            "request Sequence must be the actual active project Sequence"
        );
        app.dispatch_action(
            ProductAction::VisualEffect(VisualEffectProductAction::InstallOpenFxBundle(
                VisualEffectInstallOpenFxBundlePayload {
                    path: request.bundle.clone(),
                    context: crate::openfx_host::OpenFxContext::Filter,
                },
            ))
            .into_external_action(),
        )?;
        if !app.primary_selected_effect().is_some_and(|selected| {
            selected.clip.clip_id == request.clip && selected.effect_id == request.effect
        }) {
            app.dispatch_action(
                ProductAction::VisualEffect(VisualEffectProductAction::Select(
                    VisualEffectTargetPayload { clip_id: request.clip, effect_id: request.effect },
                ))
                .into_external_action(),
            )?;
        }
        Ok(())
    })();
    let pump = match setup
        .map_err(|error| error.to_string())
        .and_then(|()| NativeQuestionWindowPump::new(request, &app))
    {
        Ok(pump) => pump,
        Err(error) => {
            let shutdown_deadline = window_consuming_shutdown_deadline(None, Instant::now());
            let shutdown = app.shutdown_for_endurance(shutdown_deadline);
            let report = NativeQuestionWindowReport {
                app_owners_released: shutdown.all_resources_released(),
                app_shutdown: Some(format!("{shutdown:?}")),
                failures: vec![error],
                ..Default::default()
            };
            println!("{}", serde_json::to_string(&report)?);
            return Err(
                "Question validation setup failed; report contains actual App cleanup".into(),
            );
        }
    };
    let mut event_loop = match AppUiReusableEventLoop::new() {
        Ok(event_loop) => event_loop,
        Err(error) => {
            let shutdown_deadline = window_consuming_shutdown_deadline(None, Instant::now());
            let shutdown = app.shutdown_for_endurance(shutdown_deadline);
            let report = NativeQuestionWindowReport {
                app_owners_released: shutdown.all_resources_released(),
                app_shutdown: Some(format!("{shutdown:?}")),
                failures: vec![error.to_string()],
                ..Default::default()
            };
            println!("{}", serde_json::to_string(&report)?);
            return Err("Question validation could not construct the actual EventLoop".into());
        }
    };
    let validation = Rc::new(RefCell::new(pump));
    let returned_state: AppUiValidationReturnSlot = Rc::new(RefCell::new(None));
    let run = run_app_ui_with_initial_state_on_event_loop(
        event_loop.event_loop_mut(),
        app,
        None,
        None,
        Some(Rc::clone(&validation)),
        Some(Rc::clone(&returned_state)),
    );
    let mut report = std::mem::take(&mut validation.borrow_mut().report);
    if let Err(error) = run {
        report.failures.push(error.to_string());
    }
    let returned = returned_state.borrow_mut().take();
    if let Some(AppUiValidationReturnedState { app_state, shutdown, shutdown_deadline }) = returned
    {
        let native = AppUiWindowNativeReturnEvidence::after_window_function_return();
        let outer = match shutdown {
            AppUiValidationWindowShutdown::PendingActive { runtime, host, gpu } => Some(
                AppUiWindowOuterShutdownEvidence::active_exited(runtime, host, gpu, native),
            ),
            AppUiValidationWindowShutdown::PendingActivePublicationFailure {
                runtime,
                host,
                gpu,
            } => Some(AppUiWindowOuterShutdownEvidence::active_publication_failed(
                runtime, host, gpu, native,
            )),
            AppUiValidationWindowShutdown::Complete(evidence) => Some(evidence),
            AppUiValidationWindowShutdown::PendingHostActive { .. } => {
                report.failures.push(
                    "actual Window returned before background Runtime shutdown evidence".to_owned(),
                );
                None
            }
            AppUiValidationWindowShutdown::IncompleteHostFallback { host } => {
                report.failures.push(format!(
                    "incomplete actual Window consuming Host shutdown: {host:?}"
                ));
                None
            }
        };
        report.window_owners_released =
            outer.as_ref().is_some_and(|evidence| evidence.all_owned_authority_released());
        report.window_shutdown = outer.map(|evidence| format!("{evidence:?}"));
        let app_shutdown = app_state.shutdown_for_endurance(shutdown_deadline);
        report.app_owners_released = app_shutdown.all_resources_released();
        report.app_shutdown = Some(format!("{app_shutdown:?}"));
    } else {
        report
            .failures
            .push("actual Window returned without its consuming App owner handback".to_owned());
    }
    report.event_loop_owner_released = event_loop.shutdown().rust_owner_released();
    if report.completed.is_none() {
        report.failures.push(
            "original native invocation did not publish matching current feedback".to_owned(),
        );
    }
    if report.reply.is_none() {
        report
            .failures
            .push("no real routed reply was accepted for the original service".to_owned());
    }
    if !report.window_owners_released
        || !report.app_owners_released
        || !report.event_loop_owner_released
    {
        report
            .failures
            .push("actual owner-consuming shutdown did not qualify".to_owned());
    }
    report.passed = report.failures.is_empty();
    println!("{}", serde_json::to_string(&report)?);
    if report.passed {
        Ok(())
    } else {
        Err("real Question Window qualification failed; see JSON report".into())
    }
}

/// Process-local reusable desktop event-loop owner for endurance validation.
///
/// Winit permits only one event-loop owner per process on the supported
/// desktop platforms. Each validation run is an orthogonal Window/GPU session;
/// no Window or device owner crosses a return from `run_on_demand`.
#[cfg(feature = "validation")]
pub(crate) struct AppUiReusableEventLoop {
    event_loop: winit::event_loop::EventLoop<AppUiUserEvent>,
}

#[cfg(feature = "validation")]
impl AppUiReusableEventLoop {
    pub(crate) fn new() -> Result<Self, AppUiEventLoopConstructionFailure> {
        #[cfg(target_os = "macos")]
        mondrian_platform::prepare_macos_application()?;
        Ok(Self {
            event_loop: winit::event_loop::EventLoop::<AppUiUserEvent>::with_user_event()
                .build()
                .map_err(AppUiEventLoopConstructionFailure::from)?,
        })
    }

    fn event_loop_mut(&mut self) -> &mut winit::event_loop::EventLoop<AppUiUserEvent> {
        &mut self.event_loop
    }

    pub(crate) fn shutdown(self) -> AppUiEventLoopShutdownEvidence {
        let Self { event_loop } = self;
        drop(event_loop);
        AppUiEventLoopShutdownEvidence::after_owner_drop()
    }

    pub(crate) fn reopen_surface_device_with_pump(
        &mut self,
        initial_state: AppState,
        recovery_pump: crate::app::endurance_product_runtime::EnduranceSurfaceRecoveryPump,
        cycle_index: u32,
        operation_id: String,
        timeout: Duration,
    ) -> AppUiSurfaceDeviceReopenRun {
        run_app_ui_surface_device_reopen_validation_returning_state_inner(
            self.event_loop_mut(),
            initial_state,
            Some(recovery_pump),
            cycle_index,
            operation_id,
            timeout,
        )
    }
}

/// Preserve a published operation failure independently of loop and cleanup failures.
#[cfg(feature = "validation")]
fn merge_window_operation_result<T>(
    published: Option<Result<T, String>>,
    window: Result<(), String>,
    cleanup: Option<String>,
) -> Result<T, String> {
    let result = match (published, window) {
        (Some(Err(primary)), Err(window)) => {
            Err(format!("{primary}; Window execution also failed: {window}"))
        }
        (_, Err(window)) => Err(window),
        (Some(result), Ok(())) => result,
        (None, Ok(())) => {
            Err("Surface/device reopen validation exited without a receipt".to_owned())
        }
    };
    match (result, cleanup) {
        (Err(primary), Some(cleanup)) => Err(format!(
            "{primary}; Window owner cleanup also failed: {cleanup}"
        )),
        (Ok(_), Some(cleanup)) => Err(cleanup),
        (result, None) => result,
    }
}

fn merge_window_cleanup_failures(first: Option<String>, second: Option<String>) -> Option<String> {
    match (first, second) {
        (Some(first), Some(second)) => Some(format!("{first}; {second}")),
        (Some(failure), None) | (None, Some(failure)) => Some(failure),
        (None, None) => None,
    }
}

#[cfg(any(not(target_os = "windows"), test, feature = "validation"))]
fn with_window_candidate_installed<T, R>(
    active: &mut T,
    candidate: &mut T,
    operation: impl FnOnce(&T, &mut T) -> R,
) -> R {
    std::mem::swap(active, candidate);
    operation(active, candidate)
}

#[derive(Debug, thiserror::Error)]
enum AppUiEventLoopFailure {
    #[error("App UI event loop failed: {0}")]
    Execution(String),
    #[error("{0}")]
    Panicked(String),
    #[error("{primary}; Window callback also failed: {callback}")]
    Multiple {
        primary: Box<AppUiEventLoopFailure>,
        callback: String,
    },
}

fn catch_app_ui_event_loop(
    run: impl FnOnce() -> Result<(), winit::error::EventLoopError>,
) -> Result<(), AppUiEventLoopFailure> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)) {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(AppUiEventLoopFailure::Execution(error.to_string())),
        Err(payload) => Err(AppUiEventLoopFailure::Panicked(
            crate::app::execution_panic_diagnostic::execution_panic_diagnostic(
                payload,
                "App UI event loop",
            )
            .to_string(),
        )),
    }
}

fn merge_app_ui_event_loop_failure(
    event_loop_result: Result<(), AppUiEventLoopFailure>,
    callback_failure: Option<String>,
) -> Result<(), AppUiEventLoopFailure> {
    match (event_loop_result, callback_failure) {
        (Ok(()), Some(callback)) => Err(AppUiEventLoopFailure::Execution(callback)),
        (Err(primary), Some(callback)) => {
            Err(AppUiEventLoopFailure::Multiple { primary: Box::new(primary), callback })
        }
        (result, None) => result,
    }
}

fn catch_window_viewer_gpu_shutdown(
    session: &mut AppUiWindowSession,
    host: &AppUiHost,
    deadline: Instant,
) -> AppUiActiveWindowGpuShutdownEvidence {
    let surface_generation = session.surface_generation_id.get();
    let device_generation = session
        .viewer_gpu_device_progress
        .generation_id()
        .map(ViewerGpuDeviceGenerationId::get);
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        session.shutdown_viewer_gpu_until(host, deadline)
    })) {
        Ok(evidence) => evidence,
        Err(payload) => {
            let diagnostic = crate::app::execution_panic_diagnostic::execution_panic_diagnostic(
                payload,
                "Window Viewer GPU shutdown",
            );
            AppUiActiveWindowGpuShutdownEvidence {
                surface_generation,
                device_generation,
                publication_cleanup: Ok(()),
                retirement: AppUiWindowGpuRetirementEvidence::ShutdownPanicked(
                    diagnostic.to_string(),
                ),
                surface_acquisitions: Err(
                    "Window shutdown panicked before complete surface closure evidence".into(),
                ),
            }
        }
    }
}

fn run_app_ui_with_initial_state(
    initial_state: AppState,
    preferences: (super::preferences_store::AppUiPreferences, PathBuf),
) -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(target_os = "macos")]
    mondrian_platform::prepare_macos_application()?;
    let mut event_loop =
        winit::event_loop::EventLoop::<AppUiUserEvent>::with_user_event().build()?;
    run_app_ui_with_initial_state_on_event_loop(
        &mut event_loop,
        initial_state,
        Some(preferences),
        #[cfg(feature = "validation")]
        None,
        #[cfg(feature = "validation")]
        None,
        #[cfg(feature = "validation")]
        None,
    )
}

fn run_app_ui_with_initial_state_on_event_loop(
    event_loop: &mut winit::event_loop::EventLoop<AppUiUserEvent>,
    initial_state: AppState,
    preferences: Option<(super::preferences_store::AppUiPreferences, PathBuf)>,
    #[cfg(feature = "validation")] mut surface_reopen_validation: Option<
        AppUiSurfaceDeviceReopenValidation,
    >,
    #[cfg(feature = "validation")] question_validation: Option<
        Rc<RefCell<super::native_question_validation::NativeQuestionWindowPump>>,
    >,
    #[cfg(feature = "validation")] validation_return: Option<AppUiValidationReturnSlot>,
) -> Result<(), Box<dyn std::error::Error>> {
    let platform = SystemPlatformService;
    let tracing_guard = init_product_tracing(&platform);
    mondrian_renderer::profile::init_profiling();
    #[cfg(feature = "validation")]
    let validation_shutdown_deadline =
        surface_reopen_validation.as_ref().map(|validation| validation.deadline);
    let product_startup_deadline =
        || Instant::now().checked_add(Duration::from_secs(5)).unwrap_or_else(Instant::now);
    #[cfg(feature = "validation")]
    let host_startup_deadline = validation_shutdown_deadline
        .or_else(|| question_validation.as_ref().map(|validation| validation.borrow().deadline))
        .unwrap_or_else(product_startup_deadline);
    #[cfg(not(feature = "validation"))]
    let host_startup_deadline = product_startup_deadline();
    // Evidence identity is immutable process startup work. Reading and hashing
    // the executable must finish before live Window callbacks collect a frame.
    if viewer_gpu_output_diagnostics_output_path().is_some() {
        let _ = viewer_runtime_image_sha256();
    }
    #[cfg(feature = "validation")]
    let background_runtime = match AppUiBackgroundRuntimeOwner::start(host_startup_deadline) {
        Ok(owner) => owner,
        Err(failure) => {
            let closed = failure.shutdown_until(host_startup_deadline);
            let runtime_shutdown = closed.shutdown;
            let runtime_cleanup_released = runtime_shutdown.all_created_resources_released();
            if let Some(return_slot) = validation_return.as_ref() {
                *return_slot.borrow_mut() = Some(AppUiValidationReturnedState {
                    app_state: initial_state,
                    shutdown_deadline: host_startup_deadline,
                    shutdown: AppUiValidationWindowShutdown::Complete(
                        AppUiWindowOuterShutdownEvidence::runtime_startup_failed(
                            runtime_shutdown.clone(),
                        ),
                    ),
                });
            }
            return Err(format!(
                "{}; Window background runtime startup cleanup_all_created_resources_released={}; cleanup={:?}",
                closed.diagnostic,
                runtime_cleanup_released,
                runtime_shutdown
            )
            .into());
        }
    };
    #[cfg(not(feature = "validation"))]
    let background_runtime = match AppUiBackgroundRuntimeOwner::start(host_startup_deadline) {
        Ok(owner) => owner,
        Err(failure) => {
            let closed = failure.shutdown_until(host_startup_deadline);
            return Err(format!(
                "{}; Window background runtime startup cleanup_all_created_resources_released={}; cleanup={:?}",
                closed.diagnostic,
                closed.shutdown.all_created_resources_released(),
                closed.shutdown
            )
            .into());
        }
    };
    let background_runtime_guard = background_runtime.enter();
    let host = match preferences {
        Some((preferences, path)) => {
            AppUiHost::try_new_with_preferences_path(initial_state, preferences, path)
        }
        None => AppUiHost::try_new(initial_state),
    };
    let host = match host {
        Ok(host) => host,
        Err(failure) => {
            let primary = failure.diagnostic().clone();
            let closed = failure.shutdown_until(host_startup_deadline);
            let cleanup_released = closed.shutdown.all_created_resources_released();
            drop(background_runtime_guard);
            let runtime_shutdown = background_runtime.shutdown_until(host_startup_deadline);
            let runtime_cleanup_released = runtime_shutdown.all_created_resources_released();
            #[cfg(feature = "validation")]
            if let Some(return_slot) = validation_return.as_ref() {
                *return_slot.borrow_mut() = Some(AppUiValidationReturnedState {
                    app_state: closed.app_state,
                    shutdown_deadline: host_startup_deadline,
                    shutdown: AppUiValidationWindowShutdown::Complete(
                        AppUiWindowOuterShutdownEvidence::host_startup_failed(
                            runtime_shutdown.clone(),
                            closed.shutdown.clone(),
                        ),
                    ),
                });
            }
            #[cfg(not(feature = "validation"))]
            drop(closed.app_state);
            return Err(format!(
                "{primary}; Window Host startup cleanup_all_created_resources_released={cleanup_released}; cleanup={:?}; Window background runtime cleanup_all_created_resources_released={runtime_cleanup_released}; cleanup={runtime_shutdown:?}",
                closed.shutdown,
            )
            .into());
        }
    };
    tracing::info!("Mondrian app UI starting");

    // Native Window/Surface creation must run while winit owns its callback.
    // macOS can emit focus/resize events as soon as a Window is constructed.
    let preview_work_event_proxy = event_loop.create_proxy();
    let mut extension_monitor = None;
    let mut shortcut_snapshot = super::extensions::shortcuts::token();
    let mut initial_candidate: Option<AppUiInitialWindowCandidate> = None;
    let mut startup_failure: Option<AppUiPreActiveWindowStartupFailure> = None;
    let mut publication_failure: Option<String> = None;
    let pending_actions = Rc::new(PendingUiActions::default());

    let mut host = AppUiHostSessionOwner::new(
        host,
        #[cfg(feature = "validation")]
        validation_return.clone(),
        #[cfg(feature = "validation")]
        validation_shutdown_deadline,
    );
    #[cfg(target_os = "macos")]
    let _native_quit_handler = {
        let pending_actions = Rc::clone(&pending_actions);
        let event_proxy = preview_work_event_proxy.clone();
        mondrian_platform::install_macos_quit_handler(move || {
            pending_actions.push(native_close_request_action());
            if event_proxy.send_event(AppUiUserEvent::NativeAction).is_err() {
                tracing::error!("native quit requested after event-loop admission closed");
            }
        })?
    };

    use winit::platform::run_on_demand::EventLoopExtRunOnDemand;
    let event_loop_result = catch_app_ui_event_loop(|| {
        #[allow(deprecated)]
        event_loop.run_on_demand(|event, elwt| {
        use winit::event::ElementState;
        use winit::event::{Event, WindowEvent};
        use winit::event_loop::ControlFlow;
        elwt.set_control_flow(ControlFlow::Wait);
        if startup_failure.is_some() || publication_failure.is_some() {
            elwt.exit();
            return;
        }
        if initial_candidate.is_none() {
            if !matches!(event, Event::Resumed) {
                return;
            }
            let candidate = match prepare_initial_window_candidate(
                elwt, preview_work_event_proxy.clone(), &host, host_startup_deadline,
            ) {
                Ok(candidate) => candidate,
                Err(failure) => {
                    startup_failure = Some(failure);
                    elwt.exit();
                    return;
                }
            };
            // Install the activated native owner before any fallible Host publication.
            initial_candidate = Some(candidate);
            let inventory_proxy = preview_work_event_proxy.clone();
            extension_monitor = super::extensions::Monitor::start(move || {
                inventory_proxy.send_event(AppUiUserEvent::ExtensionInventory).is_ok()
            }).unwrap_or_else(|error| {
                tracing::warn!(%error, "automatic extension reload unavailable; reload manually");
                None
            });
            #[cfg(feature = "validation")]
            if question_validation.is_some() {
                host.root_mut().focus_panel(PanelKind::Inspector);
                host.mark_dirty();
                host.refresh_if_dirty(initial_candidate.as_ref().expect("installed Window candidate").session_bounds);
            }
            publication_failure = publish_initial_window_candidate(
                &mut host, initial_candidate.as_ref().expect("installed Window candidate"),
            ).err();
            if publication_failure.is_some() {
                elwt.exit();
                return;
            }
        }
        let candidate = initial_candidate.as_mut().expect("resumed Window candidate");
        let AppUiInitialWindowCandidate {
            preview_work_event_proxy,
            preview_work_watch,
            preview_work_event_pending,
            instance,
            adapter,
            device,
            queue,
            session,
            ..
        } = candidate;
        let dispatch_action = |action| pending_actions.push(action);
        session.event_loop_proxy.get_or_insert_with(|| preview_work_event_proxy.clone());

        if session.accessibility.is_none() {
            attach_window_accessibility(session, elwt);
            session.window.set_visible(true);
            session.window.request_redraw();
        }
        if let Event::WindowEvent { window_id, event } = &event
            && *window_id == session.window.id()
            && let Some(accessibility) = &mut session.accessibility
        {
            accessibility.process_event(&session.window, event);
        }

        // Project semantics once after each event batch, or immediately for
        // a native accessibility request. Pointer/paint bursts do not need
        // to rebuild the same tree independently.
        let publish_accessibility = matches!(
            &event,
            Event::AboutToWait | Event::UserEvent(AppUiUserEvent::Accessibility(_))
        );
        match event {
            Event::UserEvent(AppUiUserEvent::Accessibility(event)) => {
                if event.window_id == session.window.id()
                    && let Some(bridge) = &mut session.accessibility
                {
                    bridge.note_user_event(&event.window_event);
                }
                if event.window_id == session.window.id()
                    && let accesskit_winit::WindowEvent::ActionRequested(request) = event.window_event
                    && session.accessibility.as_ref().is_some_and(|bridge| {
                        bridge.route_action(
                            &request,
                            &session.window,
                            host.active_root_mut(),
                            &mut session.router,
                            &mut session.ui_runtime,
                            &dispatch_action,
                        )
                    })
                {
                    drain_actions_and_sync_window_session(
                        &mut host,
                        &pending_actions,
                        &platform,
                        elwt,
                        instance,
                        adapter,
                        device,
                        session,
                    );
                    session.window.request_redraw();
                }
            }
            #[cfg(target_os = "macos")]
            Event::UserEvent(AppUiUserEvent::NativeAction) => {
                // The event only wakes this run's queue. A wake left by a
                // retired run cannot carry its former action or state authority.
                if drain_actions_and_sync_window_session(
                    &mut host, &pending_actions, &platform, elwt,
                    instance, adapter, device, session,
                ) {
                    session.window.request_redraw();
                }
            }
            Event::UserEvent(AppUiUserEvent::ExtensionInventory) => {
                if let Some(monitor) = &extension_monitor
                    && host.refresh_extensions(monitor, &mut session.web_panels, session.current_bounds.get())
                {
                    session.window.request_redraw();
                }
            }
            Event::UserEvent(AppUiUserEvent::PreviewWork) => {
                let drain_target_revision = preview_work_watch.revision();
                let background_tasks =
                    poll_window_background_tasks(&mut host, session);
                if background_tasks.quit_requested {
                    elwt.exit();
                }
                rearm_preview_work_event(
                    preview_work_event_pending,
                    drain_target_revision,
                    preview_work_watch,
                    || {
                        preview_work_event_proxy
                            .send_event(AppUiUserEvent::PreviewWork)
                            .is_ok()
                    },
                );
                if background_tasks.repaint_required {
                    sync_window_session_role(
                        &mut host,
                        elwt,
                        instance,
                        adapter,
                        device,
                        session,
                    );
                    session.window.request_redraw();
                }
                if background_tasks.needs_follow_up_poll {
                    elwt.set_control_flow(ControlFlow::Poll);
                }
            }
            Event::UserEvent(AppUiUserEvent::Surface { surface_generation }) => {
                if surface_generation == session.surface_generation_id.get() {
                    session.window.request_redraw();
                }
            }
            Event::UserEvent(AppUiUserEvent::ViewerBackendPreparation) => {
                // Only a wake hint. The current Renderer cache and canonical
                // contract authorize readiness on the next recording turn;
                // a late hint from a retired generation carries no authority.
                session.window.request_redraw();
            }
            Event::UserEvent(AppUiUserEvent::ViewerGpuCompletion) => {
                if poll_viewer_heterogeneous_completion(device, session, &host)
                    == ViewerHeterogeneousCompletionPoll::TerminalChange
                    && host.needs_ui_redraw()
                {
                    sync_window_session_role(
                        &mut host,
                        elwt,
                        instance,
                        adapter,
                        device,
                        session,
                    );
                    session.window.request_redraw();
                }
            }
            Event::WindowEvent { window_id, event } if window_id == session.window.id() => {
                match event {
                    WindowEvent::CloseRequested => {
                        session.openfx_input.window_blur();
                        host.cancel_live_openfx_edits();
                        pending_actions.push(native_close_request_action());
                        let should_redraw = drain_actions_and_sync_window_session(
                            &mut host,
                            &pending_actions,
                            &platform,
                            elwt,
                            instance,
                            adapter,
                            device,
                            session,
                        );
                        if should_redraw {
                            session.window.request_redraw();
                        }
                    }

                    WindowEvent::ModifiersChanged(modifiers) => {
                        session.modifiers_state = winit_modifiers_to_ui_modifiers(modifiers);
                    }

                    WindowEvent::ThemeChanged(theme) => {
                        if host.set_system_theme_preset(winit_theme_to_theme_preset(Some(theme))) {
                            host.refresh_if_dirty(session.current_bounds.get());
                        }
                        session.window.request_redraw();
                    }

                    WindowEvent::Occluded(occluded) => {
                        tracing::debug!(occluded, "app UI window occlusion changed");
                        if !occluded {
                            session.window.request_redraw();
                        }
                    }

                    WindowEvent::Focused(false) => {
                        session.gestures = gesture::GestureInput::default();
                        session.openfx_input.window_blur();
                        host.cancel_live_openfx_edits();
                        reset_modifiers_on_window_focus_loss(&mut session.modifiers_state);
                        if should_route_focus_lost_to_ui(session.ui_runtime.is_eyedropper_active())
                        {
                            let _ = session.ui_runtime.route_window_event(
                                &session.window,
                                &mut session.router,
                                host.active_root_mut(),
                                UiEvent::FocusLost,
                                &dispatch_action,
                            );
                            drain_actions_and_sync_window_session(
                                &mut host,
                                &pending_actions,
                                &platform,
                                elwt,
                                instance,
                                adapter,
                                device,
                                session,
                            );
                            host.sync_workspace_layout_from_root();
                        } else {
                            elwt.set_control_flow(ControlFlow::Poll);
                        }
                        session.window.request_redraw();
                    }

                    WindowEvent::KeyboardInput { event: key_event, .. } => {
                        // Background faults and external reloads can replace
                        // the snapshot between two native keyboard events.
                        let token = super::extensions::shortcuts::token();
                        if token != shortcut_snapshot {
                            rebuild_global_shortcuts(&mut session.router, &host.preferences().shortcut_overrides);
                            shortcut_snapshot = token;
                        }
                        let plan = super::runtime::KeyboardRoutePlan::from_event(
                            &key_event, &mut session.modifiers_state,
                        );
                        let focus = window_openfx_viewer_focus(&mut host, session);
                        let density = UiWindowCoordinates::from_window(&session.window).pixels_per_point();
                        let result = if session.openfx_input.offer(&host, focus, density, &key_event, &plan) {
                            EventResult::Handled
                        } else {
                            session.ui_runtime.route_keyboard_plan(
                                &session.window, &mut session.router, host.active_root_mut(),
                                plan, &dispatch_action,
                            )
                        };
                        drain_actions_and_sync_window_session(
                            &mut host,
                            &pending_actions,
                            &platform,
                            elwt,
                            instance,
                            adapter,
                            device,
                            session,
                        );
                        if result == EventResult::Ignored
                            && should_exit_on_ignored_keyboard_input(
                                session.role,
                                &key_event.logical_key,
                            )
                        {
                            elwt.exit();
                        }
                        update_window_cursor_icon(&host, session);
                        session.window.request_redraw();
                    }

                    WindowEvent::Ime(ime) => {
                        let _ = session.ui_runtime.route_ime_event(
                            &session.window,
                            &mut session.router,
                            host.active_root_mut(),
                            ime,
                            &dispatch_action,
                        );
                        drain_actions_and_sync_window_session(
                            &mut host,
                            &pending_actions,
                            &platform,
                            elwt,
                            instance,
                            adapter,
                            device,
                            session,
                        );
                        session.window.request_redraw();
                    }

                    WindowEvent::RedrawRequested => {
                        let _redraw = candidate.redraw(
                            &mut host,
                            elwt,
                            #[cfg(feature = "validation")]
                            surface_reopen_validation.as_mut(),
                            #[cfg(feature = "validation")]
                            question_validation.as_deref(),
                        );
                        #[cfg(target_os = "macos")]
                        if _redraw.is_break() {
                            return;
                        }
                    }

                    WindowEvent::Resized(new_size) => {
                        if session.role == AppUiWindowRole::Workspace {
                            session.workspace_placement.observe(&session.window);
                        }
                        apply_surface_lifecycle_update(
                            SurfaceLifecycleReason::Resize,
                            (new_size.width, new_size.height),
                            adapter,
                            device,
                            session,
                            &mut host,
                        );
                    }

                    WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                        let events = session.gestures.cancel();
                        route_gesture_events(&mut host, session, events, &dispatch_action);
                        let size = session.window.inner_size();
                        tracing::debug!(
                            scale_factor,
                            width = size.width,
                            height = size.height,
                            "app UI window scale factor changed"
                        );
                        apply_surface_lifecycle_update(
                            SurfaceLifecycleReason::ScaleFactorChanged,
                            (size.width, size.height),
                            adapter,
                            device,
                            session,
                            &mut host,
                        );
                    }

                    WindowEvent::Moved(position) => {
                        tracing::debug!(
                            x = position.x,
                            y = position.y,
                            "app UI window moved; refreshing display output contract"
                        );
                        refresh_display_output_contract(
                            DisplayOutputContractRefreshReason::WindowMoved,
                            adapter,
                            device,
                            session,
                            &mut host,
                        );
                    }

                    WindowEvent::HoveredFile(path) => {
                        session.last_cursor = current_native_file_point(&session.window, session.last_cursor);
                        let result = session.ui_runtime.route_hovered_file(
                            &session.window,
                            &mut session.router,
                            host.active_root_mut(),
                            path,
                            session.last_cursor,
                            &dispatch_action,
                        );
                        if let Some(diagnostic) = native_file_hover_diagnostic(result) {
                            log_native_file_dnd_diagnostic(diagnostic);
                        }
                        session.window.request_redraw();
                    }

                    WindowEvent::HoveredFileCancelled => {
                        let result = session.ui_runtime.route_hovered_file_cancelled(
                            &session.window,
                            &mut session.router,
                            host.active_root_mut(),
                            &dispatch_action,
                        );
                        if let Some(diagnostic) = native_file_hover_cancelled_diagnostic(result) {
                            log_native_file_dnd_diagnostic(diagnostic);
                        }
                        session.window.request_redraw();
                    }

                    WindowEvent::DroppedFile(path) => {
                        session.last_cursor = current_native_file_point(&session.window, session.last_cursor);
                        let ui_path = path.clone();
                        let paths = vec![path];
                        let result = session.ui_runtime.route_dropped_file(
                            &session.window,
                            &mut session.router,
                            host.active_root_mut(),
                            ui_path,
                            session.last_cursor,
                            &dispatch_action,
                        );
                        let handling = native_file_drop_handling(result, paths);
                        if let Some(action) = handling.action {
                            pending_actions.push(action);
                        }
                        if let Some(diagnostic) = handling.diagnostic {
                            log_native_file_dnd_diagnostic(diagnostic);
                        }
                        // Defer tree rebuild while pointer capture is active
                        if session.router.captured().is_none() {
                            drain_actions_and_sync_window_session(
                                &mut host,
                                &pending_actions,
                                &platform,
                                elwt,
                                instance,
                                adapter,
                                device,
                                session,
                            );
                        }
                    }

                    WindowEvent::CursorMoved { position, .. } => {
                        let point = UiWindowCoordinates::from_window(&session.window).point(position);
                        if session.gestures.mouse_echo(point, Instant::now()) {
                            return;
                        }
                        session.last_cursor = point;
                        session
                            .ui_runtime
                            .update_eyedropper_preview_at_window_point(
                                &session.window,
                                session.last_cursor,
                            );
                        let event = UiEvent::MouseMove {
                            position: session.last_cursor,
                            modifiers: session.modifiers_state,
                        };
                        if offer_window_openfx_pointer(&mut host, session, &event, &dispatch_action) {
                            return;
                        }
                        route_window_widget_pointer(&mut host, session, event, &dispatch_action);
                        // Timeline keeps its widget instance during capture, so
                        // dispatch its live seek actions while the pointer moves.
                        if session.router.captured().is_none() || host.has_transient_interaction() {
                            drain_actions_and_sync_window_session(
                                &mut host,
                                &pending_actions,
                                &platform,
                                elwt,
                                instance,
                                adapter,
                                device,
                                session,
                            );
                        } else {
                            session.window.request_redraw();
                        }
                        update_window_cursor_icon(&host, session);
                    }

                    WindowEvent::MouseInput { state, button, .. } => {
                        if session.gestures.mouse_echo(session.last_cursor, Instant::now()) {
                            return;
                        }
                        if state == ElementState::Pressed
                            && button == winit::event::MouseButton::Left
                            && let Some(direction) = window_resize_direction(session)
                        {
                            match session.window.drag_resize_window(direction) {
                                Ok(()) => return,
                                Err(error) => tracing::debug!(%error, "native window resize unavailable"),
                            }
                        }
                        let sync_workspace_layout = state == ElementState::Released
                            && button == winit::event::MouseButton::Left;
                        let evt = match state {
                            ElementState::Pressed => UiEvent::MouseDown {
                                position: session.last_cursor,
                                button: winit_mouse_button_to_ui_button(button),
                                modifiers: session.modifiers_state,
                            },
                            ElementState::Released => UiEvent::MouseUp {
                                position: session.last_cursor,
                                button: winit_mouse_button_to_ui_button(button),
                                modifiers: session.modifiers_state,
                            },
                        };
                        if offer_window_openfx_pointer(&mut host, session, &evt, &dispatch_action) {
                            return;
                        }
                        route_window_widget_pointer(&mut host, session, evt, &dispatch_action);
                        drain_actions_and_sync_window_session(
                            &mut host,
                            &pending_actions,
                            &platform,
                            elwt,
                            instance,
                            adapter,
                            device,
                            session,
                        );
                        if sync_workspace_layout {
                            host.sync_workspace_layout_from_root();
                        }
                        update_window_cursor_icon(&host, session);
                        session.window.request_redraw();
                    }

                    event @ (WindowEvent::Touch(_) | WindowEvent::PinchGesture { .. }
                        | WindowEvent::PanGesture { .. } | WindowEvent::MouseWheel { .. }) => {
                        let events = session.gestures.translate(
                            &event,
                            UiWindowCoordinates::from_window(&session.window),
                            session.last_cursor,
                            session.modifiers_state,
                            host.active_root_mut(),
                        );
                        if !events.is_empty() {
                            let released = route_gesture_events(&mut host, session, events, &dispatch_action);
                            if released || session.router.captured().is_none() || host.has_transient_interaction() {
                                drain_actions_and_sync_window_session(
                                    &mut host, &pending_actions, &platform, elwt,
                                    instance, adapter, device, session,
                                );
                            }
                            if released {
                                host.sync_workspace_layout_from_root();
                            }
                            session.window.request_redraw();
                        }
                    }

                    _ => {}
                }
            }

            Event::AboutToWait => {
                if let Some(deadline) = session.gestures.deadline() {
                    let now = Instant::now();
                    if now < deadline {
                        elwt.set_control_flow(control_flow_wake_no_later_than(elwt.control_flow(), deadline));
                    } else {
                        let events = session.gestures.hold(now);
                        route_gesture_events(&mut host, session, events, &dispatch_action);
                        drain_actions_and_sync_window_session(
                            &mut host, &pending_actions, &platform, elwt,
                            instance, adapter, device, session,
                        );
                        session.window.request_redraw();
                    }
                }
                if let Err(error) = session.observe_surface_acquisitions() {
                    session.event_loop_failure = Some(error);
                    elwt.exit();
                    return;
                }
                #[cfg(target_os = "macos")]
                {
                    if Instant::now() >= session.next_native_display_observation
                        && session.surface_acquisition.as_ref().is_none_or(|owner| !owner.is_pending())
                    {
                        // AppKit activates EDR asynchronously after CAMetalLayer configuration.
                        // OS HDR/profile changes also need observation when the window is idle.
                        // Metal capability queries share the Surface lock held by nextDrawable.
                        // The existing acquisition completion wakes this loop; observe only
                        // after it returns, without making the playback thread wait for it.
                        refresh_display_output_contract(
                            DisplayOutputContractRefreshReason::NativeDisplayObservation,
                            adapter,
                            device,
                            session,
                            &mut host,
                        );
                        session.next_native_display_observation =
                            Instant::now() + APP_UI_NATIVE_DISPLAY_OBSERVATION_PERIOD;
                    }
                }
                #[cfg(feature = "validation")]
                if let Some(validation) = surface_reopen_validation.as_mut() {
                    if Instant::now() >= validation.deadline {
                        publish_surface_reopen_validation_failure(
                            validation,
                            "Surface/device reopen validation deadline elapsed",
                        );
                        elwt.exit();
                        return;
                    }
                    let pump_result = validation
                        .recovery_pump
                        .as_mut()
                        .map_or(Ok(()), |pump| {
                            host.with_validation_app_state_mut(|app| pump.pump_window(app))
                        });
                    if let Err(detail) = pump_result {
                        publish_surface_reopen_validation_failure(
                            validation,
                            format!("Surface recovery companion pump failed: {detail}"),
                        );
                        elwt.exit();
                        return;
                    }
                    if Instant::now() >= validation.deadline {
                        publish_surface_reopen_validation_failure(
                            validation,
                            "Surface/device reopen validation deadline elapsed during companion pumping",
                        );
                        elwt.exit();
                        return;
                    }
                    if let Some(pump) = validation.recovery_pump.as_ref() {
                        elwt.set_control_flow(control_flow_wake_no_later_than(
                            elwt.control_flow(),
                            pump.next_pump_at(),
                        ));
                    }
                }
                session
                    .ui_runtime
                    .drive_timers(&session.window, &mut session.router, elwt);
                #[cfg(feature = "validation")]
                let advance = validation_window_advances_playback(
                    surface_reopen_validation.is_some() || question_validation.is_some(),
                );
                #[cfg(not(feature = "validation"))]
                let advance = true;
                let playback_changed = drive_window_playback_clock(&mut host, session, advance);

                let background_tasks =
                    poll_window_background_tasks(&mut host, session);
                if background_tasks.quit_requested {
                    elwt.exit();
                }
                let focus = window_openfx_viewer_focus(&mut host, session);
                let density = UiWindowCoordinates::from_window(&session.window).pixels_per_point();
                let web = if host.mode() == AppUiMode::Workspace {
                    host.root_mut().poll_web_panels(&mut session.web_panels, density)
                } else {
                    session.web_panels.clear();
                    Default::default()
                };
                let web_actions = !web.actions.is_empty();
                for action in web.actions {
                    pending_actions.push(action);
                }
                let pointer_preempted = session.openfx_input.has_pointer_scope()
                    && window_openfx_input_is_preempted(&mut host, session, session.last_cursor);
                let interaction = session.openfx_input.poll(&mut host, focus, density, pointer_preempted);
                let replayed = !interaction.replay.is_empty();
                for event in interaction.replay {
                    use super::openfx_input::ViewerFallback;
                    match event {
                        ViewerFallback::Key(plan) => {
                            session.ui_runtime.route_keyboard_plan(
                                &session.window, &mut session.router, host.active_root_mut(), plan, &dispatch_action,
                            );
                        }
                        ViewerFallback::Pointer(event) => {
                            route_window_widget_pointer(&mut host, session, event, &dispatch_action);
                        }
                    }
                }
                if interaction.repaint || web.repaint {
                    session.window.request_redraw();
                }
                if replayed || web_actions {
                    drain_actions_and_sync_window_session(
                        &mut host, &pending_actions, &platform, elwt,
                        instance, adapter, device, session,
                    );
                    host.sync_workspace_layout_from_root();
                    session.window.request_redraw();
                }
                if playback_changed || background_tasks.repaint_required {
                    sync_window_session_role(
                        &mut host,
                        elwt,
                        instance,
                        adapter,
                        device,
                        session,
                    );
                    session.window.request_redraw();
                }
                if background_tasks.needs_follow_up_poll {
                    elwt.set_control_flow(ControlFlow::Poll);
                }
                #[cfg(feature = "validation")]
                if let Some(validation) = question_validation.as_ref() {
                    let event = validation.borrow_mut().next_event(&host, session.router.focused());
                    if let Some(event) = event {
                        let _ = session.ui_runtime.route_window_event(
                            &session.window, &mut session.router, host.active_root_mut(), event, &dispatch_action,
                        );
                        drain_actions_and_sync_window_session(
                            &mut host, &pending_actions, &platform, elwt, instance, adapter, device, session,
                        );
                        validation.borrow_mut().after_event(&host, session.router.focused());
                        update_window_cursor_icon(&host, session);
                        session.window.request_redraw();
                    }
                    if validation.borrow().finished() { elwt.exit(); }
                    else {
                        elwt.set_control_flow(control_flow_wake_no_later_than(elwt.control_flow(), validation.borrow().wake()));
                    }
                }
                // Preview execution follows owner clock/results directly. It
                // must not wait for a repaint (and a native drawable) before
                // satisfying an already-bound presentation ticket. Paint only
                // consumes the existing published physical slot.
                let prepare_started = Instant::now();
                prepare_viewer_gpu_preview(device, queue, session, &host);
                session.event_loop_telemetry.record_stage_duration(
                    AppUiEventLoopStage::PrepareViewerGpuPreview,
                    prepare_started.elapsed(),
                );
                // Include any newly submitted owner's original completion
                // deadline in this same event-loop wait.
                let heterogeneous_completion = drive_viewer_heterogeneous_completion(
                    device,
                    session,
                    &host,
                    Instant::now(),
                );
                if heterogeneous_completion.redraw_required {
                    sync_window_session_role(
                        &mut host,
                        elwt,
                        instance,
                        adapter,
                        device,
                        session,
                    );
                    session.window.request_redraw();
                }
                if let Some(next_wake) = heterogeneous_completion.next_wake {
                    elwt.set_control_flow(control_flow_wake_no_later_than(
                        elwt.control_flow(),
                        next_wake,
                    ));
                }
                if let Some(deadline) = session.openfx_input.next_wake() {
                    elwt.set_control_flow(control_flow_wake_no_later_than(elwt.control_flow(), deadline));
                }
                if let Some(deadline) = host.openfx_control_deadline() {
                    elwt.set_control_flow(control_flow_wake_no_later_than(elwt.control_flow(), deadline));
                }
                if let Some(delay) = host.native_audio_control_next_wake_delay() {
                    elwt.set_control_flow(control_flow_wake_no_later_than(elwt.control_flow(), Instant::now() + delay));
                }
                if !session.web_panels.is_empty() {
                    let delay = if web.pending { 16 } else { 500 };
                    let deadline = Instant::now() + Duration::from_millis(delay);
                    elwt.set_control_flow(control_flow_wake_no_later_than(elwt.control_flow(), web.wake.map_or(deadline, |wake| wake.min(deadline))));
                }
                if host.root().has_extension_job() {
                    elwt.set_control_flow(control_flow_wake_no_later_than(elwt.control_flow(), Instant::now() + Duration::from_millis(16)));
                }
                if let Some(delay) = host.resource_inspection_next_wake_delay() {
                    elwt.set_control_flow(control_flow_wake_no_later_than(elwt.control_flow(), Instant::now() + delay));
                }
                if host.needs_ui_redraw() {
                    session.window.request_redraw();
                }
                if let Some(deadline) = host.playback_next_wake_deadline() {
                    elwt.set_control_flow(control_flow_wake_no_later_than(
                        elwt.control_flow(),
                        app_ui_interactive_playback_wake_deadline(
                            deadline,
                            Instant::now(),
                            host.is_playback_frame_pending(),
                        ),
                    ));
                }
                if session.pending_initial_redraw
                    && session.surface_acquisition.as_ref().is_none_or(|owner| !owner.is_pending())
                {
                    session.window.request_redraw();
                    elwt.set_control_flow(ControlFlow::Poll);
                }
                if session.ui_runtime.is_eyedropper_active() {
                    session.ui_runtime.poll_eyedropper(
                        &session.window,
                        &mut session.router,
                        host.active_root_mut(),
                        &mut session.last_cursor,
                        session.modifiers_state,
                        &dispatch_action,
                    );
                    drain_actions_and_sync_window_session(
                        &mut host,
                        &pending_actions,
                        &platform,
                        elwt,
                        instance,
                        adapter,
                        device,
                        session,
                    );
                    session.window.request_redraw();
                    elwt.set_control_flow(ControlFlow::Poll);
                }
                elwt.set_control_flow(control_flow_wake_no_later_than(
                    elwt.control_flow(),
                    host.next_execution_resource_observation_deadline(),
                ));
                #[cfg(target_os = "macos")]
                if session.surface_acquisition.as_ref().is_none_or(|owner| !owner.is_pending()) {
                    elwt.set_control_flow(control_flow_wake_no_later_than(
                        elwt.control_flow(),
                        session.next_native_display_observation,
                    ));
                }
                #[cfg(feature = "validation")]
                if let Some(validation) = surface_reopen_validation.as_ref() {
                    elwt.set_control_flow(control_flow_wake_no_later_than(
                        elwt.control_flow(),
                        validation.deadline,
                    ));
                }
            }
                _ => {}
            }
            let session = &mut candidate.session;
            if publish_accessibility && let Some(accessibility) = &mut session.accessibility {
                accessibility.update(
                    &session.window,
                    host.active_root(),
                    session.router.focused(),
                    session.current_bounds.get(),
                );
            }
        })
    });
    drop(extension_monitor);
    let Some(mut initial_candidate) = initial_candidate else {
        let mut failure = startup_failure.unwrap_or_else(|| {
            close_pre_active_native_construction(
                "event loop returned before the initial Window was created".to_owned(),
                AppUiPreActiveWindowStartupStage::HostOwned,
                None,
                host_startup_deadline,
            )
        });
        if let Err(error) = &event_loop_result {
            failure.primary = format!("{}; {error}", failure.primary);
        }
        let native_cleanup_released = failure.shutdown.all_created_resources_released();
        let native_cleanup = *failure.shutdown;
        let primary = failure.primary;
        let (app_state, ui_shutdown) = host
            .host
            .take()
            .expect("pre-active Host owner")
            .into_app_state_until(host_startup_deadline);
        let ui_failure = (!ui_shutdown.all_resources_released())
            .then(|| format!("Window UI services did not close cleanly: {ui_shutdown:?}"));
        drop(background_runtime_guard);
        let runtime_shutdown = background_runtime.shutdown_until(host_startup_deadline);
        let runtime_failure = runtime_shutdown.qualification_failure();
        #[cfg(feature = "validation")]
        if let Some(return_slot) = host.validation_return.take() {
            *return_slot.borrow_mut() = Some(AppUiValidationReturnedState {
                app_state,
                shutdown_deadline: host_startup_deadline,
                shutdown: AppUiValidationWindowShutdown::Complete(
                    AppUiWindowOuterShutdownEvidence::pre_active_failed(
                        runtime_shutdown,
                        ui_shutdown,
                        native_cleanup.clone(),
                    ),
                ),
            });
        }
        #[cfg(not(feature = "validation"))]
        drop(app_state);
        let cleanup_failure = merge_window_cleanup_failures(ui_failure, runtime_failure);
        let native_context = format!(
                "pre-active Window cleanup_all_created_resources_released={native_cleanup_released}; cleanup={native_cleanup:?}"
            );
        return match cleanup_failure {
            Some(cleanup) => Err(format!("{primary}; {native_context}; {cleanup}").into()),
            None => Err(format!("{primary}; {native_context}").into()),
        };
    };
    let session = &mut initial_candidate.session;
    if let Some(mut primary) = publication_failure {
        if let Err(error) = &event_loop_result {
            primary = format!("{primary}; {error}");
        }
        let gpu_shutdown = catch_window_viewer_gpu_shutdown(session, &host, host_startup_deadline);
        let gpu_failure = gpu_shutdown.qualification_failure();
        let (app_state, ui_shutdown) = host
            .host
            .take()
            .expect("publication Host owner")
            .into_app_state_until(host_startup_deadline);
        let ui_failure = (!ui_shutdown.all_resources_released())
            .then(|| format!("Window UI services did not close cleanly: {ui_shutdown:?}"));
        drop(background_runtime_guard);
        let runtime_shutdown = background_runtime.shutdown_until(host_startup_deadline);
        let runtime_failure = runtime_shutdown.qualification_failure();
        #[cfg(feature = "validation")]
        if let Some(return_slot) = host.validation_return.take() {
            *return_slot.borrow_mut() = Some(AppUiValidationReturnedState {
                app_state,
                shutdown_deadline: host_startup_deadline,
                shutdown: AppUiValidationWindowShutdown::PendingActivePublicationFailure {
                    runtime: runtime_shutdown,
                    host: ui_shutdown,
                    gpu: gpu_shutdown,
                },
            });
        }
        #[cfg(not(feature = "validation"))]
        {
            drop(app_state);
            drop(gpu_shutdown);
        }
        let cleanup_failure = merge_window_cleanup_failures(
            merge_window_cleanup_failures(gpu_failure, ui_failure),
            runtime_failure,
        );
        return match cleanup_failure {
            Some(cleanup) => Err(format!(
                "{primary}; initial Window publication cleanup also failed: {cleanup}"
            )
            .into()),
            None => Err(primary.into()),
        };
    }

    let event_loop_result =
        merge_app_ui_event_loop_failure(event_loop_result, session.event_loop_failure.take());
    #[cfg(feature = "validation")]
    let external_shutdown_deadline = validation_shutdown_deadline;
    #[cfg(not(feature = "validation"))]
    let external_shutdown_deadline = None;
    let shutdown_deadline =
        window_consuming_shutdown_deadline(external_shutdown_deadline, Instant::now());
    #[cfg(feature = "validation")]
    {
        // A fallback during this consuming pass shares its already-frozen budget.
        host.validation_shutdown_deadline = Some(shutdown_deadline);
    }
    let gpu_shutdown = catch_window_viewer_gpu_shutdown(session, &host, shutdown_deadline);
    let gpu_failure = gpu_shutdown.qualification_failure();
    if mondrian_renderer::profile::profiling_enabled() {
        tracing::info!(
            target: "mondrian_app::gpu_profile",
            shutdown_json = %serde_json::to_string(&gpu_shutdown).expect("GPU owner shutdown receipt"),
            "Window consumed GPU generation shutdown receipt"
        );
    }
    let ui_failure = match host.shutdown_until(shutdown_deadline, gpu_shutdown) {
        Ok(evidence) if evidence.all_resources_released() => None,
        Ok(evidence) => Some(format!(
            "Window UI services did not close cleanly: {evidence:?}"
        )),
        Err(error) => Some(error),
    };

    drop(background_runtime_guard);
    let runtime_shutdown = background_runtime.shutdown_until(shutdown_deadline);
    let runtime_failure = runtime_shutdown.qualification_failure();
    #[cfg(feature = "validation")]
    let outer_record_failure = validation_return.as_ref().and_then(|return_slot| {
        record_validation_active_runtime_shutdown(return_slot, runtime_shutdown)
            .err()
            .map(|error| format!("Window outer shutdown evidence was incomplete: {error}"))
    });
    #[cfg(not(feature = "validation"))]
    let outer_record_failure: Option<String> = None;
    if mondrian_renderer::profile::profiling_enabled() {
        tracing::info!(
            target: "mondrian_app::gpu_profile",
            gpu_qualified = gpu_failure.is_none(),
            ui_qualified = ui_failure.is_none(),
            runtime_qualified = runtime_failure.is_none(),
            outer_receipt_qualified = outer_record_failure.is_none(),
            event_loop_returned = event_loop_result.is_ok(),
            "Window consuming shutdown authority results"
        );
    }
    tracing::info!("Mondrian app UI stopped");
    drop(tracing_guard);

    let cleanup_failure = merge_window_cleanup_failures(
        merge_window_cleanup_failures(
            merge_window_cleanup_failures(gpu_failure, ui_failure),
            runtime_failure,
        ),
        outer_record_failure,
    );
    match (event_loop_result, cleanup_failure) {
        (Err(primary), Some(cleanup)) => {
            Err(format!("{primary}; Window cleanup also failed: {cleanup}").into())
        }
        (Err(primary), None) => Err(primary.into()),
        (Ok(()), Some(cleanup)) => Err(cleanup.into()),
        (Ok(()), None) => Ok(()),
    }
}

#[cfg(not(test))]
pub(crate) fn arm_process_exit_watchdog() {
    let _ = std::thread::Builder::new().name("mondrian-exit-watchdog".to_owned()).spawn(|| {
        // The UI has already completed its guarded close and initiated
        // event-loop shutdown before this watchdog is armed. Give winit,
        // audio, media, and GPU resources a bounded grace period, then
        // bypass process-wide DLL/destructor teardown: std::process::exit
        // can itself deadlock when a third-party detach hook needs a lock
        // held by another terminating thread.
        std::thread::sleep(Duration::from_secs(2));
        tracing::error!(
            exit_code = FORCED_PROCESS_EXIT_CODE,
            "process-exit watchdog deadline elapsed; forcing process termination"
        );
        // Give the non-blocking product log writer one bounded opportunity to
        // persist the terminal marker before the no-destructor exit.
        std::thread::sleep(Duration::from_millis(100));
        terminate_process_without_cleanup();
    });
}

#[cfg(all(not(test), target_os = "windows"))]
fn terminate_process_without_cleanup() -> ! {
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};

    // SAFETY: the pseudo-handle always refers to this process. This is the
    // final fallback after the application-level close contract has completed;
    // skipping DLL detach is intentional to avoid third-party teardown locks.
    unsafe {
        let _ = TerminateProcess(GetCurrentProcess(), FORCED_PROCESS_EXIT_CODE);
    }
    std::process::abort()
}

#[cfg(all(not(test), unix))]
fn terminate_process_without_cleanup() -> ! {
    // SAFETY: application-level shutdown has completed. `_exit` deliberately
    // skips process-wide destructors that may be blocked in media/GPU drivers.
    unsafe { libc::_exit(FORCED_PROCESS_EXIT_CODE as libc::c_int) }
}

#[cfg(all(not(test), not(any(target_os = "windows", unix))))]
fn terminate_process_without_cleanup() -> ! {
    std::process::abort()
}

fn log_backend_event(event: AppUiBackendEvent) {
    match event {
        AppUiBackendEvent::SurfaceSuboptimal
        | AppUiBackendEvent::SurfaceOutdated
        | AppUiBackendEvent::SurfaceLost
        | AppUiBackendEvent::SurfaceUnavailable => {
            tracing::warn!(?event, "app UI render backend fallback")
        }
        AppUiBackendEvent::SurfaceTimeout | AppUiBackendEvent::SurfaceOccluded => {
            tracing::debug!(?event, "app UI render backend skipped frame")
        }
    }
}

fn log_frame_pressure(pressure: AppUiFramePressure) {
    let metrics = pressure.metrics;
    if pressure.high_upload || pressure.image_atlas_pressure {
        tracing::warn!(
            slow_frame = pressure.slow_frame,
            high_upload = pressure.high_upload,
            image_atlas_pressure = pressure.image_atlas_pressure,
            frame_cpu_time_micros = metrics.frame_cpu_time_micros,
            renderer_cpu_time_micros = metrics.renderer_cpu_time_micros,
            total_upload_bytes = metrics.total_upload_bytes,
            glyph_upload_bytes = metrics.glyph_upload_bytes,
            raster_image_upload_bytes = metrics.raster_image_upload_bytes,
            renderer_upload_bytes = metrics.renderer_upload_bytes,
            command_count = metrics.command_count,
            batch_count = metrics.batch_count,
            vertex_count = metrics.vertex_count,
            image_atlas_entries = metrics.image_atlas_entries,
            image_atlas_occupancy_bps = metrics.image_atlas_occupancy_bps,
            image_atlas_largest_free_rect_pixels = metrics.image_atlas_largest_free_rect_pixels,
            image_atlas_page_resets_this_frame = metrics.image_atlas_page_resets_this_frame,
            image_atlas_failed_allocations = metrics.image_atlas_failed_allocations,
            external_texture_entries = metrics.external_texture_entries,
            external_texture_failures = metrics.external_texture_failures,
            external_texture_batches = metrics.external_texture_batches,
            "app UI render frame pressure"
        );
        return;
    }

    tracing::debug!(
        slow_frame = pressure.slow_frame,
        high_upload = pressure.high_upload,
        image_atlas_pressure = pressure.image_atlas_pressure,
        frame_cpu_time_micros = metrics.frame_cpu_time_micros,
        renderer_cpu_time_micros = metrics.renderer_cpu_time_micros,
        total_upload_bytes = metrics.total_upload_bytes,
        glyph_upload_bytes = metrics.glyph_upload_bytes,
        raster_image_upload_bytes = metrics.raster_image_upload_bytes,
        renderer_upload_bytes = metrics.renderer_upload_bytes,
        command_count = metrics.command_count,
        batch_count = metrics.batch_count,
        vertex_count = metrics.vertex_count,
        image_atlas_entries = metrics.image_atlas_entries,
        image_atlas_occupancy_bps = metrics.image_atlas_occupancy_bps,
        image_atlas_largest_free_rect_pixels = metrics.image_atlas_largest_free_rect_pixels,
        image_atlas_page_resets_this_frame = metrics.image_atlas_page_resets_this_frame,
        image_atlas_failed_allocations = metrics.image_atlas_failed_allocations,
        external_texture_entries = metrics.external_texture_entries,
        external_texture_failures = metrics.external_texture_failures,
        external_texture_batches = metrics.external_texture_batches,
        "app UI render frame pressure"
    );
}

fn app_ui_interactive_playback_wake_deadline(
    deadline: Instant,
    now: Instant,
    frame_pending: bool,
) -> Instant {
    if frame_pending {
        now.checked_add(APP_UI_BUFFERING_INTERACTIVE_WAKE_DELAY)
            .map_or(deadline, |interactive| deadline.min(interactive))
    } else {
        deadline
    }
}

fn validate_display_calibration_proof(
    snapshot: Option<&mondrian_core::display_contract::DisplayOutputSnapshot>,
    calibration: &mondrian_core::display_calibration::DisplayCalibrationLut3d,
) -> Result<(), String> {
    let Some(snapshot) = snapshot else {
        return Err("display calibration LUT has no matching display snapshot".to_owned());
    };
    match snapshot.monitor_profile_status {
        mondrian_core::display_contract::MonitorProfileStatus::ManagedIccCalibration {
            source_color_space,
            profile_fingerprint,
        } if source_color_space == calibration.source_color_space()
            && profile_fingerprint == calibration.profile_fingerprint() =>
        {
            Ok(())
        }
        ref status => Err(format!(
            "display calibration LUT does not match snapshot processor proof: {status}"
        )),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NativeFileDndDiagnostic {
    HoverUnhandled,
    HoverCancelUnhandled,
    DropIgnoredOutsideTarget { file_count: usize },
    DropIgnoredEmpty,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct NativeFileDropHandling {
    action: Option<mondrian_editor_state::Action>,
    diagnostic: Option<NativeFileDndDiagnostic>,
}

fn native_file_hover_diagnostic(result: EventResult) -> Option<NativeFileDndDiagnostic> {
    (result == EventResult::Ignored).then_some(NativeFileDndDiagnostic::HoverUnhandled)
}

fn native_file_hover_cancelled_diagnostic(result: EventResult) -> Option<NativeFileDndDiagnostic> {
    (result == EventResult::Ignored).then_some(NativeFileDndDiagnostic::HoverCancelUnhandled)
}

#[cfg(target_os = "windows")]
fn current_native_file_point(window: &winit::window::Window, fallback: Point) -> Point {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;

    let Ok(origin) = window.inner_position() else {
        return fallback;
    };
    let mut cursor = POINT { x: 0, y: 0 };
    // SAFETY: GetCursorPos writes one POINT to the valid stack address.
    if unsafe { GetCursorPos(&mut cursor) } == 0 {
        return fallback;
    }
    UiWindowCoordinates::from_window(window).point(winit::dpi::PhysicalPosition::new(
        f64::from(cursor.x - origin.x),
        f64::from(cursor.y - origin.y),
    ))
}

#[cfg(not(target_os = "windows"))]
fn current_native_file_point(_window: &winit::window::Window, fallback: Point) -> Point {
    fallback
}

fn native_file_drop_handling(result: EventResult, paths: Vec<PathBuf>) -> NativeFileDropHandling {
    if result == EventResult::Handled {
        return NativeFileDropHandling { action: None, diagnostic: None };
    }

    if paths.is_empty() {
        return NativeFileDropHandling {
            action: None,
            diagnostic: Some(NativeFileDndDiagnostic::DropIgnoredEmpty),
        };
    }

    let file_count = paths.len();
    NativeFileDropHandling {
        action: None,
        diagnostic: Some(NativeFileDndDiagnostic::DropIgnoredOutsideTarget { file_count }),
    }
}

fn log_native_file_dnd_diagnostic(diagnostic: NativeFileDndDiagnostic) {
    match diagnostic {
        NativeFileDndDiagnostic::HoverUnhandled => {
            tracing::debug!("app UI native file hover was not handled by widgets")
        }
        NativeFileDndDiagnostic::HoverCancelUnhandled => {
            tracing::debug!("app UI native file hover cancellation had no active widget target")
        }
        NativeFileDndDiagnostic::DropIgnoredOutsideTarget { file_count } => {
            tracing::debug!(
                file_count,
                "app UI native file drop missed an accepted target"
            )
        }
        NativeFileDndDiagnostic::DropIgnoredEmpty => {
            tracing::warn!("app UI native file drop ignored empty path list")
        }
    }
}

fn should_route_focus_lost_to_ui(eyedropper_active: bool) -> bool {
    !eyedropper_active
}

fn reset_modifiers_on_window_focus_loss(modifiers: &mut Modifiers) {
    *modifiers = Modifiers::none();
}

fn should_exit_on_ignored_keyboard_input(
    _role: AppUiWindowRole,
    _key: &winit::keyboard::Key,
) -> bool {
    false
}

fn native_close_request_action() -> mondrian_editor_state::Action {
    app_shell_quit_action()
}

fn surface_lifecycle_update(
    reason: SurfaceLifecycleReason,
    current_size: (u32, u32),
    next_size: (u32, u32),
    coordinates: UiWindowCoordinates,
) -> SurfaceLifecycleUpdate {
    if next_size.0 == 0 || next_size.1 == 0 {
        return SurfaceLifecycleUpdate {
            reconfigure_surface: false,
            relayout_root: false,
            request_redraw: false,
            bounds: None,
        };
    }

    let size_changed = current_size != next_size;
    let relayout_root = size_changed || reason != SurfaceLifecycleReason::Resize;
    let bounds = relayout_root
        .then(|| coordinates.bounds(winit::dpi::PhysicalSize::new(next_size.0, next_size.1)));

    SurfaceLifecycleUpdate {
        reconfigure_surface: size_changed,
        relayout_root,
        request_redraw: relayout_root,
        bounds,
    }
}

fn apply_surface_lifecycle_update(
    reason: SurfaceLifecycleReason,
    next_size: (u32, u32),
    adapter: &wgpu::Adapter,
    device: &wgpu::Device,
    session: &mut AppUiWindowSession,
    host: &mut AppUiHost,
) {
    let update = surface_lifecycle_update(
        reason,
        (session.config.width, session.config.height),
        next_size,
        UiWindowCoordinates::from_window(&session.window),
    );
    if update.reconfigure_surface {
        session.config.width = next_size.0;
        session.config.height = next_size.1;
        session.configure_surface(device);
    }
    refresh_display_output_contract(
        DisplayOutputContractRefreshReason::SurfaceLifecycle(reason),
        adapter,
        device,
        session,
        host,
    );
    if update.relayout_root
        && let Some(bounds) = update.bounds
    {
        session.current_bounds.set(bounds);
        TreeWalker::layout(host.active_root_mut(), bounds);
    }
    if update.request_redraw {
        session.window.request_redraw();
    }
}

fn refresh_display_output_contract(
    reason: DisplayOutputContractRefreshReason,
    adapter: &wgpu::Adapter,
    device: &wgpu::Device,
    session: &mut AppUiWindowSession,
    host: &mut AppUiHost,
) {
    let previous = session.display_output_contract.clone();
    let intent = app_ui_surface_presentation_intent_for_role(session.role, host);
    let next =
        match app_ui_display_output_contract(&session.window, &session.surface, adapter, intent) {
            Ok(contract) => contract,
            Err(err) => {
                tracing::warn!(
                    ?reason,
                    "app UI display output contract refresh failed: {err}"
                );
                invalidate_display_dependent_gpu_preview(session, host);
                return;
            }
        };

    let contract_requires_invalidation =
        display_output_contract_requires_gpu_preview_invalidation(&previous, &next);
    let policy_requires_snapshot_refresh = matches!(
        reason,
        DisplayOutputContractRefreshReason::DisplayPolicyChanged
    );
    let transparency_requires_refresh = window_uses_compositor_alpha(session.role)
        && matches!(
            reason,
            DisplayOutputContractRefreshReason::SurfaceLifecycle(
                SurfaceLifecycleReason::ScaleFactorChanged
            )
        );
    #[cfg(target_os = "macos")]
    let native_observation = matches!(
        reason,
        DisplayOutputContractRefreshReason::NativeDisplayObservation
    );
    #[cfg(not(target_os = "macos"))]
    let native_observation = false;
    if !contract_requires_invalidation
        && !policy_requires_snapshot_refresh
        && !native_observation
        && !transparency_requires_refresh
    {
        return;
    }

    let renderer_rebuilt = transparency_requires_refresh
        || (contract_requires_invalidation
            && display_output_contract_requires_renderer_rebuild(&previous, &next));
    let replacement_renderer = if renderer_rebuilt {
        match AppUiFrameRenderer::new_for_surface(
            device,
            next.surface_color.format,
            next.surface_color.color_space,
            app_ui_surface_output_color_space(next.surface_color),
            window_surface_transparency(session.role, &session.window, session.config.alpha_mode),
        ) {
            Ok(renderer) => Some(renderer),
            Err(error) => {
                tracing::error!(
                    ?reason,
                    surface_format = ?next.surface_color.format,
                    surface_color_space = ?next.surface_color.color_space,
                    "refusing invalid UI surface presentation carrier: {error}"
                );
                invalidate_display_dependent_gpu_preview(session, host);
                return;
            }
        }
    } else {
        None
    };
    let (color_engine, display_management_policy) = host.resolved_display_color_management();

    let reason_str = format!("{reason:?}");
    let previous_display_name = previous.display_target.name.clone();
    let new_display_name = next.display_target.name.clone();

    let display_resolution = super::display_probe_impl::resolve_display_snapshot(
        super::display_probe_impl::DisplaySnapshotTarget {
            name: next.display_target.name.clone(),
            position: next.display_target.position,
            physical_size: next.display_target.physical_size,
            native_display_id: next.display_target.native_display_id,
            scale_factor: next.display_target.scale_factor_ppm as f64 / 1_000_000.0,
        },
        next.surface_color.format,
        next.surface_color.color_space,
        &format!("{:?}", next.surface_color.hdr_mode),
        &next.supported_surface_color_spaces_for_selected_format(),
        next.display_hdr_info.clone(),
        &color_engine,
        &display_management_policy,
        host.active_program_output_color_space(),
        &reason_str,
    );
    let snapshot = display_resolution.snapshot;
    let previous_identity = session.display_snapshot.as_ref().map(|s| s.contract_identity());
    let new_identity = snapshot.contract_identity();
    if native_observation
        && !contract_requires_invalidation
        && previous_identity == Some(new_identity)
    {
        return;
    }

    if let Some(ref prev_snapshot) = session.display_snapshot
        && prev_snapshot.display_id != snapshot.display_id
    {
        tracing::warn!(
            previous_display = ?previous_display_name,
            new_display = ?new_display_name,
            "display changed — previous contract may be stale"
        );
    }

    let snapshot_blockers =
        crate::app::preview_display_contract::preview_blockers_from_snapshot(&snapshot);
    for blocker in &snapshot_blockers {
        host.record_preview_gpu_output_blocker(blocker);
    }

    session.display_snapshot = Some(snapshot);
    session.display_calibration = display_resolution.calibration;
    host.set_display_output_snapshot(session.display_snapshot.as_ref());
    session.color_engine = color_engine;
    session.display_management_policy = display_management_policy;

    session.viewer_gpu_output_telemetry.record_display_contract_refresh(
        reason,
        &previous,
        &next,
        renderer_rebuilt,
    );
    session.display_output_contract = next;
    session.config.format = session.display_output_contract.surface_color.format;
    session.config.color_space = session.display_output_contract.surface_color.color_space;
    let contract_changed = previous_identity != Some(new_identity);
    if contract_changed {
        // Revoke semantic and physical authority through the old renderer
        // before replacing its registration table. An in-flight owner keeps
        // the execution Reset deferred until its exact callback retires.
        invalidate_display_dependent_gpu_preview(session, host);
    }
    if renderer_rebuilt {
        session.configure_surface(device);
        if let Some(renderer) = replacement_renderer {
            session.frame_renderer = renderer;
        }
        host.set_native_decoded_frame_import_support(
            session.viewer_gpu_execution.native_import_support(),
            session.viewer_gpu_execution.native_decode_device_root(),
        );
    }

    tracing::info!(
        ?reason,
        renderer_rebuilt,
        contract_changed,
        previous_identity = ?previous_identity,
        new_identity = ?new_identity,
        display_target = ?session.display_output_contract.display_target,
        surface_format = ?session.display_output_contract.surface_color.format,
        surface_color_space = ?session.display_output_contract.surface_color.color_space,
        surface_hdr_mode = ?session.display_output_contract.surface_color.hdr_mode,
        "app UI display output contract refreshed"
    );
    session.window.request_redraw();
}

fn invalidate_display_dependent_gpu_preview(session: &mut AppUiWindowSession, host: &AppUiHost) {
    let cleanup_deferred =
        cancel_viewer_gpu_submission(session, host, WindowViewerGpuDeferredCleanup::Reset);
    for previous in session.viewer_gpu_presentation.clear().into_iter().flatten() {
        session
            .frame_renderer
            .unregister_external_texture(previous.artifact().texture_key());
        let _ = host.clear_external_viewer_frame_for_artifact(
            previous.output_key(),
            previous.artifact().texture_key().as_str(),
        );
        drop(previous);
    }
    unregister_program_scopes_textures(session);
    if !cleanup_deferred {
        session.viewer_gpu_execution.invalidate_frame_generation();
    }
    host.clear_external_viewer_frame();
    host.mark_dirty();
}

/// A fully prepared native Window/Surface/Renderer candidate that has not
/// changed Host-visible display or Viewer publication state.
struct AppUiPreparedWindowSession {
    session: AppUiWindowSession,
    bounds: Rect,
}

struct AppUiActivatedWindowSession {
    session: AppUiWindowSession,
    bounds: Rect,
}

impl AppUiPreparedWindowSession {
    #[cfg(feature = "validation")]
    fn surface_generation_id(&self) -> AppUiSurfaceGenerationId {
        self.session.surface_generation_id
    }

    fn prepare(
        role: AppUiWindowRole,
        window: Arc<winit::window::Window>,
        surface: wgpu::Surface<'static>,
        adapter: &wgpu::Adapter,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        host: &AppUiHost,
        viewer_gpu_startup: Option<(
            &mut crate::app::viewer_gpu_startup::ViewerGpuStartupOwner,
            &mondrian_renderer::GpuContext,
        )>,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let owns_new_device_generation = viewer_gpu_startup.is_some();
        let surface_generation_id = AppUiSurfaceGenerationId::next()?;
        apply_window_corner_preference(&window, window_corner_preference_for_role(role));

        let size = window.inner_size();
        let mut config = surface
            .get_default_config(adapter, size.width, size.height)
            .ok_or("Failed surface config")?;
        let intent = app_ui_surface_presentation_intent_for_role(role, host);
        let display_output_contract =
            app_ui_display_output_contract(&window, &surface, adapter, intent)?;
        let surface_color_contract = display_output_contract.surface_color;
        config.format = surface_color_contract.format;
        config.color_space = surface_color_contract.color_space;
        config.alpha_mode = window_surface_alpha_mode(role, &display_output_contract.alpha_modes)?;
        surface.configure(device, &config);
        tracing::info!(
            format = ?surface_color_contract.format,
            color_space = ?surface_color_contract.color_space,
            encoding = ?surface_color_contract.encoding,
            hdr_mode = ?surface_color_contract.hdr_mode,
            display_target = ?display_output_contract.display_target,
            display_hdr_info = ?display_output_contract.display_hdr_info,
            display_tone_map_headroom =
                ?display_output_contract.display_hdr_info.tone_map_headroom(),
            available_formats = ?display_output_contract.available_formats,
            format_color_spaces = ?display_output_contract.format_color_spaces,
            present_modes = ?display_output_contract.present_modes,
            alpha_modes = ?display_output_contract.alpha_modes,
            selected_alpha_mode = ?config.alpha_mode,
            "app UI surface color contract"
        );

        let bounds = UiWindowCoordinates::from_window(&window).bounds(size);
        let (color_engine, display_management_policy) = host.resolved_display_color_management();
        let initial_display_resolution = super::display_probe_impl::resolve_display_snapshot(
            super::display_probe_impl::DisplaySnapshotTarget {
                name: display_output_contract.display_target.name.clone(),
                position: display_output_contract.display_target.position,
                physical_size: display_output_contract.display_target.physical_size,
                native_display_id: display_output_contract.display_target.native_display_id,
                scale_factor: display_output_contract.display_target.scale_factor_ppm as f64
                    / 1_000_000.0,
            },
            display_output_contract.surface_color.format,
            display_output_contract.surface_color.color_space,
            &format!("{:?}", display_output_contract.surface_color.hdr_mode),
            &display_output_contract.supported_surface_color_spaces_for_selected_format(),
            display_output_contract.display_hdr_info.clone(),
            &color_engine,
            &display_management_policy,
            host.active_program_output_color_space(),
            "Startup",
        );
        let initial_snapshot = initial_display_resolution.snapshot;
        let renderer_adapter = AppUiRendererAdapterDiagnostics::from_adapter(adapter);
        let frame_renderer = AppUiFrameRenderer::new_for_surface(
            device,
            config.format,
            config.color_space,
            app_ui_surface_output_color_space(display_output_contract.surface_color),
            window_surface_transparency(role, &window, config.alpha_mode),
        )?;
        if let Some((startup, context)) = viewer_gpu_startup {
            let mut viewer_runtime = ViewerGpuExecutionRuntime::new_on_context(
                context,
                mondrian_renderer::NativeVideoImportGpuTimingPolicy::Disabled,
            )?;
            match host.active_program_color_context() {
                Ok(color_context) => {
                    match crate::app::preview_cpu_execution::output_boundary_from_color_context(
                        &color_context,
                    ) {
                        Ok(program_output_boundary) => {
                            match display_management_policy.resolve_output_color_space(
                                &color_engine,
                                program_output_boundary.output_color_space(),
                            ) {
                                Ok(monitor_color_space) => match RenderMonitorAdaptation::new(
                                    program_output_boundary.output_color_space(),
                                    monitor_color_space,
                                    color_engine.clone(),
                                ) {
                                    Ok(monitor_adaptation) => {
                                        let output_precision =
                                            ViewerGpuOutputPrecision::minimum_for_display(
                                                monitor_color_space,
                                                initial_display_resolution.calibration.is_some(),
                                            );
                                        if let Err(error) = viewer_runtime
                                            .prepare_program_output_backend(
                                                device,
                                                queue,
                                                color_context.working_color_space(),
                                                &program_output_boundary,
                                                &monitor_adaptation,
                                                output_precision,
                                                host.preferences()
                                                    .video_scopes
                                                    .monitoring
                                                    .is_active(),
                                            )
                                        {
                                            tracing::warn!(
                                                %error,
                                                "Viewer Program Output startup prewarm was unavailable"
                                            );
                                        }
                                    }
                                    Err(error) => tracing::warn!(
                                        %error,
                                        "Viewer monitor adaptation startup prewarm was unavailable"
                                    ),
                                },
                                Err(error) => tracing::warn!(
                                    %error,
                                    "Viewer monitor contract startup prewarm was unavailable"
                                ),
                            }
                        }
                        Err(error) => tracing::warn!(
                            %error,
                            "Viewer Program Output contract startup prewarm was unavailable"
                        ),
                    }
                }
                Err(error) => tracing::warn!(
                    %error,
                    "Viewer Program color context startup prewarm was unavailable"
                ),
            }
            startup.install_runtime(viewer_runtime);
            startup
                .runtime()
                .expect("installed Window runtime")
                .install_cpu_yuv_upload_waker(host.preview_work_watch().completion_waker());
        }

        let session = AppUiWindowSession {
            viewer_gpu_device_progress: ViewerGpuDeviceGenerationMember::empty(),
            surface_generation_id,
            role,
            workspace_placement: WorkspaceWindowPlacement::default(),
            accessibility: None,
            event_loop_proxy: None,
            window,
            surface: Arc::new(surface),
            surface_acquisition: None,
            retiring_surface_acquisitions: Vec::new(),
            surface_acquisition_receipts: Vec::new(),
            config: config.clone(),
            display_output_contract,
            display_snapshot: Some(initial_snapshot),
            #[cfg(target_os = "macos")]
            next_native_display_observation: Instant::now()
                + APP_UI_NATIVE_DISPLAY_OBSERVATION_PERIOD,
            display_calibration: initial_display_resolution.calibration,
            renderer_adapter,
            color_engine,
            display_management_policy,
            frame_renderer,
            web_panels: super::extensions::web::Panels::new(
                device.limits().max_texture_dimension_2d,
            ),
            renderer_device: device.clone(),
            renderer_queue: queue.clone(),
            viewer_gpu_execution: ViewerGpuDeviceGenerationMember::empty(),
            viewer_gpu_profile: if owns_new_device_generation
                && mondrian_renderer::profile::profiling_enabled()
            {
                mondrian_renderer::profile::GpuTimestampQueryRing::new_for_passes(
                    device, queue, 8, 64,
                )
            } else {
                None
            },
            viewer_gpu_presentation: WindowViewerGpuPresentationState::default(),
            viewer_gpu_submissions: ViewerGpuSubmissionLifecycle::new(),
            staged_viewer_gpu_successors: PreviewGpuFrameStaging::default(),
            pending_viewer_backend_frame: None,
            viewer_gpu_deferred_cleanup: WindowViewerGpuDeferredCleanup::None,
            program_scopes_registered: false,
            program_scopes_submission_id: None,
            program_scopes_refresh_requested: false,
            program_scopes_analysis_identity: None,
            viewer_gpu_output_telemetry: AppUiViewerGpuOutputTelemetry::default(),
            render_diagnostic_reporter: AppUiRenderDiagnosticReporter::default(),
            router: build_event_router(
                host.active_root().id(),
                &host.preferences().shortcut_overrides,
            ),
            ui_runtime: WinitUiRuntime::new(),
            last_cursor: Point::new(0.0, 0.0),
            gestures: gesture::GestureInput::default(),
            openfx_input: super::openfx_input::OpenFxViewerInput::default(),
            last_window_cursor_icon: None,
            current_bounds: std::cell::Cell::new(bounds),
            modifiers_state: Modifiers::none(),
            pending_initial_redraw: true,
            event_loop_failure: None,
            event_loop_telemetry: AppUiEventLoopTelemetry::default(),
            playback_thread_scheduling: mondrian_platform::PlaybackThreadScheduling::default(),
        };
        Ok(Self { session, bounds })
    }

    fn activate(
        mut self,
        viewer_gpu_startup: Option<&mut crate::app::viewer_gpu_startup::ViewerGpuStartupOwner>,
    ) -> Result<AppUiActivatedWindowSession, Box<dyn std::error::Error>> {
        if let Some(startup) = viewer_gpu_startup {
            let (progress, runtime) = startup
                .activate()
                .ok_or("prepared Window GPU generation was incomplete at publication")?;
            self.session.viewer_gpu_device_progress =
                ViewerGpuDeviceGenerationMember::new(progress);
            self.session.viewer_gpu_execution = ViewerGpuDeviceGenerationMember::new(runtime);
        }
        Ok(AppUiActivatedWindowSession { session: self.session, bounds: self.bounds })
    }
}

impl AppUiActivatedWindowSession {
    fn into_parts(self) -> (AppUiWindowSession, Rect) {
        (self.session, self.bounds)
    }
}

fn publish_active_window_session(
    host: &mut AppUiHost,
    session: &AppUiWindowSession,
    bounds: Rect,
) -> Result<(), mondrian_playback::PlaybackError> {
    // These are the only Host-visible candidate mutations. Callers first place
    // an activated GPU generation in an outer active-session owner so a panic
    // here cannot strand it in a temporary candidate Drop. A mode transition
    // projects the new root without laying it out in the retired Window; only
    // these actual activated Window bounds may establish its geometry.
    TreeWalker::layout(host.active_root_mut(), bounds);
    host.set_display_output_snapshot(session.display_snapshot.as_ref());
    host.clear_viewer_cpu_fallback();
    if session.viewer_gpu_device_progress.generation_id().is_some() {
        host.set_effect_frontier_device(session.viewer_gpu_execution.effect_frontier_device());
        host.set_native_decoded_frame_import_support(
            session.viewer_gpu_execution.native_import_support(),
            session.viewer_gpu_execution.native_decode_device_root(),
        );
    }
    // A new native carrier has no surviving picture from the previous Window.
    // Only Playback may renew its persistent obligation; timed demands retain
    // their original deadlines. This also covers a returned App owner whose
    // former Window already consumed the still ticket before closing.
    host.renew_still_frame_demand_after_output_retirement()?;
    Ok(())
}

impl AppUiWindowSession {
    fn configure_surface(&mut self, device: &wgpu::Device) {
        if let Some(owner) = &self.surface_acquisition {
            if let Err(error) = owner.configure(self.config.clone()) {
                owner.close_admission();
                self.event_loop_failure = Some(error.into());
            } else {
                self.window.request_redraw();
            }
        } else {
            self.surface.configure(device, &self.config);
        }
    }

    fn observe_surface_acquisitions(&mut self) -> Result<(), String> {
        if let Some(owner) = &self.surface_acquisition {
            owner.health().map_err(str::to_owned)?;
        }
        let mut index = 0;
        while index < self.retiring_surface_acquisitions.len() {
            if let Some(receipt) = self.retiring_surface_acquisitions[index].try_finish() {
                let failed = !receipt.qualifies();
                self.surface_acquisition_receipts.push(receipt.clone());
                self.retiring_surface_acquisitions.swap_remove(index);
                if failed {
                    return Err(format!("retired native surface did not close: {receipt:?}"));
                }
            } else {
                index += 1;
            }
        }
        Ok(())
    }

    fn shutdown_surface_acquisitions_until(
        &mut self,
        deadline: Instant,
    ) -> SurfaceAcquisitionsShutdown {
        if let Some(owner) = &self.surface_acquisition {
            owner.close_admission();
        }
        for owner in &self.retiring_surface_acquisitions {
            owner.close_admission();
        }
        let active = self.surface_acquisition.as_mut().map_or_else(
            || SurfaceAcquisitionShutdown::not_started(self.surface_generation_id.get()),
            |owner| owner.shutdown_until(deadline),
        );
        for owner in &mut self.retiring_surface_acquisitions {
            self.surface_acquisition_receipts.push(owner.shutdown_until(deadline));
        }
        self.retiring_surface_acquisitions.clear();
        SurfaceAcquisitionsShutdown {
            active,
            retired: self.surface_acquisition_receipts.clone(),
        }
    }

    fn shutdown_viewer_gpu_until(
        &mut self,
        host: &AppUiHost,
        deadline: Instant,
    ) -> AppUiActiveWindowGpuShutdownEvidence {
        let surface_generation = self.surface_generation_id.get();
        let device_generation = self
            .viewer_gpu_device_progress
            .generation_id()
            .map(ViewerGpuDeviceGenerationId::get);
        let surface_acquisitions = Ok(self.shutdown_surface_acquisitions_until(deadline));
        let publication_cleanup = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            clear_viewer_spatial_presentation(self, host);
        }))
        .map_err(|payload| {
            crate::app::execution_panic_diagnostic::execution_panic_diagnostic(
                payload,
                "Window Viewer GPU publication cleanup",
            )
            .to_string()
        });
        let retirement = match self.take_viewer_gpu_generation_retirement() {
            Ok((progress, retirement)) => AppUiWindowGpuRetirementEvidence::Retired(
                progress.retire_device_generation_until(retirement, deadline),
            ),
            Err(WindowViewerGpuGenerationRetirementTakeError::MissingProgressOwner) => {
                AppUiWindowGpuRetirementEvidence::OwnershipFault(
                    AppUiWindowGpuOwnershipFault::MissingProgressOwner,
                )
            }
            Err(WindowViewerGpuGenerationRetirementTakeError::MissingExecutionRuntime) => {
                AppUiWindowGpuRetirementEvidence::OwnershipFault(
                    AppUiWindowGpuOwnershipFault::MissingExecutionRuntime,
                )
            }
        };
        AppUiActiveWindowGpuShutdownEvidence {
            surface_generation,
            device_generation,
            publication_cleanup,
            retirement,
            surface_acquisitions,
        }
    }

    fn take_viewer_gpu_generation_retirement(
        &mut self,
    ) -> Result<
        (
            ViewerGpuDeviceProgressOwner,
            WindowViewerGpuGenerationRetirement,
        ),
        WindowViewerGpuGenerationRetirementTakeError,
    > {
        let progress = self
            .viewer_gpu_device_progress
            .take()
            .ok_or(WindowViewerGpuGenerationRetirementTakeError::MissingProgressOwner)?;
        let Some(runtime) = self.viewer_gpu_execution.take() else {
            // Keep the progress authority in the session so the typed owning
            // fault remains observable. The final fallback Drop may detach it,
            // but this extraction seam never silently leaks or loses it.
            self.viewer_gpu_device_progress = ViewerGpuDeviceGenerationMember::new(progress);
            return Err(WindowViewerGpuGenerationRetirementTakeError::MissingExecutionRuntime);
        };
        let lifecycle = std::mem::replace(
            &mut self.viewer_gpu_submissions,
            ViewerGpuSubmissionLifecycle::new(),
        );
        let device_generation = progress.generation_id();
        Ok((
            progress,
            WindowViewerGpuGenerationRetirement {
                runtime: runtime.into_retirement(),
                profile: self.viewer_gpu_profile.take(),
                device_generation,
                lifecycle,
                _presentation: std::mem::take(&mut self.viewer_gpu_presentation),
                _renderer_device: self.renderer_device.clone(),
                _renderer_queue: self.renderer_queue.clone(),
                _deferred_cleanup: std::mem::take(&mut self.viewer_gpu_deferred_cleanup),
                _completed_submissions: Vec::new(),
                _lost_submission_owners: Vec::new(),
                native_retirement_error_logged: false,
                profiling_retirement_error_logged: false,
            },
        ))
    }
}

fn build_event_router(
    root_id: mondrian_ui_core::types::WidgetId,
    shortcut_overrides: &[AppUiShortcutOverride],
) -> EventRouter {
    let mut router = EventRouter::with_platform_and_tooltip(
        root_id,
        Box::new(SystemPlatformService),
        Box::new(TooltipManagerImpl::new(450)),
    );
    register_shortcuts(&mut router, shortcut_overrides);
    router
}

fn drain_actions_and_sync_window_session(
    host: &mut AppUiHost,
    pending_actions: &PendingUiActions,
    platform: &dyn mondrian_platform::PlatformService,
    elwt: &winit::event_loop::ActiveEventLoop,
    instance: &wgpu::Instance,
    adapter: &wgpu::Adapter,
    device: &wgpu::Device,
    session: &mut AppUiWindowSession,
) -> bool {
    let stage_started = Instant::now();
    let previous_color_engine = session.color_engine.clone();
    let previous_display_policy = session.display_management_policy.clone();
    let previous_program_output = host.active_program_output_color_space();
    let commands =
        host.drain_pending_actions(pending_actions, session.current_bounds.get(), platform);
    rebuild_global_shortcuts(&mut session.router, &host.preferences().shortcut_overrides);
    let should_sync_window = shell_commands_should_sync_window_session(commands);
    apply_shell_commands(commands, &session.window, elwt);
    if should_sync_window {
        sync_window_session_role(host, elwt, instance, adapter, device, session);
        if session.role == AppUiWindowRole::Workspace {
            let (next_color_engine, next_display_policy) = host.resolved_display_color_management();
            if display_color_management_changed(
                &previous_color_engine,
                &previous_display_policy,
                &next_color_engine,
                &next_display_policy,
            ) || previous_program_output != host.active_program_output_color_space()
            {
                refresh_display_output_contract(
                    DisplayOutputContractRefreshReason::DisplayPolicyChanged,
                    adapter,
                    device,
                    session,
                    host,
                );
            }
        }
    }
    session
        .event_loop_telemetry
        .record_stage_duration(AppUiEventLoopStage::DrainActions, stage_started.elapsed());
    should_sync_window
}

fn display_color_management_changed(
    previous_engine: &mondrian_core::ColorEngine,
    previous_policy: &mondrian_core::color_models::DisplayManagementPolicy,
    next_engine: &mondrian_core::ColorEngine,
    next_policy: &mondrian_core::color_models::DisplayManagementPolicy,
) -> bool {
    previous_engine != next_engine || previous_policy != next_policy
}

fn shell_commands_should_sync_window_session(commands: AppUiShellCommands) -> bool {
    !commands.quit
}

fn rebuild_global_shortcuts(
    router: &mut EventRouter,
    shortcut_overrides: &[AppUiShortcutOverride],
) {
    router.shortcut_manager_mut().clear_scope(ShortcutScope::Global);
    register_shortcuts(router, shortcut_overrides);
}

fn sync_window_session_role(
    host: &mut AppUiHost,
    elwt: &winit::event_loop::ActiveEventLoop,
    instance: &wgpu::Instance,
    adapter: &wgpu::Adapter,
    device: &wgpu::Device,
    session: &mut AppUiWindowSession,
) {
    let target_role = window_role_for_mode(host.mode());
    if session.role == target_role {
        return;
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Err(err) =
            replace_window_session(target_role, elwt, instance, adapter, device, host, session)
        {
            let failure = format!("failed to replace app UI native window: {err}");
            tracing::error!("{failure}");
            session.event_loop_failure.get_or_insert(failure);
            elwt.exit();
        }
    }
    #[cfg(target_os = "windows")]
    {
        let _ = instance;
        let old_role = session.role;
        if old_role == AppUiWindowRole::Workspace {
            session.workspace_placement.observe(&session.window);
        }
        // Publication is revoked, but in-flight device owners and callback receivers
        // remain in this session until their existing completion gates release them.
        clear_viewer_spatial_presentation(session, host);
        session.ui_runtime.reset_for_root_change(&session.window);
        session.gestures = gesture::GestureInput::default();
        session.router = build_event_router(
            host.active_root().id(),
            &host.preferences().shortcut_overrides,
        );
        session.last_window_cursor_icon = None;
        session.role = target_role;
        apply_window_role_chrome(&session.window, target_role, session.workspace_placement);
        let size = session.window.inner_size();
        apply_surface_lifecycle_update(
            SurfaceLifecycleReason::RoleChanged,
            (size.width, size.height),
            adapter,
            device,
            session,
            host,
        );
        // The active root changes even when the native size has not changed yet.
        if let Err(err) = publish_active_window_session(host, session, session.current_bounds.get())
        {
            let failure = format!("failed to publish retained app UI window role: {err}");
            tracing::error!("{failure}");
            session.event_loop_failure.get_or_insert(failure);
            elwt.exit();
            return;
        }
        if let Err(err) = host.renew_still_frame_demand_after_output_retirement() {
            let failure = format!("failed to renew app UI window role demand: {err}");
            tracing::error!("{failure}");
            if session.event_loop_failure.is_none() {
                session.event_loop_failure = Some(failure);
            }
            elwt.exit();
            return;
        }
        tracing::info!(
            ?old_role,
            ?target_role,
            surface_generation = session.surface_generation_id.get(),
            "app UI role changed on retained native window"
        );
        session.window.request_redraw();
    }
}

#[derive(Debug, Clone, Copy)]
struct WorkspaceWindowPlacement {
    normal_size: winit::dpi::LogicalSize<f64>,
    maximized: bool,
}

impl Default for WorkspaceWindowPlacement {
    fn default() -> Self {
        Self {
            normal_size: logical_size(WORKSPACE_WINDOW_WIDTH, WORKSPACE_WINDOW_HEIGHT),
            maximized: false,
        }
    }
}

impl WorkspaceWindowPlacement {
    // Give an oversized workspace a usable restore size beneath the maximized window.
    fn fitted(
        self,
        available: winit::dpi::LogicalSize<f64>,
    ) -> (winit::dpi::LogicalSize<f64>, bool) {
        let normal = self.normal_size;
        if normal.width <= available.width && normal.height <= available.height {
            return (normal, false);
        }
        let fit = |requested: f64, limit: f64, min: f32| {
            requested.min((limit * 0.9).floor()).max(f64::from(min)).min(limit)
        };
        (
            winit::dpi::LogicalSize::new(
                fit(normal.width, available.width, WORKSPACE_MIN_WIDTH),
                fit(normal.height, available.height, WORKSPACE_MIN_HEIGHT),
            ),
            true,
        )
    }

    fn observe(&mut self, window: &winit::window::Window) {
        self.record(
            window.inner_size().to_logical(window.scale_factor()),
            window.is_maximized(),
            window.is_minimized().unwrap_or(false),
        );
    }

    fn record(&mut self, size: winit::dpi::LogicalSize<f64>, maximized: bool, minimized: bool) {
        if minimized {
            return;
        }
        self.maximized = maximized;
        if !maximized && size.width > 0.0 && size.height > 0.0 {
            self.normal_size = size;
        }
    }
}

#[cfg(windows)]
fn apply_window_role_chrome(
    window: &winit::window::Window,
    role: AppUiWindowRole,
    workspace: WorkspaceWindowPlacement,
) {
    let chrome = window_chrome_for_role(role);
    window.set_maximized(false);
    window.set_minimized(false);
    // Remove Startup's fixed maximum before raising Workspace's minimum.
    window.set_max_inner_size(None::<winit::dpi::LogicalSize<f64>>);
    window.set_min_inner_size(None::<winit::dpi::LogicalSize<f64>>);
    window.set_title(chrome.title);
    window.set_transparent(chrome.transparent);
    window.set_decorations(chrome.decorations);
    window.set_resizable(chrome.resizable);
    apply_window_corner_preference(window, window_corner_preference_for_role(role));
    fit_window_to_work_area(window, role, workspace);
}

#[cfg(windows)]
fn fit_window_to_work_area(
    window: &winit::window::Window,
    role: AppUiWindowRole,
    workspace: WorkspaceWindowPlacement,
) {
    let chrome = window_chrome_for_role(role);
    let scale = window.scale_factor();
    let mut size = match role {
        AppUiWindowRole::Startup => logical_size(chrome.width, chrome.height),
        AppUiWindowRole::Workspace => workspace.normal_size,
    };
    let mut minimum = chrome.min_size.map(|(w, h)| logical_size(w, h));
    let mut maximize = role == AppUiWindowRole::Workspace && workspace.maximized;
    if let Some(area) = platform_window_chrome::work_area(window) {
        let available = winit::dpi::PhysicalSize::new(
            (area.right - area.left) as u32,
            (area.bottom - area.top) as u32,
        )
        .to_logical::<f64>(scale);
        if let Some(min) = &mut minimum {
            min.width = min.width.min(available.width);
            min.height = min.height.min(available.height);
        }
        if role == AppUiWindowRole::Workspace {
            let (normal, oversized) = workspace.fitted(available);
            size = normal;
            maximize |= oversized;
        } else {
            size.width = size.width.min(available.width);
            size.height = size.height.min(available.height);
        }
        let pixels = size.to_physical::<i32>(scale);
        window.set_outer_position(winit::dpi::PhysicalPosition::new(
            area.left + (area.right - area.left - pixels.width) / 2,
            area.top + (area.bottom - area.top - pixels.height) / 2,
        ));
    }
    window.set_min_inner_size(minimum);
    let _ = window.request_inner_size(size);
    if chrome.max_size.is_some() {
        window.set_max_inner_size(Some(size));
    }
    if maximize {
        window.set_maximized(true);
    }
}

#[cfg(not(target_os = "windows"))]
fn replace_window_session(
    role: AppUiWindowRole,
    elwt: &winit::event_loop::ActiveEventLoop,
    instance: &wgpu::Instance,
    adapter: &wgpu::Adapter,
    device: &wgpu::Device,
    host: &mut AppUiHost,
    session: &mut AppUiWindowSession,
) -> Result<(), Box<dyn std::error::Error>> {
    let old_role = session.role;
    let old_surface_generation = session.surface_generation_id;
    if old_role == AppUiWindowRole::Workspace {
        session.workspace_placement.observe(&session.window);
    }
    let attrs = window_attributes_for_role(role, elwt, Some(session));
    let window = Arc::new(elwt.create_window(attrs)?);
    let surface = instance.create_surface(window.clone())?;
    let queue = session.renderer_queue.clone();
    let prepared = AppUiPreparedWindowSession::prepare(
        role, window, surface, adapter, device, &queue, host, None,
    )?;
    let activated = prepared.activate(None)?;
    let (mut next_session, bounds) = activated.into_parts();
    next_session.workspace_placement = session.workspace_placement;
    // Native-window replacement does not replace the wgpu device generation.
    // The complete candidate is prepared before the active Window is hidden or
    // its publication authority is revoked.
    clear_viewer_spatial_presentation(session, host);
    session.window.set_visible(false);
    next_session
        .retiring_surface_acquisitions
        .append(&mut session.retiring_surface_acquisitions);
    next_session
        .surface_acquisition_receipts
        .append(&mut session.surface_acquisition_receipts);
    if let Some(owner) = session.surface_acquisition.take() {
        owner.close_admission();
        next_session.retiring_surface_acquisitions.push(owner);
    } else {
        next_session
            .surface_acquisition_receipts
            .push(SurfaceAcquisitionShutdown::not_started(
                session.surface_generation_id.get(),
            ));
    }
    handoff_window_viewer_gpu_device_generation(
        &mut session.viewer_gpu_device_progress,
        &mut next_session.viewer_gpu_device_progress,
        &mut session.viewer_gpu_execution,
        &mut next_session.viewer_gpu_execution,
        &mut session.viewer_gpu_profile,
        &mut next_session.viewer_gpu_profile,
        &mut session.viewer_gpu_submissions,
        &mut next_session.viewer_gpu_submissions,
        &mut session.viewer_gpu_deferred_cleanup,
        &mut next_session.viewer_gpu_deferred_cleanup,
    );
    with_window_candidate_installed(
        session,
        &mut next_session,
        |active_session, _retired_session| {
            publish_active_window_session(host, active_session, bounds)
        },
    )?;
    tracing::info!(
        ?old_role,
        ?role,
        surface_generation_before = old_surface_generation.get(),
        surface_generation_after = session.surface_generation_id.get(),
        device_generation = session
            .viewer_gpu_device_progress
            .generation_id()
            .map(ViewerGpuDeviceGenerationId::get),
        "app UI native window replaced"
    );
    // The active session must finish any outstanding native reply before it
    // can offer a press from the replacement window.
    next_session.openfx_input.window_blur();
    session.openfx_input = std::mem::take(&mut next_session.openfx_input);
    host.cancel_live_openfx_edits();
    session.event_loop_proxy = next_session.event_loop_proxy.take();
    attach_window_accessibility(session, elwt);
    session.window.set_visible(true);
    session.window.request_redraw();
    drop(next_session);
    Ok(())
}

#[cfg(any(not(target_os = "windows"), test))]
#[allow(clippy::too_many_arguments)]
fn handoff_window_viewer_gpu_device_generation<P, E, Q, O, C>(
    retiring_progress: &mut P,
    replacement_progress: &mut P,
    retiring_execution: &mut E,
    replacement_execution: &mut E,
    retiring_profile: &mut Q,
    replacement_profile: &mut Q,
    retiring_submissions: &mut ViewerGpuSubmissionLifecycle<O, C>,
    replacement_submissions: &mut ViewerGpuSubmissionLifecycle<O, C>,
    retiring_cleanup: &mut WindowViewerGpuDeferredCleanup,
    replacement_cleanup: &mut WindowViewerGpuDeferredCleanup,
) {
    // The surface/window generation is replaceable; the device-progress
    // worker, execution runtime, callback receiver, retained owners, and their
    // pending cleanup form one indivisible device-generation authority. In
    // particular, an in-flight owner may still protect native decoder
    // resources allocated by the retiring execution runtime.
    std::mem::swap(retiring_progress, replacement_progress);
    std::mem::swap(retiring_execution, replacement_execution);
    std::mem::swap(retiring_profile, replacement_profile);
    std::mem::swap(retiring_submissions, replacement_submissions);
    std::mem::swap(retiring_cleanup, replacement_cleanup);
}

fn window_role_for_mode(mode: AppUiMode) -> AppUiWindowRole {
    match mode {
        AppUiMode::Startup => AppUiWindowRole::Startup,
        AppUiMode::Workspace => AppUiWindowRole::Workspace,
    }
}

fn window_chrome_for_role(role: AppUiWindowRole) -> WindowChrome {
    match role {
        AppUiWindowRole::Startup => WindowChrome {
            title: "Mondrian",
            width: STARTUP_WINDOW_WIDTH,
            height: STARTUP_WINDOW_HEIGHT,
            transparent: true,
            decorations: false,
            rounded_corners: true,
            resizable: false,
            min_size: Some((STARTUP_WINDOW_WIDTH, STARTUP_WINDOW_HEIGHT)),
            max_size: Some((STARTUP_WINDOW_WIDTH, STARTUP_WINDOW_HEIGHT)),
        },
        AppUiWindowRole::Workspace => WindowChrome {
            title: "Mondrian",
            width: WORKSPACE_WINDOW_WIDTH,
            height: WORKSPACE_WINDOW_HEIGHT,
            transparent: false,
            decorations: false,
            rounded_corners: true,
            resizable: true,
            min_size: Some((WORKSPACE_MIN_WIDTH, WORKSPACE_MIN_HEIGHT)),
            max_size: None,
        },
    }
}

fn logical_size(width: f32, height: f32) -> winit::dpi::LogicalSize<f64> {
    winit::dpi::LogicalSize::new(width as f64, height as f64)
}

fn window_surface_alpha_mode(
    role: AppUiWindowRole,
    available: &[wgpu::CompositeAlphaMode],
) -> Result<wgpu::CompositeAlphaMode, &'static str> {
    if !window_uses_compositor_alpha(role) {
        return Ok(wgpu::CompositeAlphaMode::Auto);
    }
    [
        wgpu::CompositeAlphaMode::PostMultiplied,
        wgpu::CompositeAlphaMode::PreMultiplied,
    ]
    .into_iter()
    .find(|mode| available.contains(mode))
    .ok_or("startup surface cannot preserve window transparency")
}

fn window_uses_compositor_alpha(role: AppUiWindowRole) -> bool {
    // macOS uses CAMetalLayer alpha for the borderless startup window. Windows
    // HWND swapchains expose only Opaque and retain their native DWM shape.
    cfg!(target_os = "macos") && window_chrome_for_role(role).transparent
}

fn window_surface_transparency(
    role: AppUiWindowRole,
    window: &winit::window::Window,
    alpha_mode: wgpu::CompositeAlphaMode,
) -> Option<(wgpu::CompositeAlphaMode, u32)> {
    window_uses_compositor_alpha(role).then(|| {
        let radius = mondrian_ui_theme::current_theme().spacing.radius_lg;
        (
            alpha_mode,
            (f64::from(radius) * window.scale_factor()).round() as u32,
        )
    })
}

fn winit_theme_to_theme_preset(theme: Option<winit::window::Theme>) -> ThemePreset {
    match theme {
        Some(winit::window::Theme::Light) => ThemePreset::Light,
        Some(winit::window::Theme::Dark) | None => ThemePreset::Dark,
    }
}

fn window_attributes_for_role(
    role: AppUiWindowRole,
    event_loop: &winit::event_loop::ActiveEventLoop,
    previous: Option<&AppUiWindowSession>,
) -> winit::window::WindowAttributes {
    let placement = previous.map(|s| s.workspace_placement).unwrap_or_default();
    // The initial Windows HWND is fitted to its actual working area after creation.
    if cfg!(windows) && previous.is_none() {
        return fitted_window_attributes(role, placement, None);
    }
    // A replacement surface must fit before its first layout. Wayland can report a
    // current output without identifying a primary one.
    let monitor = previous
        .and_then(|session| session.window.current_monitor())
        .or_else(|| event_loop.primary_monitor())
        .or_else(|| event_loop.available_monitors().next());
    let available = monitor.and_then(|monitor| {
        let size = monitor.size();
        let scale = monitor.scale_factor();
        (size.width > 0 && size.height > 0 && scale.is_finite() && scale > 0.0)
            .then(|| size.to_logical(scale))
    });
    fitted_window_attributes(role, placement, available)
}

fn fitted_window_attributes(
    role: AppUiWindowRole,
    placement: WorkspaceWindowPlacement,
    available: Option<winit::dpi::LogicalSize<f64>>,
) -> winit::window::WindowAttributes {
    let chrome = window_chrome_for_role(role);
    let limit = |mut size: winit::dpi::LogicalSize<f64>| {
        if let Some(area) = available {
            size.width = size.width.min(area.width);
            size.height = size.height.min(area.height);
        }
        size
    };
    let (size, maximize) = match role {
        AppUiWindowRole::Startup => (limit(logical_size(chrome.width, chrome.height)), false),
        AppUiWindowRole::Workspace => {
            let (normal, oversized) = available
                .map(|area| placement.fitted(area))
                .unwrap_or((placement.normal_size, false));
            (normal, placement.maximized || oversized)
        }
    };
    let mut attrs = winit::window::Window::default_attributes()
        .with_title(chrome.title)
        .with_inner_size(size)
        .with_maximized(maximize)
        .with_transparent(chrome.transparent)
        .with_decorations(chrome.decorations)
        .with_resizable(chrome.resizable)
        .with_visible(false);
    if let Some(icon) = app_window_icon() {
        attrs = attrs.with_window_icon(Some(icon));
    }
    if let Some((w, h)) = chrome.min_size {
        attrs = attrs.with_min_inner_size(limit(logical_size(w, h)));
    }
    if let Some((w, h)) = chrome.max_size {
        attrs = attrs.with_max_inner_size(limit(logical_size(w, h)));
    }
    attrs
}

fn app_window_icon() -> Option<winit::window::Icon> {
    const ICON_SIZE: u32 = 64;
    let rgba = crate::product_assets::rasterize_svg_rgba(
        include_str!("../../assets/favicon.svg"),
        ICON_SIZE,
        ICON_SIZE,
    )?;
    winit::window::Icon::from_rgba(rgba, ICON_SIZE, ICON_SIZE).ok()
}

fn window_corner_preference_for_role(role: AppUiWindowRole) -> WindowCornerPreference {
    if window_chrome_for_role(role).rounded_corners {
        WindowCornerPreference::Round
    } else {
        WindowCornerPreference::Default
    }
}

fn apply_window_corner_preference(
    window: &winit::window::Window,
    preference: WindowCornerPreference,
) {
    platform_window_chrome::apply_window_corner_preference(window, preference);
}

fn route_gesture_events(
    host: &mut AppUiHost,
    session: &mut AppUiWindowSession,
    events: Vec<UiEvent>,
    dispatch: &dyn Fn(mondrian_editor_state::Action),
) -> bool {
    let mut released = false;
    for event in events {
        match &event {
            UiEvent::MouseMove { position, .. }
            | UiEvent::MouseDown { position, .. }
            | UiEvent::MouseUp { position, .. } => {
                session.last_cursor = *position;
                if offer_window_openfx_pointer(host, session, &event, dispatch) {
                    continue;
                }
                released |= matches!(event, UiEvent::MouseUp { button: MouseButton::Left, .. });
            }
            UiEvent::FocusLost => {
                session.openfx_input.window_blur();
                host.cancel_live_openfx_edits();
            }
            _ => {}
        }
        route_window_widget_pointer(host, session, event, dispatch);
    }
    released
}

fn route_window_widget_pointer(
    host: &mut AppUiHost,
    session: &mut AppUiWindowSession,
    event: UiEvent,
    dispatch: &dyn Fn(mondrian_editor_state::Action),
) {
    if let UiEvent::MouseDown { position, button: MouseButton::Left, .. } = event
        && session.ui_runtime.is_eyedropper_active()
    {
        session.ui_runtime.finish_eyedropper_at_window_point(
            &session.window,
            &mut session.router,
            host.active_root_mut(),
            position,
            dispatch,
        );
    } else {
        let _ = session.ui_runtime.route_window_event(
            &session.window,
            &mut session.router,
            host.active_root_mut(),
            event,
            dispatch,
        );
    }
}

fn window_openfx_input_is_preempted(
    host: &mut AppUiHost,
    session: &AppUiWindowSession,
    position: Point,
) -> bool {
    use mondrian_ui_core::tree::WidgetTreeView;
    session.router.captured().is_some()
        || session.router.active_drag_payload().is_some()
        || session.ui_runtime.is_eyedropper_active()
        || mondrian_ui_events::hit_test::overlay_hit_test_deepest(
            &WidgetTreeView::new(host.active_root_mut()),
            position,
        )
        .is_some()
}

fn window_openfx_viewer_focus(
    host: &mut AppUiHost,
    session: &AppUiWindowSession,
) -> Option<mondrian_ui_core::types::WidgetId> {
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    if host.active_root().keyboard_focus_scope().is_some()
        || session.router.captured().is_some()
        || session.router.active_drag_payload().is_some()
        || session.ui_runtime.is_eyedropper_active()
    {
        return None;
    }
    let focus = session.router.focused()?;
    let tree = WidgetTreeView::new(host.active_root_mut());
    tree.get(focus)?
        .as_any()?
        .is::<mondrian_ui_widgets::ViewerSurface>()
        .then_some(focus)
}

fn offer_window_openfx_pointer(
    host: &mut AppUiHost,
    session: &mut AppUiWindowSession,
    event: &UiEvent,
    dispatch: &dyn Fn(mondrian_editor_state::Action),
) -> bool {
    use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
    let density = UiWindowCoordinates::from_window(&session.window).pixels_per_point();
    let mut viewer = None;
    if let UiEvent::MouseDown { position, button: MouseButton::Left, .. } = event
        && !window_openfx_input_is_preempted(host, session, *position)
    {
        let tree = WidgetTreeView::new(host.active_root_mut());
        viewer = mondrian_ui_events::hit_test::hit_test_deepest(&tree, *position).filter(|&id| {
            tree.get(id)
                .and_then(|widget| widget.as_any())
                .is_some_and(|widget| widget.is::<mondrian_ui_widgets::ViewerSurface>())
        });
    }
    let offered = session.openfx_input.offer_pointer(host, viewer, density, event);
    if offered && let Some(viewer) = viewer {
        session.ui_runtime.focus_native_widget(
            &session.window,
            &mut session.router,
            host.active_root_mut(),
            viewer,
            dispatch,
        );
    }
    offered
}

fn update_window_cursor_icon(host: &AppUiHost, session: &mut AppUiWindowSession) {
    let next = window_cursor_icon(host, session);
    if session.last_window_cursor_icon != Some(next) {
        session.window.set_cursor(next);
        session.last_window_cursor_icon = Some(next);
    }
}

fn window_cursor_icon(host: &AppUiHost, session: &AppUiWindowSession) -> winit::window::CursorIcon {
    if let Some(direction) = window_resize_direction(session) {
        return direction.into();
    }
    winit_cursor_icon_for_ui_state(
        session.ui_runtime.is_eyedropper_active(),
        session.ui_runtime.widget_cursor_request(),
        splitter_direction_at_cursor(host, session.last_cursor),
        focused_widget_accepts_text_input(
            host.active_root(),
            session.router.focus_manager().focused_widget(),
        ),
    )
}

fn window_resize_direction(session: &AppUiWindowSession) -> Option<winit::window::ResizeDirection> {
    // AppKit provides its own resize handling; winit's explicit drag API is
    // unsupported there. Windows and Linux need client-side edge hit testing.
    if cfg!(target_os = "macos")
        || session.router.captured().is_some()
        || session.ui_runtime.is_eyedropper_active()
    {
        return None;
    }
    let size = session.window.inner_size();
    let scale = session.window.scale_factor() as f32;
    resize_direction_at_point(
        session.role,
        session.window.is_maximized() || session.window.fullscreen().is_some(),
        Point::new(session.last_cursor.x / scale, session.last_cursor.y / scale),
        size.width as f32 / scale,
        size.height as f32 / scale,
    )
}

fn resize_direction_at_point(
    role: AppUiWindowRole,
    expanded: bool,
    point: Point,
    width: f32,
    height: f32,
) -> Option<winit::window::ResizeDirection> {
    use winit::window::ResizeDirection::*;
    const EDGE: f32 = 6.0;
    const CORNER: f32 = 16.0;
    if role != AppUiWindowRole::Workspace
        || expanded
        || !width.is_finite()
        || !height.is_finite()
        || width <= 2.0 * CORNER
        || height <= 2.0 * CORNER
        || !point.x.is_finite()
        || !point.y.is_finite()
        || point.x < 0.0
        || point.y < 0.0
        || point.x >= width
        || point.y >= height
    {
        return None;
    }
    let left = point.x < EDGE;
    let right = point.x >= width - EDGE;
    let top = point.y < EDGE;
    let bottom = point.y >= height - EDGE;
    match (left || right, top || bottom) {
        (false, false) => None,
        _ if (left && point.y < CORNER) || (top && point.x < CORNER) => Some(NorthWest),
        _ if (right && point.y < CORNER) || (top && point.x >= width - CORNER) => Some(NorthEast),
        _ if (left && point.y >= height - CORNER) || (bottom && point.x < CORNER) => {
            Some(SouthWest)
        }
        _ if (right && point.y >= height - CORNER) || (bottom && point.x >= width - CORNER) => {
            Some(SouthEast)
        }
        _ if left => Some(West),
        _ if right => Some(East),
        _ if top => Some(North),
        _ => Some(South),
    }
}

fn splitter_direction_at_cursor(host: &AppUiHost, cursor: Point) -> Option<SplitDirection> {
    if host.mode() != AppUiMode::Workspace || host.root().floating_at(cursor) {
        return None;
    }
    host.root()
        .dock()
        .collect_grab_zones()
        .iter()
        .find(|(zone, _)| zone.contains(cursor))
        .map(|(_, direction)| *direction)
}

fn focused_widget_accepts_text_input(
    root: &dyn mondrian_ui_core::Widget,
    focused: Option<WidgetId>,
) -> bool {
    focused.is_some_and(|id| widget_tree_accepts_text_input(root, id))
}

fn widget_tree_accepts_text_input(
    widget: &dyn mondrian_ui_core::Widget,
    focused: WidgetId,
) -> bool {
    if widget.id() == focused {
        return widget.accepts_text_input();
    }
    for index in 0..widget.child_count() {
        if let Some(child) = widget.child(index)
            && widget_tree_accepts_text_input(child, focused)
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
fn window_bounds_for_role(role: AppUiWindowRole) -> Rect {
    let chrome = window_chrome_for_role(role);
    Rect::new(0.0, 0.0, chrome.width, chrome.height)
}

fn apply_shell_commands(
    commands: AppUiShellCommands,
    window: &winit::window::Window,
    elwt: &winit::event_loop::ActiveEventLoop,
) {
    if commands.toggle_fullscreen {
        toggle_window_fullscreen(window);
    }
    if commands.toggle_maximize {
        window.set_maximized(!window.is_maximized());
    }
    if commands.minimize {
        window.set_minimized(true);
    }
    if commands.begin_window_drag {
        let _ = window.drag_window();
    }
    if commands.quit {
        elwt.exit();
    }
}

fn toggle_window_fullscreen(window: &winit::window::Window) {
    if window.fullscreen().is_some() {
        window.set_fullscreen(None);
    } else {
        window.set_fullscreen(Some(winit::window::Fullscreen::Borderless(
            window.current_monitor(),
        )));
    }
}

#[cfg(target_os = "windows")]
mod platform_window_chrome {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;

    use super::WindowCornerPreference;

    pub(super) fn work_area(
        window: &winit::window::Window,
    ) -> Option<windows_sys::Win32::Foundation::RECT> {
        use windows_sys::Win32::Graphics::Gdi::{
            GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
        };
        let RawWindowHandle::Win32(handle) = window.window_handle().ok()?.as_raw() else {
            return None;
        };
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: The active window owns this HWND. The output buffer is initialized
        // with the matching size and remains live for the synchronous query.
        unsafe {
            let monitor = MonitorFromWindow(handle.hwnd.get() as _, MONITOR_DEFAULTTONEAREST);
            if monitor.is_null() || GetMonitorInfoW(monitor, &mut info) == 0 {
                return None;
            }
        }
        let area = info.rcWork;
        (area.right > area.left && area.bottom > area.top).then_some(area)
    }

    const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
    const DWMWCP_DEFAULT: u32 = 0;
    const DWMWCP_ROUND: u32 = 2;

    pub(super) fn apply_window_corner_preference(
        window: &winit::window::Window,
        preference: WindowCornerPreference,
    ) {
        let Ok(window_handle) = window.window_handle() else {
            return;
        };
        let RawWindowHandle::Win32(handle) = window_handle.as_raw() else {
            return;
        };

        let preference = match preference {
            WindowCornerPreference::Default => DWMWCP_DEFAULT,
            WindowCornerPreference::Round => DWMWCP_ROUND,
        };
        let hwnd = handle.hwnd.get() as windows_sys::Win32::Foundation::HWND;

        // SAFETY: winit owns a live top-level HWND on this thread and the
        // attribute payload is a pointer to a properly sized DWORD value for
        // the duration of the call.
        let result = unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                std::ptr::addr_of!(preference).cast(),
                std::mem::size_of_val(&preference) as u32,
            )
        };
        if result < 0 {
            tracing::debug!(
                hresult = result,
                "failed to apply Windows DWM window corner preference"
            );
        }
    }
}

#[cfg(not(target_os = "windows"))]
mod platform_window_chrome {
    use super::WindowCornerPreference;

    pub(super) fn apply_window_corner_preference(
        _window: &winit::window::Window,
        _preference: WindowCornerPreference,
    ) {
    }
}

#[cfg(test)]
mod tests;
