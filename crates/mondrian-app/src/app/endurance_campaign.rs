//! Validation-only serial coordinator for commercial endurance workloads.
//!
//! The coordinator owns cadence, native process-tree sampling, phase order,
//! bounded evidence publication, and fail-closed terminal capture. Concrete
//! product runtimes own Playback, Reference Output, Export, recovery, and
//! synchronous worker shutdown; this module never reinterprets their facts.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use mondrian_export::{ExportEnduranceSnapshot, ExportQueueShutdownEvidence};
use mondrian_platform::{
    EndurancePhaseKind, EndurancePhaseRequirement, EndurancePhaseTerminalStatus,
    EnduranceQualificationProfile, EnduranceRunManifest, EnduranceRunOwnerClosureEvidence,
    ProcessMemoryProbe, ProcessMemoryScope,
};
use mondrian_playback::PlaybackEvidenceReport;
use mondrian_reference_output::ReferenceOutputDiagnostics;
use sha2::{Digest, Sha256};
use thiserror::Error;

use super::endurance_machine_plan::{
    CommercialEnduranceMachinePlanError, PreparedCommercialEnduranceMachinePlan,
};
use super::endurance_qualification::{
    EnduranceCaptureError, EnduranceCaptureFacts, EndurancePhaseCapture, EnduranceRecoveryStep,
    EnduranceRunCapture, EnduranceRunIdentity, EnduranceSampleTiming,
};
use super::endurance_recovery::EnduranceRecoveryOperationReceipt;
pub use super::endurance_shutdown::{
    AppAudioSourceCacheShutdownEvidence, AppEnduranceShutdownEvidence, AppProjectShutdownEvidence,
    EnduranceWorkerShutdownEvidence,
};
pub use super::endurance_workload::{EnduranceNotRunAdmission, EndurancePhaseAdmission};
use super::endurance_workload::{EnduranceWorkloadError, PreparedEnduranceWorkload};
use super::execution_resource_coordination::{
    ExecutionResourcePressure, ExecutionResourcePressureSource, ResourceTrimRequest,
};
use super::headless_execution_startup::{startup_panic_diagnostic, HeadlessExecutionStartFailure};
pub use super::headless_execution_startup::{
    HeadlessStartupClosedFailure, HeadlessStartupGpuShutdownEvidence,
    HeadlessStartupShutdownEvidence,
};
use super::headless_realtime_playback::{
    capture_headless_endurance_owner_snapshot, HeadlessEnduranceOwnerSnapshot,
    HeadlessEnduranceShutdownProjection, HeadlessGpuExecutionDisposition,
    HeadlessGpuExecutionObserver, HeadlessPreviewSample, HeadlessRealtimePlaybackSession,
};
use super::headless_viewer_gpu::HeadlessPreviewGpuDependencyBarrierEvidence;
use super::preview_runtime::PreviewRuntimeShutdownEvidence;
pub use super::viewer_gpu_device_progress::{
    ViewerGpuDeviceGenerationTerminalKind,
    ViewerGpuDeviceProgressShutdownEvidence as EnduranceGpuShutdownEvidence,
};
pub use super::viewer_gpu_startup::ViewerGpuStartupShutdownEvidence;
use super::waveform_service::{
    AudioWaveformService, AudioWaveformShutdownEvidence, AudioWaveformStartupFailure,
    AudioWaveformStartupShutdownEvidence,
};
use super::AppState;

/// Actual consuming receipts for a failed execution-group startup.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct EnduranceStartupOwnerClosure {
    /// Waveform construction unwound before returning a consuming owner.
    pub waveform_construction_unverified: bool,
    /// The unique App owner consumed under the same deadline.
    pub app: AppEnduranceShutdownEvidence,
    /// Actual Headless creation stage and cleanup, not a normal session snapshot.
    pub headless: HeadlessStartupShutdownEvidence,
    /// Present only if Waveform construction actually returned its owner.
    pub waveform: Option<AudioWaveformShutdownEvidence>,
    /// Exact partial Waveform construction inventory, mutually exclusive with a complete owner.
    pub waveform_startup: Option<AudioWaveformStartupShutdownEvidence>,
}

impl EnduranceStartupOwnerClosure {
    /// Whether all created owners closed without qualifying the failed startup.
    pub fn all_created_resources_released(&self) -> bool {
        !self.waveform_construction_unverified
            && self.app.all_resources_released()
            && self.headless.all_created_resources_released()
            && self.waveform.as_ref().is_none_or(|receipt| receipt.all_resources_released())
            && !(self.waveform.is_some() && self.waveform_startup.is_some())
            && self
                .waveform_startup
                .is_none_or(|receipt| receipt.all_created_resources_released())
    }
}

/// Opaque owning startup failure. Consume it before erasing its diagnostic.
#[must_use = "consume failed execution startup with the actual App owner"]
pub struct EnduranceExecutionStartFailure {
    waveform_construction_unverified: bool,
    headless: HeadlessExecutionStartFailure,
    waveform: Option<Arc<AudioWaveformService>>,
    waveform_startup: Option<AudioWaveformStartupFailure>,
}

impl std::fmt::Debug for EnduranceExecutionStartFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("EnduranceExecutionStartFailure")
            .field("headless", &self.headless)
            .field("waveform_created", &self.waveform.is_some())
            .finish()
    }
}

impl EnduranceExecutionStartFailure {
    /// Original structured diagnostic; borrowing does not release any owner.
    pub fn diagnostic(&self) -> &anyhow::Error {
        self.headless.diagnostic()
    }

    /// Consume the failed startup and App with one unchanged absolute deadline.
    pub fn shutdown_until(
        mut self,
        mut app: AppState,
        deadline: Instant,
    ) -> (anyhow::Error, EnduranceStartupOwnerClosure) {
        self.headless.begin_shutdown();
        if let Some(waveform) = &self.waveform {
            waveform.begin_shutdown();
        }
        if let Some(waveform) = &self.waveform_startup {
            waveform.begin_shutdown();
        }
        app.begin_endurance_shutdown();
        let (diagnostic, headless) = self.headless.shutdown_until(deadline);
        let waveform = self.waveform.map(|owner| owner.shutdown_until(deadline));
        let waveform_startup = self.waveform_startup.map(|owner| owner.shutdown_until(deadline));
        let app = app.shutdown_for_endurance(deadline);
        (
            diagnostic,
            EnduranceStartupOwnerClosure {
                app,
                headless,
                waveform,
                waveform_startup,
                waveform_construction_unverified: self.waveform_construction_unverified,
            },
        )
    }
}

/// Synchronous closure across Headless and every AppState execution owner.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct EnduranceExecutionOwnerClosure {
    /// Complete Preview worker inventory.
    pub preview: PreviewRuntimeShutdownEvidence,
    /// Complete consuming inventory for every owner embedded in AppState.
    pub app: AppEnduranceShutdownEvidence,
    /// Complete consuming inventory for the product Waveform owner.
    pub waveform: AudioWaveformShutdownEvidence,
    /// Bounded GPU progress and generation-retirement evidence.
    pub gpu: EnduranceGpuShutdownEvidence,
    /// Proof that GPU-side decoded-frame owners were released before Preview teardown.
    pub gpu_preview_dependency_barrier: Option<HeadlessPreviewGpuDependencyBarrierEvidence>,
    /// Owner snapshot failure retained after consuming cleanup completed.
    pub owner_snapshot_failure: Option<String>,
    /// Terminal projection failure retained without discarding consuming receipts.
    pub terminal_projection_failure: Option<String>,
    terminal_owner_snapshot: HeadlessEnduranceOwnerSnapshot,
}

impl EnduranceExecutionOwnerClosure {
    /// Whether every software execution owner returned without panic or detach.
    pub fn all_workers_terminated(&self) -> bool {
        self.preview.all_workers_terminated()
            && self.app.all_resources_released()
            && self.waveform.all_resources_released()
            && self.gpu.qualifies_normal_runtime()
            && self
                .gpu_preview_dependency_barrier
                .as_ref()
                .is_some_and(HeadlessPreviewGpuDependencyBarrierEvidence::is_complete)
    }

    /// Seal terminal gauges while retaining cumulative pre-shutdown failures.
    pub fn capture_facts(&self) -> EnduranceCaptureFacts {
        EnduranceCaptureFacts::from_headless_owner_snapshot(self.terminal_owner_snapshot)
    }
}

fn retain_terminal_owner_projection(
    owner_snapshot: HeadlessEnduranceOwnerSnapshot,
    projection: HeadlessEnduranceShutdownProjection,
    prior_failure: Option<String>,
) -> (HeadlessEnduranceOwnerSnapshot, Option<String>) {
    if let Some(failure) = prior_failure {
        return (
            owner_snapshot.fail_closed_after_shutdown(projection),
            Some(failure),
        );
    }
    match owner_snapshot.after_shutdown(projection) {
        Ok(snapshot) => (snapshot, None),
        Err(error) => (
            owner_snapshot.fail_closed_after_shutdown(projection),
            Some(format!("project Headless terminal owner snapshot: {error}")),
        ),
    }
}

/// Exact retired and partially constructed inventory for a local Headless device replacement.
#[cfg(feature = "validation")]
#[derive(Debug, Default, serde::Serialize)]
pub(crate) struct LocalHeadlessReopenOwners {
    pub(crate) preview: Option<PreviewRuntimeShutdownEvidence>,
    pub(crate) gpu: Option<EnduranceGpuShutdownEvidence>,
    pub(crate) gpu_preview_dependency_barrier: Option<HeadlessPreviewGpuDependencyBarrierEvidence>,
    pub(crate) failed_startup: Option<HeadlessStartupShutdownEvidence>,
    pub(crate) construction_unverified: bool,
    pub(crate) replacement_installed: bool,
    pub(crate) failure: Option<String>,
}
/// Raw closure of the inventory actually remaining in a local smoke group.
#[cfg(feature = "validation")]
#[derive(Debug, serde::Serialize)]
pub(crate) enum LocalSmokeOwnerShutdown {
    Complete(Box<EnduranceExecutionOwnerClosure>),
    /// Old and partial replacement Headless receipts are in the preceding reopen record.
    AfterHeadlessRetirement {
        app: Box<AppEnduranceShutdownEvidence>,
        waveform: Box<AudioWaveformShutdownEvidence>,
    },
}

#[cfg(feature = "validation")]
impl LocalSmokeOwnerShutdown {
    pub(crate) fn all_remaining_resources_released(&self) -> bool {
        match self {
            Self::Complete(raw) => raw.all_workers_terminated(),
            Self::AfterHeadlessRetirement { app, waveform } => {
                app.all_resources_released() && waveform.all_resources_released()
            }
        }
    }
}
/// Validation owner group using the production Headless Preview/GPU and Audio paths.
pub struct EnduranceExecutionOwners {
    realtime: Option<HeadlessRealtimePlaybackSession>,
    waveform: Arc<AudioWaveformService>,
    stopped_preparation:
        Option<super::headless_realtime_playback::HeadlessStoppedPicturePreparation>,
    av_completions:
        std::collections::VecDeque<super::headless_av_evidence::HeadlessAvPictureCompletion>,
    latest_gpu_execution: Option<EnduranceGpuExecutionObservation>,
}

/// Bounded projection of the existing completed GPU callback, not a new timer.
#[derive(Debug, serde::Serialize)]
pub(crate) struct EnduranceGpuExecutionObservation {
    submission_id: u64,
    output_width: u32,
    output_height: u32,
    disposition: HeadlessGpuExecutionDisposition,
    completed_demand: Option<mondrian_playback::FrameDemandIdentity>,
    gpu_completion_observed: bool,
    record_submit_us: u64,
    completion_wait_us: u64,
    decode_execution: super::preview_execution::PreviewDecodeExecutionSummary,
    stage_diagnostics: Option<mondrian_renderer::color::RenderColorStageDiagnostics>,
}

impl EnduranceGpuExecutionObservation {
    #[cfg(feature = "validation")]
    pub(crate) fn output_extent(&self) -> mondrian_core::Resolution {
        mondrian_core::Resolution {
            width: self.output_width,
            height: self.output_height,
        }
    }
}

struct EnduranceRealtimeObserver<'a> {
    latest: &'a mut Option<EnduranceGpuExecutionObservation>,
}

impl HeadlessGpuExecutionObserver for EnduranceRealtimeObserver<'_> {
    fn execution_completed(
        &mut self,
        execution: super::headless_viewer_gpu::HeadlessViewerGpuExecution,
        disposition: HeadlessGpuExecutionDisposition,
        completed_demand: Option<mondrian_playback::FrameDemandIdentity>,
    ) {
        *self.latest = Some(EnduranceGpuExecutionObservation {
            submission_id: execution.submission_id,
            output_width: execution.output_width,
            output_height: execution.output_height,
            disposition,
            completed_demand,
            gpu_completion_observed: execution.gpu_completion_observed,
            record_submit_us: execution.record_submit_us,
            completion_wait_us: execution.completion_wait_us,
            decode_execution: execution.decode_execution,
            stage_diagnostics: execution.stage_diagnostics,
        });
    }

    fn current_output_presented(
        &mut self,
        _completed_demand: Option<mondrian_playback::FrameDemandIdentity>,
    ) {
    }
    fn successor_preparation(&mut self, _ready: bool) {}
}

#[derive(Debug, Clone, Copy)]
pub(super) struct EnduranceRealtimeIntervalObservation {
    pub(super) before_epoch: u64,
    pub(super) before_frame: i64,
    pub(super) after_epoch: u64,
    pub(super) after_frame: i64,
    pub(super) sample: HeadlessPreviewSample,
    pub(super) coordinator_timing:
        super::headless_realtime_playback::HeadlessRealtimeCoordinatorTiming,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct EnduranceCachePressureObservation {
    pub(super) decision_revision: u64,
    pub(super) pressure: ExecutionResourcePressure,
    pub(super) trim: ResourceTrimRequest,
    pub(super) decision_sha256: String,
    pub(super) resource_decision_applications: u64,
    pub(super) media_cache_bytes: u64,
    pub(super) media_cache_entries: u64,
    pub(super) media_cache_resource_units: u64,
    pub(super) gpu_device_losses: u64,
    pub(super) fatal_errors: u64,
    pub(super) export_failures: u64,
}

impl EnduranceExecutionOwners {
    /// Preserve the precise remaining inventory after a local replacement failed.
    #[cfg(feature = "validation")]
    pub(crate) fn shutdown_local_smoke_until(
        self,
        mut app: AppState,
        deadline: Instant,
    ) -> Result<LocalSmokeOwnerShutdown, EnduranceCampaignError> {
        if self.realtime.is_some() {
            return self
                .shutdown_until(app, deadline)
                .map(|raw| LocalSmokeOwnerShutdown::Complete(Box::new(raw)));
        }
        let Self { realtime: _, waveform, .. } = self;
        waveform.begin_shutdown();
        app.begin_endurance_shutdown();
        let waveform = waveform.shutdown_until(deadline);
        let app = app.shutdown_for_endurance(deadline);
        Ok(LocalSmokeOwnerShutdown::AfterHeadlessRetirement {
            app: Box::new(app),
            waveform: Box::new(waveform),
        })
    }
    /// Consume the actual old Preview/GPU pair before installing a new shared session.
    /// The caller must settle Playback and pause its physical Audio transport first.
    #[cfg(feature = "validation")]
    pub(crate) fn reopen_local_headless_until(
        &mut self,
        deadline: Instant,
    ) -> LocalHeadlessReopenOwners {
        self.latest_gpu_execution = None;
        let mut raw = LocalHeadlessReopenOwners::default();
        let Some(session) = self.realtime.take() else {
            raw.failure = Some("local Headless reopen has no old session".to_owned());
            return raw;
        };
        let mut shutdown_owners = session.into_shutdown_owners();
        shutdown_owners.begin_shutdown();
        let shutdown = shutdown_owners.shutdown_until(deadline);
        let preview = shutdown.preview;
        let gpu = shutdown.gpu;
        let gpu_preview_dependency_barrier = shutdown.gpu_preview_dependency_barrier;
        let clean = gpu_preview_dependency_barrier.is_complete()
            && preview.all_workers_terminated()
            && gpu.qualifies_normal_runtime();
        raw.preview = Some(preview);
        raw.gpu = Some(gpu);
        raw.gpu_preview_dependency_barrier = Some(gpu_preview_dependency_barrier);
        if !clean || Instant::now() >= deadline {
            raw.failure = Some(
                "old local Headless session did not close before the original deadline".to_owned(),
            );
            return raw;
        }
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            HeadlessRealtimePlaybackSession::new,
        )) {
            Ok(Ok(session)) => {
                self.realtime = Some(session);
                raw.replacement_installed = true;
            }
            Ok(Err(failure)) => {
                let (diagnostic, evidence) = failure.shutdown_until(deadline);
                raw.failure = Some(diagnostic.to_string());
                raw.failed_startup = Some(evidence);
            }
            Err(payload) => {
                raw.construction_unverified = true;
                raw.failure = Some(startup_panic_diagnostic(payload).to_string());
            }
        }
        raw
    }
    /// Start real software execution owners without admitting a campaign phase.
    pub fn start(app: &AppState) -> Result<Self, EnduranceExecutionStartFailure> {
        Self::start_with_headless(app, HeadlessRealtimePlaybackSession::new)
    }

    pub(super) fn start_with_headless(
        app: &AppState,
        create: impl FnOnce() -> Result<HeadlessRealtimePlaybackSession, HeadlessExecutionStartFailure>,
    ) -> Result<Self, EnduranceExecutionStartFailure> {
        Self::start_with_factories(app, create, AudioWaveformService::try_start)
    }

    pub(super) fn start_with_factories(
        app: &AppState,
        create: impl FnOnce() -> Result<HeadlessRealtimePlaybackSession, HeadlessExecutionStartFailure>,
        create_waveform: impl FnOnce() -> Result<Arc<AudioWaveformService>, AudioWaveformStartupFailure>,
    ) -> Result<Self, EnduranceExecutionStartFailure> {
        let realtime = create().map_err(|headless| EnduranceExecutionStartFailure {
            headless,
            waveform: None,
            waveform_startup: None,
            waveform_construction_unverified: false,
        })?;
        let mut waveform = None;
        let mut waveform_startup = None;
        let setup = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            match create_waveform() {
                Ok(owner) => waveform = Some(owner),
                Err(failure) => {
                    // Retain the live partial owner before erasing its diagnostic.
                    waveform_startup = Some(failure);
                    let diagnostic = waveform_startup
                        .as_ref()
                        .expect("installed failed Waveform owner")
                        .diagnostic()
                        .clone();
                    return Err(anyhow::Error::new(diagnostic));
                }
            }
            waveform
                .as_ref()
                .expect("created Waveform owner")
                .set_library(app.asset_library_handle());
            Ok(())
        }));
        let diagnostic = match setup {
            Ok(Ok(())) => None,
            Ok(Err(diagnostic)) => Some(diagnostic),
            Err(payload) => Some(startup_panic_diagnostic(payload)),
        };
        if let Some(diagnostic) = diagnostic {
            let headless = realtime.into_shutdown_owners().into_binding_failure(diagnostic);
            return Err(EnduranceExecutionStartFailure {
                // A factory that unwinds without returning any inventory stays
                // unverified; owning Waveform failures retain their exact stage.
                waveform_construction_unverified: waveform.is_none() && waveform_startup.is_none(),
                headless,
                waveform,
                waveform_startup,
            });
        }
        Ok(Self {
            realtime: Some(realtime),
            stopped_preparation: None,
            av_completions: std::collections::VecDeque::new(),
            latest_gpu_execution: None,
            waveform: waveform.expect("completed Waveform setup"),
        })
    }

    pub(super) fn prepare_stopped_picture(
        &mut self,
        app: &mut AppState,
        deadline: Instant,
    ) -> Result<
        super::headless_realtime_playback::HeadlessStoppedPicturePreparation,
        EnduranceCampaignError,
    > {
        let mut observer = EnduranceRealtimeObserver { latest: &mut self.latest_gpu_execution };
        let evidence = self
            .realtime
            .as_mut()
            .ok_or_else(|| {
                EnduranceCampaignError::Runtime(
                    "Headless realtime execution session is missing".to_owned(),
                )
            })?
            .prepare_stopped_picture(app, &mut observer, deadline)
            .map_err(|error| EnduranceCampaignError::Runtime(format!("{error:#}")))?;
        self.stopped_preparation.get_or_insert(evidence);
        Ok(evidence)
    }

    #[cfg(feature = "validation")]
    pub(crate) fn stopped_preparation(
        &self,
    ) -> Option<super::headless_realtime_playback::HeadlessStoppedPicturePreparation> {
        self.stopped_preparation
    }

    pub(super) fn begin_realtime_window(
        &mut self,
        app: &AppState,
        absolute_deadline: Option<Instant>,
    ) -> Result<(), EnduranceCampaignError> {
        self.realtime
            .as_mut()
            .ok_or_else(|| {
                EnduranceCampaignError::Runtime(
                    "Headless realtime execution session is missing".to_owned(),
                )
            })?
            .begin_realtime(app, absolute_deadline)
            .map_err(|error| EnduranceCampaignError::Runtime(error.to_string()))
    }

    pub(super) fn run_realtime_interval(
        &mut self,
        app: &mut AppState,
        gpu_completion_timeout: Duration,
    ) -> Result<EnduranceRealtimeIntervalObservation, EnduranceCampaignError> {
        let before_epoch = app.playback_epoch().get();
        let before_frame = app.current_frame();
        let mut observer = EnduranceRealtimeObserver { latest: &mut self.latest_gpu_execution };
        let realtime = self.realtime.as_mut().ok_or_else(|| {
            EnduranceCampaignError::Runtime(
                "Headless realtime execution session is missing".to_owned(),
            )
        })?;
        let sample = realtime
            .run_production_av_interval(app, &mut observer, gpu_completion_timeout)
            .map_err(|error| EnduranceCampaignError::Runtime(error.to_string()))?;
        let coordinator_timing = realtime.realtime_timing().ok_or_else(|| {
            EnduranceCampaignError::Runtime(
                "Headless realtime timing owner disappeared after a completed interval".to_owned(),
            )
        })?;
        Ok(EnduranceRealtimeIntervalObservation {
            before_epoch,
            before_frame,
            after_epoch: app.playback_epoch().get(),
            after_frame: app.current_frame(),
            sample,
            coordinator_timing,
        })
    }

    #[cfg(feature = "validation")]
    pub(super) fn complete_current_picture(
        &mut self,
        app: &mut AppState,
        gpu_completion_timeout: Duration,
    ) -> Result<HeadlessPreviewSample, EnduranceCampaignError> {
        let mut observer = EnduranceRealtimeObserver { latest: &mut self.latest_gpu_execution };
        self.realtime
            .as_mut()
            .ok_or_else(|| {
                EnduranceCampaignError::Runtime(
                    "Headless realtime execution session is missing".to_owned(),
                )
            })?
            .complete_current_video_opportunity(app, &mut observer, gpu_completion_timeout)
            .map_err(|error| EnduranceCampaignError::Runtime(error.to_string()))
    }

    /// Close one exact recovery picture only after the real Audio Device owns its clock.
    pub(super) fn complete_current_av_picture(
        &mut self,
        app: &mut AppState,
        timeout: Duration,
    ) -> Result<super::headless_av_evidence::HeadlessAvPictureCompletion, EnduranceCampaignError>
    {
        let mut observer = EnduranceRealtimeObserver { latest: &mut self.latest_gpu_execution };
        let completion = self
            .realtime
            .as_mut()
            .ok_or_else(|| {
                EnduranceCampaignError::Runtime(
                    "Headless realtime execution session is missing".to_owned(),
                )
            })?
            .complete_current_av_opportunity(app, &mut observer, timeout)
            .map_err(|error| EnduranceCampaignError::Runtime(error.to_string()))?;
        if self.av_completions.len() == 32 {
            self.av_completions.pop_front();
        }
        self.av_completions.push_back(completion.clone());
        Ok(completion)
    }

    #[cfg(feature = "validation")]
    pub(crate) fn av_completions(
        &self,
    ) -> &std::collections::VecDeque<super::headless_av_evidence::HeadlessAvPictureCompletion> {
        &self.av_completions
    }

    pub(super) fn capture_cache_pressure_observation(
        &self,
        app: &AppState,
    ) -> Result<EnduranceCachePressureObservation, EnduranceCampaignError> {
        let realtime = self.realtime.as_ref().ok_or_else(|| {
            EnduranceCampaignError::Runtime(
                "Headless realtime execution session is missing".to_owned(),
            )
        })?;
        let preview = realtime
            .preview()
            .map_err(|error| EnduranceCampaignError::Runtime(error.to_string()))?
            .diagnostics();
        let owner = realtime
            .endurance_owner_snapshot(app)
            .map_err(|error| EnduranceCampaignError::Runtime(error.to_string()))?;
        let decision = app.execution_resource_decision();
        let export = app.export_endurance_snapshot(0);
        Ok(EnduranceCachePressureObservation {
            decision_revision: decision.revision,
            pressure: decision.pressure,
            trim: decision.preview.trim,
            decision_sha256: cache_pressure_decision_sha256(&decision)?,
            resource_decision_applications: preview.resource_decision_applications,
            media_cache_bytes: u64::try_from(preview.frame_store.media_reserved_bytes).map_err(
                |_| {
                    EnduranceCampaignError::Runtime(
                        "Preview media-cache bytes exceeded u64".to_owned(),
                    )
                },
            )?,
            media_cache_entries: u64::try_from(preview.frame_store.media_entries).map_err(
                |_| {
                    EnduranceCampaignError::Runtime(
                        "Preview media-cache entries exceeded u64".to_owned(),
                    )
                },
            )?,
            media_cache_resource_units: u64::try_from(preview.frame_store.media_resource_units)
                .map_err(|_| {
                    EnduranceCampaignError::Runtime(
                        "Preview media-cache resource units exceeded u64".to_owned(),
                    )
                })?,
            gpu_device_losses: owner.gpu_device_losses(),
            fatal_errors: owner.fatal_errors(),
            export_failures: export.failures,
        })
    }

    /// Reconcile the persistent session's submitted resources before changing grants.
    pub(super) fn settle_gpu_submissions(
        &mut self,
        app: &mut AppState,
        deadline: Instant,
    ) -> Result<(), EnduranceCampaignError> {
        self.realtime
            .as_mut()
            .ok_or_else(|| {
                EnduranceCampaignError::Runtime(
                    "Headless realtime execution session is missing".to_owned(),
                )
            })?
            .settle_gpu_submissions(app, deadline)
            .map_err(|error| EnduranceCampaignError::Runtime(error.to_string()))
    }

    pub(super) fn apply_cache_pressure(
        &mut self,
        app: &AppState,
        pressure: ExecutionResourcePressure,
    ) -> Result<EnduranceCachePressureObservation, EnduranceCampaignError> {
        app.observe_execution_resource_pressure(pressure);
        let decision = app.execution_resource_decision();
        if decision.pressure != pressure
            || decision.pressure_source != ExecutionResourcePressureSource::Manual
        {
            return Err(EnduranceCampaignError::Runtime(
                "manual cache-pressure decision was not retained by the product coordinator"
                    .to_owned(),
            ));
        }
        let realtime = self.realtime.as_mut().ok_or_else(|| {
            EnduranceCampaignError::Runtime(
                "Headless realtime execution session is missing".to_owned(),
            )
        })?;
        let (preview, gpu) = realtime
            .bound_resources()
            .map_err(|error| EnduranceCampaignError::Runtime(error.to_string()))?;
        preview.apply_resource_decision(&decision.preview);
        gpu.apply_resource_decision(&decision.preview.viewer_gpu)
            .map_err(|error| EnduranceCampaignError::Runtime(error.to_string()))?;
        self.capture_cache_pressure_observation(app)
    }

    pub(super) fn finish_realtime_window(&mut self) -> Result<(), EnduranceCampaignError> {
        let _timing = self
            .realtime
            .as_mut()
            .ok_or_else(|| {
                EnduranceCampaignError::Runtime(
                    "Headless realtime execution session is missing".to_owned(),
                )
            })?
            .finish_realtime()
            .map_err(|error| EnduranceCampaignError::Runtime(error.to_string()))?;
        Ok(())
    }

    /// Read only the last actual completed GPU callback owned by this group.
    #[cfg(feature = "validation")]
    pub(crate) fn latest_gpu_execution(&self) -> Option<&EnduranceGpuExecutionObservation> {
        self.latest_gpu_execution.as_ref()
    }

    #[cfg(feature = "validation")]
    pub(crate) fn preview_diagnostics(&self) -> Option<super::preview_runtime::PreviewDiagnostics> {
        self.realtime.as_ref()?.realtime_preview_diagnostics().ok()
    }

    #[cfg(feature = "validation")]
    pub(crate) fn realtime_timing(
        &self,
    ) -> Option<super::headless_realtime_playback::HeadlessRealtimeCoordinatorTiming> {
        self.realtime.as_ref()?.realtime_timing()
    }

    #[cfg(feature = "validation")]
    pub(crate) fn gpu_adapter_info(
        &self,
    ) -> Result<&super::headless_viewer_gpu::HeadlessViewerGpuAdapterInfo, EnduranceCampaignError>
    {
        self.realtime
            .as_ref()
            .ok_or_else(|| EnduranceCampaignError::Runtime("Headless owner is missing".to_owned()))?
            .gpu()
            .map(|gpu| gpu.adapter_info())
            .map_err(|error| EnduranceCampaignError::Runtime(error.to_string()))
    }

    /// Capture internally atomic owner gauges without pausing active realtime work.
    ///
    /// The returned domains share the caller's bounded observation envelope;
    /// they do not claim a cross-domain global linearization instant.
    pub fn capture_facts(
        &self,
        app: &AppState,
    ) -> Result<EnduranceCaptureFacts, EnduranceCampaignError> {
        let realtime = self.realtime.as_ref().ok_or_else(|| {
            EnduranceCampaignError::Runtime(
                "Headless realtime execution session is missing".to_owned(),
            )
        })?;
        let snapshot = realtime
            .endurance_owner_snapshot(app)
            .map_err(|error| EnduranceCampaignError::Runtime(error.to_string()))?;
        Ok(EnduranceCaptureFacts::from_headless_owner_snapshot(
            snapshot,
        ))
    }

    /// Capture the selected realtime-phase owner projection without exposing raw owners.
    pub fn runtime_snapshot(
        &self,
        app: &AppState,
        phase_kind: EndurancePhaseKind,
    ) -> Result<EnduranceRuntimeSnapshot, EnduranceCampaignError> {
        let reference_output = match phase_kind {
            EndurancePhaseKind::ContinuousExport => {
                return Err(EnduranceCampaignError::Runtime(
                    "continuous Export phases do not own Headless realtime execution".to_owned(),
                ));
            }
            EndurancePhaseKind::PlaybackReference | EndurancePhaseKind::ConcurrentRecovery => {
                app.reference_output_diagnostics().cloned().ok_or_else(|| {
                    EnduranceCampaignError::Runtime(
                        "required Reference Output owner is missing".to_owned(),
                    )
                })?
            }
        };
        Ok(EnduranceRuntimeSnapshot {
            phase_kind,
            playback: app.playback_evidence_report(),
            reference_output,
            export: app.export_endurance_snapshot(0),
            capture_facts: self.capture_facts(app)?,
        })
    }

    /// Stop Preview and the App State's actual Audio owner, then retire GPU.
    pub fn shutdown_and_wait(
        self,
        app: AppState,
        gpu_timeout: Duration,
    ) -> Result<EnduranceExecutionOwnerClosure, EnduranceCampaignError> {
        let deadline = Instant::now().checked_add(gpu_timeout).unwrap_or_else(Instant::now);
        self.shutdown_until(app, deadline)
    }

    /// Consume all realtime/App owners against one caller-owned absolute deadline.
    pub(crate) fn shutdown_until(
        mut self,
        mut app: AppState,
        deadline: Instant,
    ) -> Result<EnduranceExecutionOwnerClosure, EnduranceCampaignError> {
        let transport_shutdown_failed = app.is_playing() && app.pause().is_err();
        let Some(realtime) = self.realtime.take() else {
            self.waveform.begin_shutdown();
            app.begin_endurance_shutdown();
            let waveform = self.waveform.shutdown_until(deadline);
            let app = app.shutdown_for_endurance(deadline);
            let (app_background, terminal_projection_failure) =
                match app.background_terminal_snapshot() {
                    Ok(snapshot) => (Some(snapshot), None),
                    Err(error) => (
                        None,
                        Some(format!("capture App background terminal snapshot: {error}")),
                    ),
                };
            let preview = PreviewRuntimeShutdownEvidence {
                schema_version: 4,
                unverified_async_reaps: 1,
                ..PreviewRuntimeShutdownEvidence::default()
            };
            let gpu = EnduranceGpuShutdownEvidence {
                worker_shutdown: super::owned_worker_lifecycle::OwnedWorkerShutdown::NotStarted,
                wake_callbacks: Default::default(),
                native_completion_wake_captures_pending: None,
                native_completion_wake_registrations: None,
                native_wake_failures: 0,
                wake_registration_rejections: 0,
                worker_started: false,
                worker_terminated: false,
                worker_panicked: false,
                timed_out: false,
                retirement_requested: false,
                retirement_handoff_accepted: false,
                retirement_completed: false,
                renderer_retirement: None,
                generation_terminal_kind: None,
            };
            let terminal_owner_snapshot = HeadlessEnduranceOwnerSnapshot::failed_capture()
                .fail_closed_after_shutdown(HeadlessEnduranceShutdownProjection {
                    playback_owner_consumed: true,
                    preview_closed: false,
                    audio_closed: app.audio.all_workers_terminated(),
                    app_residual_owners_closed: app.all_residual_owner_resources_released(),
                    app_background,
                    gpu_closed: false,
                    gpu_device_losses: 0,
                    gpu_fatal_errors: 1,
                    transport_shutdown_failed,
                });
            return Ok(EnduranceExecutionOwnerClosure {
                preview,
                app,
                waveform,
                gpu,
                gpu_preview_dependency_barrier: None,
                owner_snapshot_failure: Some(
                    "Headless realtime execution session was missing during consuming shutdown"
                        .to_owned(),
                ),
                terminal_projection_failure,
                terminal_owner_snapshot,
            });
        };
        let mut shutdown_owners = realtime.into_shutdown_owners();
        let (owner_snapshot, owner_snapshot_failure) =
            match capture_headless_endurance_owner_snapshot(
                shutdown_owners.preview(),
                shutdown_owners.gpu(),
                &app,
            ) {
                Ok(snapshot) => (snapshot, None),
                Err(error) => (
                    HeadlessEnduranceOwnerSnapshot::failed_capture(),
                    Some(error.to_string()),
                ),
            };
        shutdown_owners.begin_shutdown();
        self.waveform.begin_shutdown();
        app.begin_endurance_shutdown();
        let shutdown = shutdown_owners.shutdown_until(deadline);
        let preview = shutdown.preview;
        let gpu = shutdown.gpu;
        let gpu_preview_dependency_barrier = shutdown.gpu_preview_dependency_barrier;
        let waveform = self.waveform.shutdown_until(deadline);
        let app = app.shutdown_for_endurance(deadline);
        let (app_background, background_projection_failure) =
            match app.background_terminal_snapshot() {
                Ok(snapshot) => (Some(snapshot), None),
                Err(error) => (
                    None,
                    Some(format!("capture App background terminal snapshot: {error}")),
                ),
            };
        let (terminal_owner_snapshot, terminal_projection_failure) =
            retain_terminal_owner_projection(
                owner_snapshot,
                HeadlessEnduranceShutdownProjection {
                    playback_owner_consumed: true,
                    preview_closed: preview.all_workers_terminated(),
                    audio_closed: app.audio.all_workers_terminated(),
                    app_residual_owners_closed: app.all_residual_owner_resources_released()
                        && waveform.all_resources_released(),
                    app_background,
                    gpu_closed: gpu.qualifies_normal_runtime(),
                    gpu_device_losses: gpu.device_loss_count(),
                    gpu_fatal_errors: gpu.fatal_error_count(),
                    transport_shutdown_failed,
                },
                background_projection_failure,
            );
        Ok(EnduranceExecutionOwnerClosure {
            preview,
            app,
            waveform,
            gpu,
            gpu_preview_dependency_barrier: Some(gpu_preview_dependency_barrier),
            owner_snapshot_failure,
            terminal_projection_failure,
            terminal_owner_snapshot,
        })
    }
}

fn cache_pressure_decision_sha256(
    decision: &super::execution_resource_coordination::ExecutionResourceDecisionSnapshot,
) -> Result<String, EnduranceCampaignError> {
    let frame_store = decision.preview.frame_store;
    let mut hasher = Sha256::new();
    hasher.update(b"mondrian.endurance.cache-pressure-decision.v1\0");
    hasher.update(decision.schema_version.to_le_bytes());
    hasher.update(decision.revision.to_le_bytes());
    hasher.update([match decision.pressure {
        ExecutionResourcePressure::Nominal => 0,
        ExecutionResourcePressure::Elevated => 1,
        ExecutionResourcePressure::Critical => 2,
    }]);
    hasher.update([match decision.pressure_source {
        ExecutionResourcePressureSource::Baseline => 0,
        ExecutionResourcePressureSource::Manual => 1,
        ExecutionResourcePressureSource::NativeMemory => 2,
    }]);
    hasher.update([match decision.preview.trim {
        ResourceTrimRequest::None => 0,
        ResourceTrimRequest::Speculative => 1,
        ResourceTrimRequest::Aggressive => 2,
    }]);
    for value in [
        frame_store.media_entry_capacity,
        frame_store.media_byte_budget,
        frame_store.media_resource_unit_budget,
        frame_store.current_media_working_set_entry_limit,
        frame_store.current_media_working_set_byte_limit,
        frame_store.current_media_working_set_resource_unit_limit,
        frame_store.viewer_entry_capacity,
        frame_store.viewer_byte_budget,
        frame_store.failure_entry_capacity,
    ] {
        hasher.update(
            u64::try_from(value)
                .map_err(|_| {
                    EnduranceCampaignError::Runtime(
                        "cache-pressure decision field exceeded u64".to_owned(),
                    )
                })?
                .to_le_bytes(),
        );
    }
    hasher.update([u8::from(decision.preview.viewer_gpu.clear_idle)]);
    Ok(hasher.finalize().iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Process-monotonic campaign clock. UTC is never duration authority.
pub trait EnduranceCampaignClock: Send + Sync {
    /// Microseconds elapsed since the campaign process established its origin.
    fn elapsed_us(&self) -> u64;
}

/// Production clock backed by one process-local `Instant` origin.
#[derive(Debug)]
pub struct SystemEnduranceCampaignClock {
    origin: Instant,
}

impl SystemEnduranceCampaignClock {
    /// Establish one campaign origin before the first phase starts.
    pub fn new() -> Self {
        Self { origin: Instant::now() }
    }
}

impl Default for SystemEnduranceCampaignClock {
    fn default() -> Self {
        Self::new()
    }
}

impl EnduranceCampaignClock for SystemEnduranceCampaignClock {
    fn elapsed_us(&self) -> u64 {
        self.origin.elapsed().as_micros().min(u128::from(u64::MAX)) as u64
    }
}

/// One typed semantic event emitted by the actual product workload.
pub(crate) use mondrian_platform::EnduranceAncillaryExportArtifact;

/// One typed semantic event emitted by the actual product workload.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub enum EnduranceCampaignEvent {
    /// Independent re-open/content verification of a published Export artifact.
    ExportArtifactVerified(VerifiedExportArtifactEvent),
    /// One exact operation in a controlled recovery cycle.
    RecoveryStepCompleted(VerifiedRecoveryStepEvent),
}

/// Sealed App projection of one independently verified Export artifact.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct VerifiedExportArtifactEvent {
    #[serde(skip_serializing_if = "Option::is_none")]
    ancillary: Option<EnduranceAncillaryExportArtifact>,
    completed_at_us: u64,
    artifact_id: String,
    artifact_sha256: String,
    validator_id: String,
    validation_report_sha256: String,
}

/// Sealed projection of one owner-derived, independently replayable receipt.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct VerifiedRecoveryStepEvent {
    completed_at_us: u64,
    cycle_index: u32,
    step: EnduranceRecoveryStep,
    operation_receipt_json: String,
    operation_receipt_sha256: String,
    window_run_receipt_json: Option<String>,
    window_run_receipt_sha256: Option<String>,
}

impl EnduranceCampaignEvent {
    pub(crate) fn with_ancillary_export_artifact(
        mut self,
        receipt: EnduranceAncillaryExportArtifact,
    ) -> Self {
        if let Self::ExportArtifactVerified(event) = &mut self {
            event.ancillary = Some(receipt);
        }
        self
    }
    /// Construct an Export event only from a completed independent verifier receipt.
    pub fn export_artifact_verified(
        completed_at_us: u64,
        receipt: &mondrian_export::IndependentExportArtifactReceipt,
    ) -> Self {
        Self::ExportArtifactVerified(VerifiedExportArtifactEvent {
            ancillary: None,
            completed_at_us,
            artifact_id: receipt.report().artifact_id.clone(),
            artifact_sha256: receipt.report().artifact_sha256.clone(),
            validator_id: receipt.report().validator_id.to_owned(),
            validation_report_sha256: receipt.validation_report_sha256().to_owned(),
        })
    }

    /// Construct a recovery event only from a sealed owner receipt.
    pub fn recovery_step_completed(
        completed_at_us: u64,
        receipt: &EnduranceRecoveryOperationReceipt,
    ) -> Self {
        Self::RecoveryStepCompleted(VerifiedRecoveryStepEvent {
            completed_at_us,
            cycle_index: receipt.cycle_index(),
            step: receipt.step(),
            operation_receipt_json: receipt.canonical_json().to_owned(),
            operation_receipt_sha256: receipt.sha256().to_owned(),
            window_run_receipt_json: None,
            window_run_receipt_sha256: None,
        })
    }

    /// Construct a Window recovery event without discarding its outer closure receipt.
    pub fn window_recovery_step_completed(
        completed_at_us: u64,
        receipt: &EnduranceRecoveryOperationReceipt,
        window_run_receipt_json: String,
        window_run_receipt_sha256: String,
    ) -> Self {
        Self::RecoveryStepCompleted(VerifiedRecoveryStepEvent {
            completed_at_us,
            cycle_index: receipt.cycle_index(),
            step: receipt.step(),
            operation_receipt_json: receipt.canonical_json().to_owned(),
            operation_receipt_sha256: receipt.sha256().to_owned(),
            window_run_receipt_json: Some(window_run_receipt_json),
            window_run_receipt_sha256: Some(window_run_receipt_sha256),
        })
    }

    #[cfg(test)]
    pub(super) fn test_export_artifact_verified(
        completed_at_us: u64,
        artifact_id: impl Into<String>,
        artifact_sha256: impl Into<String>,
        validator_id: impl Into<String>,
        validation_report_sha256: impl Into<String>,
    ) -> Self {
        Self::ExportArtifactVerified(VerifiedExportArtifactEvent {
            ancillary: None,
            completed_at_us,
            artifact_id: artifact_id.into(),
            artifact_sha256: artifact_sha256.into(),
            validator_id: validator_id.into(),
            validation_report_sha256: validation_report_sha256.into(),
        })
    }

    #[cfg(test)]
    pub(super) fn test_recovery_receipt(&self) -> Option<(u32, EnduranceRecoveryStep, &str, &str)> {
        let Self::RecoveryStepCompleted(event) = self else {
            return None;
        };
        Some((
            event.cycle_index,
            event.step,
            &event.operation_receipt_json,
            &event.operation_receipt_sha256,
        ))
    }
}

/// Coordinator-bound projection of product-owned diagnostics at one cadence.
///
/// Each domain snapshot is internally consistent. The surrounding sample's
/// start/completion interval is the cross-domain capture envelope; independent
/// execution threads do not claim one global linearization instant.
#[derive(Debug, Clone)]
pub struct EnduranceRuntimeSnapshot {
    /// Phase provenance sealed by the concrete owner adapter.
    phase_kind: EndurancePhaseKind,
    /// Playback-owned evidence.
    playback: PlaybackEvidenceReport,
    /// Reference Output-owned diagnostics.
    reference_output: ReferenceOutputDiagnostics,
    /// Export-owned bounded diagnostics. The coordinator stamps publication time.
    export: ExportEnduranceSnapshot,
    /// Remaining App/runtime facts derived by the concrete product coordinator.
    capture_facts: EnduranceCaptureFacts,
}

impl EnduranceRuntimeSnapshot {
    /// Seal an Export-only phase without inventing realtime execution owners.
    pub fn continuous_export(
        playback: PlaybackEvidenceReport,
        reference_output: ReferenceOutputDiagnostics,
        export: ExportEnduranceSnapshot,
    ) -> Self {
        Self {
            phase_kind: EndurancePhaseKind::ContinuousExport,
            playback,
            reference_output,
            export,
            capture_facts: EnduranceCaptureFacts::for_continuous_export(),
        }
    }

    /// Replace live diagnostics with facts captured by the consuming terminal
    /// owners while preserving the phase identity and playback evidence.
    #[cfg(feature = "validation")]
    pub(crate) fn terminalize(
        mut self,
        reference_output: ReferenceOutputDiagnostics,
        export: ExportEnduranceSnapshot,
        capture_facts: EnduranceCaptureFacts,
    ) -> Self {
        self.reference_output = reference_output;
        self.export = export;
        self.capture_facts = capture_facts;
        self
    }

    #[cfg(feature = "validation")]
    pub(crate) fn with_capture_facts(mut self, capture_facts: EnduranceCaptureFacts) -> Self {
        self.capture_facts = capture_facts;
        self
    }
}

/// Typed terminal closure for the currently evidenced software and Export owners.
///
/// Reference Output contributes its final accounting snapshot separately. A
/// consuming vendor thread/device shutdown receipt remains a qualification
/// follow-on and is not implied by this projection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct EnduranceRuntimeClosure {
    /// Completed or failed; `NotRun` is only legal at admission.
    pub status: EndurancePhaseTerminalStatus,
    /// Whether Playback/Preview/Audio/GPU workers synchronously returned.
    pub playback_workers_terminated: bool,
    /// Supervised descendants still owned after shutdown.
    pub supervised_child_processes_remaining: u32,
    /// Export's consuming worker-shutdown receipt.
    pub export: ExportQueueShutdownEvidence,
}

impl EnduranceRuntimeClosure {
    fn proves_consuming_cleanup(self) -> bool {
        self.status != EndurancePhaseTerminalStatus::NotRun
            && self.playback_workers_terminated
            && self.supervised_child_processes_remaining == 0
            && self.export.all_resources_released()
    }

    fn incomplete_cleanup_error(self) -> EnduranceCampaignError {
        EnduranceCampaignError::IncompletePhaseCleanup {
            status: self.status,
            playback_workers_terminated: self.playback_workers_terminated,
            supervised_child_processes_remaining: self.supervised_child_processes_remaining,
            export: self.export,
        }
    }
}

/// Raw receipts for the exact owner inventory consumed by a product phase.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub enum EnduranceTerminalOwners {
    /// Exact partial-start inventory; no successful-session snapshot is fabricated.
    Startup(Box<EnduranceStartupOwnerClosure>),
    /// Actual complete Headless, Waveform and App consuming shutdown receipts.
    Realtime(Box<EnduranceExecutionOwnerClosure>),
    /// Actual App shutdown where no execution group was installed.
    AppOnly(Box<AppEnduranceShutdownEvidence>),
}

impl EnduranceTerminalOwners {
    /// Borrow the one App receipt without copying or reinterpreting its inventory.
    pub fn app(&self) -> &AppEnduranceShutdownEvidence {
        match self {
            Self::Startup(owners) => &owners.app,
            Self::Realtime(owners) => &owners.app,
            Self::AppOnly(app) => app,
        }
    }
}

/// Owner-free evidence from one consumed phase, independent of snapshot authority.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct EndurancePhaseTerminalEvidence {
    /// Phase whose owners actually produced these receipts.
    pub phase_kind: EndurancePhaseKind,
    /// Coordinator's lightweight terminal projection, not a replacement for owners.
    pub closure: EnduranceRuntimeClosure,
    /// Complete raw receipts retained without live workers or device handles.
    pub owners: EnduranceTerminalOwners,
    /// Capacity-one independent artifact verifier consumed before the App queue.
    pub export_verifier: Option<super::endurance_export::FrozenExportVerifierShutdownReceipt>,
    /// BMX namespace consumed only after the phase Export queue and every child closed.
    pub bmx_runtime: Option<mondrian_media::ApprovedProviderRuntimeCleanupReceipt>,
    /// Every latched shutdown/projection failure, not only the aggregate status.
    pub failures: Vec<String>,
}

/// Product-owned execution surface consumed by the serial supervisor.
pub trait EnduranceCampaignRuntime {
    /// Immutable ANC inventory captured after this phase's actual owners closed.
    fn phase_ancillary_evidence(
        &self,
    ) -> Option<mondrian_platform::EnduranceAncillaryPhaseEvidence> {
        None
    }
    /// Immutable raw phase closure history already durably published by the owner.
    fn phase_owner_history(&self) -> Vec<mondrian_platform::EndurancePhaseOwnerReceipt> {
        Vec::new()
    }
    /// Start the next phase's preparation before loading its workload or capture.
    ///
    /// Forget prior-phase error attachments without granting owner admission or
    /// repairing a missing terminal snapshot. Current-phase publication failures
    /// retain their receipt until this boundary is reached.
    fn begin_phase_preparation(&mut self) {}

    /// Bind the exact validated plan before any phase owner can be created.
    fn bind_machine_plan(
        &mut self,
        machine_plan: PreparedCommercialEnduranceMachinePlan,
    ) -> Result<(), EnduranceCampaignError>;

    /// Admit and start one exact checked-in workload.
    ///
    /// An error may follow partial owner creation. The supervisor will invoke
    /// `shutdown_phase` exactly once, so implementations must retain enough
    /// state to make that call consuming and idempotent for the failed start.
    fn begin_phase(
        &mut self,
        requirement: &EndurancePhaseRequirement,
        workload: &PreparedEnduranceWorkload,
        phase_started_at_run_us: u64,
    ) -> Result<EndurancePhaseAdmission, EnduranceCampaignError>;

    /// Activate measured work once after every cold owner is ready. Implementors
    /// must bind events, recoveries and new Export admission to this same origin.
    fn begin_measurement(
        &mut self,
        _requirement: &EndurancePhaseRequirement,
        _measurement_started_at_run_us: u64,
    ) -> Result<mondrian_platform::EndurancePhaseMeasurementTiming, EnduranceCampaignError> {
        Err(EnduranceCampaignError::Runtime(
            "runtime has no measurement activation authority".to_owned(),
        ))
    }

    /// Pump real product work until the absolute campaign deadline is reached.
    fn pump_until(
        &mut self,
        deadline_run_us: u64,
    ) -> Result<Vec<EnduranceCampaignEvent>, EnduranceCampaignError>;

    /// Snapshot all product owners inside one coordinator-bounded envelope.
    /// Snapshot adapters may refresh bounded diagnostic caches, but must not
    /// schedule, pump, or poll phase work through this call.
    fn snapshot(&mut self) -> Result<EnduranceRuntimeSnapshot, EnduranceCampaignError>;

    /// Stop work and synchronously return the currently evidenced software and
    /// Export workers/resources.
    ///
    /// Once called, this operation is consuming even if it returns an error;
    /// the implementation must still exhaust its in-scope cleanup path.
    /// Reference Output vendor-thread/device consumption is not yet represented
    /// by `EnduranceRuntimeClosure`.
    fn shutdown_phase(
        &mut self,
    ) -> Result<(EnduranceRuntimeClosure, Vec<EnduranceCampaignEvent>), EnduranceCampaignError>;

    /// Consume the run-level Surface/EventLoop owner after every phase owner.
    fn shutdown_run_owner(
        &mut self,
    ) -> Result<EnduranceRunOwnerClosureEvidence, EnduranceCampaignError> {
        Ok(EnduranceRunOwnerClosureEvidence::not_applicable())
    }
}

/// Immutable inputs for one complete serial campaign.
#[derive(Debug, Clone)]
pub(crate) struct EnduranceCampaignRequest {
    /// Compiled qualification profile.
    pub profile: EnduranceQualificationProfile,
    /// Exact release and machine identity.
    pub identity: EnduranceRunIdentity,
    /// Exact bounded machine-local fixture/device/execution plan admitted with the request.
    pub machine_plan: PreparedCommercialEnduranceMachinePlan,
    /// Pre-issued capture authority manifest.
    pub capture_authority_manifest_path: PathBuf,
    /// Externally approved SHA-256 of the exact capture-authority bytes.
    pub capture_authority_sha256: String,
    /// Create-only evidence directory.
    pub evidence_directory: PathBuf,
    /// Create-only final run manifest path.
    pub output_manifest_path: PathBuf,
    /// Exact raw workload contract path for every profile phase.
    pub workload_contracts: BTreeMap<String, PathBuf>,
}

/// Execute one serial campaign through the provided real product runtime.
pub(crate) fn run_endurance_campaign<R, P, C>(
    request: EnduranceCampaignRequest,
    runtime: &mut R,
    process_memory: &P,
    clock: &C,
) -> Result<EnduranceRunManifest, EnduranceCampaignError>
where
    R: EnduranceCampaignRuntime,
    P: ProcessMemoryProbe,
    C: EnduranceCampaignClock,
{
    validate_workload_map(&request.profile, &request.workload_contracts)?;
    if request.machine_plan.sha256() != request.identity.machine_plan_sha256 {
        return Err(EnduranceCampaignError::MachinePlanIdentityMismatch);
    }
    runtime.bind_machine_plan(request.machine_plan)?;
    let profile = request.profile.clone();
    let mut capture = EnduranceRunCapture::new(
        request.profile,
        request.identity,
        &request.capture_authority_manifest_path,
        &request.capture_authority_sha256,
    )?;

    for requirement in &profile.phases {
        runtime.begin_phase_preparation();
        let workload_path = request
            .workload_contracts
            .get(&requirement.phase_id)
            .ok_or_else(|| EnduranceCampaignError::MissingWorkload(requirement.phase_id.clone()))?;
        let workload = PreparedEnduranceWorkload::load(requirement, workload_path)?;
        let started_at_run_us = clock.elapsed_us();
        let mut phase = capture.begin_phase(
            &requirement.phase_id,
            started_at_run_us,
            &request.evidence_directory,
            workload_path,
        )?;
        let admission = match runtime.begin_phase(requirement, &workload, started_at_run_us) {
            Ok(admission) => admission,
            Err(primary @ EnduranceCampaignError::PreStartRuntime(_)) => return Err(primary),
            Err(primary) => return Err(cleanup_started_phase(runtime, primary)),
        };
        match admission {
            EndurancePhaseAdmission::NotRun(_) => {
                capture.commit_phase(phase.finish_not_run()?)?;
            }
            EndurancePhaseAdmission::Started => {
                let timing = runtime
                    .begin_measurement(requirement, clock.elapsed_us())
                    .map_err(|error| cleanup_started_phase(runtime, error))?;
                phase
                    .begin_measurement(timing)
                    .map_err(|error| cleanup_started_phase(runtime, error.into()))?;
                let manifest = execute_started_phase(
                    requirement,
                    timing.measurement_started_at_run_us,
                    phase,
                    runtime,
                    process_memory,
                    clock,
                    profile.sample_interval_us,
                )?;
                capture.commit_phase(manifest)?;
            }
        }
    }
    let owner_closure = runtime.shutdown_run_owner()?;
    capture
        .seal_manifest_with_owner_history(
            &request.output_manifest_path,
            owner_closure,
            runtime.phase_owner_history(),
        )
        .map_err(Into::into)
}

#[allow(clippy::too_many_arguments)]
fn execute_started_phase<R, P, C>(
    requirement: &EndurancePhaseRequirement,
    started_at_run_us: u64,
    phase: EndurancePhaseCapture,
    runtime: &mut R,
    process_memory: &P,
    clock: &C,
    sample_interval_us: u64,
) -> Result<mondrian_platform::EndurancePhaseManifest, EnduranceCampaignError>
where
    R: EnduranceCampaignRuntime,
    P: ProcessMemoryProbe,
    C: EnduranceCampaignClock,
{
    std::thread::scope(|scope| {
        let (request_sender, request_receiver) = mpsc::channel();
        let (result_sender, result_receiver) = mpsc::channel();
        let worker = match std::thread::Builder::new()
            .name("endurance-process-memory".to_owned())
            .spawn_scoped(scope, move || {
                while request_receiver.recv().is_ok() {
                    let memory =
                        process_memory.process_memory(ProcessMemoryScope::ProductProcessTree);
                    let completed_at_run_us = clock.elapsed_us();
                    if result_sender
                        .send(CompletedProcessMemorySample { memory, completed_at_run_us })
                        .is_err()
                    {
                        break;
                    }
                }
            }) {
            Ok(worker) => worker,
            Err(error) => {
                return Err(cleanup_started_phase(
                    runtime,
                    EnduranceCampaignError::Runtime(format!(
                        "start process-memory sampler worker: {error}"
                    )),
                ));
            }
        };
        let sampler = PhaseProcessMemorySampler { request_sender, result_receiver };
        let result = execute_started_phase_with_sampler(
            requirement,
            started_at_run_us,
            phase,
            runtime,
            &sampler,
            clock,
            sample_interval_us,
        );
        drop(sampler);
        match (result, worker.join()) {
            (Err(error), _) => Err(error),
            (Ok(result), Ok(())) => Ok(result),
            (Ok(_), Err(_)) => Err(EnduranceCampaignError::Runtime(
                "process-memory sampler worker panicked".to_owned(),
            )),
        }
    })
}

#[allow(clippy::too_many_arguments)]
fn execute_started_phase_with_sampler<R, C>(
    requirement: &EndurancePhaseRequirement,
    started_at_run_us: u64,
    mut phase: EndurancePhaseCapture,
    runtime: &mut R,
    sampler: &PhaseProcessMemorySampler,
    clock: &C,
    sample_interval_us: u64,
) -> Result<mondrian_platform::EndurancePhaseManifest, EnduranceCampaignError>
where
    R: EnduranceCampaignRuntime,
    C: EnduranceCampaignClock,
{
    let running = (|| {
        let mut sequence = 0_u64;
        let mut scheduled_at_us = 0_u64;
        while scheduled_at_us < requirement.minimum_duration_us {
            pump_and_record(runtime, &mut phase, started_at_run_us, scheduled_at_us)?;
            capture_one_sample(
                runtime,
                &mut phase,
                sampler,
                clock,
                requirement.kind,
                started_at_run_us,
                sequence,
                scheduled_at_us,
                true,
            )?;
            sequence = sequence.checked_add(1).ok_or(EnduranceCampaignError::TimeOverflow)?;
            scheduled_at_us = scheduled_at_us
                .checked_add(sample_interval_us)
                .ok_or(EnduranceCampaignError::TimeOverflow)?;
        }

        let final_scheduled_at_us = requirement.minimum_duration_us;
        pump_and_record(
            runtime,
            &mut phase,
            started_at_run_us,
            final_scheduled_at_us,
        )?;
        Ok::<_, EnduranceCampaignError>((sequence, final_scheduled_at_us))
    })();
    let (sequence, final_scheduled_at_us) = match running {
        Ok(boundary) => boundary,
        Err(primary) => {
            return Err(cleanup_started_phase(runtime, primary));
        }
    };
    let (closure, events) = runtime.shutdown_phase()?;
    if closure.status == EndurancePhaseTerminalStatus::NotRun {
        return Err(EnduranceCampaignError::InvalidTerminalStatus);
    }
    if !closure.proves_consuming_cleanup() {
        return Err(closure.incomplete_cleanup_error());
    }
    record_events(&mut phase, events)?;
    phase.bind_ancillary_evidence(runtime.phase_ancillary_evidence())?;
    let final_snapshot = capture_one_sample(
        runtime,
        &mut phase,
        sampler,
        clock,
        requirement.kind,
        started_at_run_us,
        sequence,
        final_scheduled_at_us,
        false,
    )?;
    let completed_at_run_us = started_at_run_us
        .checked_add(final_snapshot.completed_at_us)
        .ok_or(EnduranceCampaignError::TimeOverflow)?;
    phase
        .finish(
            completed_at_run_us,
            closure.status,
            closure.playback_workers_terminated,
            closure.supervised_child_processes_remaining,
            &final_snapshot.reference_output,
            closure.export,
        )
        .map_err(Into::into)
}

struct CompletedProcessMemorySample {
    memory: mondrian_platform::ProcessMemoryProbeResult,
    completed_at_run_us: u64,
}

const MEMORY_WAIT_PUMP_QUANTUM_US: u64 = 2_000;

struct PhaseProcessMemorySampler {
    request_sender: mpsc::Sender<()>,
    result_receiver: mpsc::Receiver<CompletedProcessMemorySample>,
}

impl PhaseProcessMemorySampler {
    fn capture<R, C>(
        &self,
        runtime: &mut R,
        phase: &mut EndurancePhaseCapture,
        clock: &C,
        continue_realtime_pump: bool,
    ) -> Result<CompletedProcessMemorySample, EnduranceCampaignError>
    where
        R: EnduranceCampaignRuntime,
        C: EnduranceCampaignClock,
    {
        self.request_sender.send(()).map_err(|_| {
            EnduranceCampaignError::Runtime(
                "process-memory sampler worker stopped before accepting a sample".to_owned(),
            )
        })?;
        loop {
            match self.result_receiver.try_recv() {
                Ok(sample) => return Ok(sample),
                Err(mpsc::TryRecvError::Disconnected) => {
                    return Err(EnduranceCampaignError::Runtime(
                        "process-memory sampler worker stopped before completing a sample"
                            .to_owned(),
                    ));
                }
                Err(mpsc::TryRecvError::Empty) if continue_realtime_pump => {
                    let deadline_run_us = clock
                        .elapsed_us()
                        .checked_add(MEMORY_WAIT_PUMP_QUANTUM_US)
                        .ok_or(EnduranceCampaignError::TimeOverflow)?;
                    record_events(phase, runtime.pump_until(deadline_run_us)?)?;
                    std::thread::yield_now();
                }
                Err(mpsc::TryRecvError::Empty) => {
                    return self.result_receiver.recv().map_err(|_| {
                        EnduranceCampaignError::Runtime(
                            "process-memory sampler worker stopped before completing the terminal sample"
                                .to_owned(),
                        )
                    });
                }
            }
        }
    }
}

pub(super) fn cleanup_started_phase<R: EnduranceCampaignRuntime>(
    runtime: &mut R,
    primary: EnduranceCampaignError,
) -> EnduranceCampaignError {
    match runtime.shutdown_phase() {
        Ok((closure, _)) if closure.proves_consuming_cleanup() => primary,
        Ok((closure, _)) => EnduranceCampaignError::StartedPhaseCleanup {
            primary: Box::new(primary),
            cleanup: Box::new(closure.incomplete_cleanup_error()),
        },
        Err(cleanup) => EnduranceCampaignError::StartedPhaseCleanup {
            primary: Box::new(primary),
            cleanup: Box::new(cleanup),
        },
    }
}

fn pump_and_record<R: EnduranceCampaignRuntime>(
    runtime: &mut R,
    phase: &mut EndurancePhaseCapture,
    started_at_run_us: u64,
    scheduled_at_us: u64,
) -> Result<(), EnduranceCampaignError> {
    // Sample zero is the ready-owner baseline, not a zero-budget work residency.
    if scheduled_at_us == 0 {
        return Ok(());
    }
    let deadline = started_at_run_us
        .checked_add(scheduled_at_us)
        .ok_or(EnduranceCampaignError::TimeOverflow)?;
    record_events(phase, runtime.pump_until(deadline)?)
}

fn record_events(
    phase: &mut EndurancePhaseCapture,
    events: Vec<EnduranceCampaignEvent>,
) -> Result<(), EnduranceCampaignError> {
    for event in events {
        match event {
            EnduranceCampaignEvent::ExportArtifactVerified(VerifiedExportArtifactEvent {
                ancillary,
                completed_at_us,
                artifact_id,
                artifact_sha256,
                validator_id,
                validation_report_sha256,
            }) => {
                phase.record_ancillary_export_artifact(&artifact_id, ancillary)?;
                phase.record_export_artifact_verified(
                    completed_at_us,
                    &artifact_id,
                    &artifact_sha256,
                    &validator_id,
                    &validation_report_sha256,
                )?;
            }
            EnduranceCampaignEvent::RecoveryStepCompleted(event) => phase
                .record_recovery_step_completed(
                    event.completed_at_us,
                    event.cycle_index,
                    event.step,
                    &event.operation_receipt_json,
                    &event.operation_receipt_sha256,
                    event.window_run_receipt_json.as_deref(),
                    event.window_run_receipt_sha256.as_deref(),
                )?,
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn capture_one_sample<R, C>(
    runtime: &mut R,
    phase: &mut EndurancePhaseCapture,
    sampler: &PhaseProcessMemorySampler,
    clock: &C,
    expected_phase_kind: EndurancePhaseKind,
    started_at_run_us: u64,
    sequence: u64,
    scheduled_at_us: u64,
    continue_realtime_pump: bool,
) -> Result<FinalSnapshot, EnduranceCampaignError>
where
    R: EnduranceCampaignRuntime,
    C: EnduranceCampaignClock,
{
    let started_at_us = clock
        .elapsed_us()
        .checked_sub(started_at_run_us)
        .ok_or(EnduranceCampaignError::TimeRegression)?;
    let mut snapshot = runtime.snapshot()?;
    if snapshot.phase_kind != expected_phase_kind {
        return Err(EnduranceCampaignError::SnapshotPhaseMismatch {
            expected: expected_phase_kind,
            actual: snapshot.phase_kind,
        });
    }
    let completed = sampler.capture(runtime, phase, clock, continue_realtime_pump)?;
    let completed_at_us = completed
        .completed_at_run_us
        .checked_sub(started_at_run_us)
        .ok_or(EnduranceCampaignError::TimeRegression)?;
    snapshot.export.observed_at_us = completed_at_us;
    snapshot.capture_facts.stamp_observed_at_us(completed_at_us);
    phase.capture_and_push(
        EnduranceSampleTiming {
            sequence,
            scheduled_at_us,
            started_at_us,
            completed_at_us,
        },
        &completed.memory,
        &snapshot.playback,
        &snapshot.reference_output,
        snapshot.export,
        snapshot.capture_facts,
    )?;
    Ok(FinalSnapshot {
        completed_at_us,
        reference_output: snapshot.reference_output,
    })
}

struct FinalSnapshot {
    completed_at_us: u64,
    reference_output: ReferenceOutputDiagnostics,
}

fn validate_workload_map(
    profile: &EnduranceQualificationProfile,
    workloads: &BTreeMap<String, PathBuf>,
) -> Result<(), EnduranceCampaignError> {
    if workloads.len() != profile.phases.len()
        || profile.phases.iter().any(|phase| !workloads.contains_key(&phase.phase_id))
    {
        return Err(EnduranceCampaignError::WorkloadClosure);
    }
    Ok(())
}

/// Stable consuming run-owner shutdown failure retained by campaign errors.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, serde::Serialize)]
#[error("endurance run owner shutdown failed: {diagnostic}")]
pub struct EnduranceRunOwnerShutdownFailure {
    diagnostic: String,
    closure: Option<Box<EnduranceRunOwnerClosureEvidence>>,
    ffmpeg_closure: Option<Box<mondrian_media::QualifiedFfmpegShutdownReceipt>>,
}

impl EnduranceRunOwnerShutdownFailure {
    /// Construct a driver-owned typed failure without discarding its diagnostic.
    pub fn new(diagnostic: impl Into<String>) -> Self {
        Self {
            diagnostic: diagnostic.into(),
            closure: None,
            ffmpeg_closure: None,
        }
    }

    /// Retain actual combined closure even when its leaf owners failed.
    pub fn with_closure(
        diagnostic: impl Into<String>,
        closure: EnduranceRunOwnerClosureEvidence,
    ) -> Self {
        Self {
            diagnostic: diagnostic.into(),
            closure: Some(Box::new(closure)),
            ffmpeg_closure: None,
        }
    }
    #[cfg(feature = "validation")]
    pub(crate) fn attach_ffmpeg_closure(
        &mut self,
        closure: mondrian_media::QualifiedFfmpegShutdownReceipt,
    ) {
        self.ffmpeg_closure = Some(Box::new(closure));
    }
    /// Raw combined receipt retained independently of the primary failure.
    pub fn closure(&self) -> Option<&EnduranceRunOwnerClosureEvidence> {
        self.closure.as_deref()
    }
    /// Exact capsule cleanup retained when the Surface itself failed to return evidence.
    pub fn ffmpeg_closure(&self) -> Option<&mondrian_media::QualifiedFfmpegShutdownReceipt> {
        self.ffmpeg_closure.as_deref()
    }

    /// Driver-provided failure diagnostic.
    pub fn diagnostic(&self) -> &str {
        &self.diagnostic
    }
}

/// Stable campaign coordination failure.
#[derive(Debug, Error)]
pub enum EnduranceCampaignError {
    /// Failed run was durably published with all phase and outer owner receipts.
    #[error("{primary}; complete failure report: {report_path}")]
    WithFailureReport {
        /// Original typed failure including its actual owner evidence.
        #[source]
        primary: Box<EnduranceCampaignError>,
        /// Create-only report published by the existing evidence seam.
        report_path: String,
    },
    /// Publication failure retains the original error and complete report bytes.
    #[error("{primary}; failure report publication failed: {publication}")]
    FailureReportPublication {
        /// Original typed failure including its actual owner evidence.
        #[source]
        primary: Box<EnduranceCampaignError>,
        /// Exact complete report that could not be published.
        canonical_report_json: String,
        /// Independent publication diagnostic.
        publication: String,
    },
    /// A failure still retains the exact run-level owner closure that preceded it.
    #[error("{primary}; run owner closure evidence retained")]
    WithRunOwnerClosureEvidence {
        /// Original campaign or publication failure.
        #[source]
        primary: Box<EnduranceCampaignError>,
        /// Actual outer closure completed before the failure returned.
        closure: EnduranceRunOwnerClosureEvidence,
    },
    /// The consuming run-owner close itself failed.
    #[error(transparent)]
    RunOwnerShutdown(EnduranceRunOwnerShutdownFailure),
    /// Both the original campaign failure and run-owner close failure are retained.
    #[error("endurance campaign failed ({primary}) and run owner shutdown failed ({shutdown})")]
    RunOwnerShutdownAfterFailure {
        /// Original campaign failure.
        primary: Box<EnduranceCampaignError>,
        /// Distinct run-owner close failure.
        shutdown: EnduranceRunOwnerShutdownFailure,
    },
    /// The public product return retains actual consuming evidence independently
    /// of whether the primary failure occurred before, during, or after cleanup.
    #[error("{primary}; terminal owner evidence retained")]
    WithTerminalEvidence {
        /// Original failure, including any distinct secondary cleanup failure.
        #[source]
        primary: Box<EnduranceCampaignError>,
        /// The current phase's complete owner-free terminal evidence.
        terminal: Box<EndurancePhaseTerminalEvidence>,
    },
    /// Evidence capture/publication failed closed.
    #[error(transparent)]
    Capture(#[from] EnduranceCaptureError),
    /// Concrete product runtime rejected or failed one operation.
    #[error("endurance product runtime failed: {0}")]
    Runtime(String),
    /// Read-only machine preflight failed before any phase owner was created.
    #[error("endurance product pre-start inspection failed: {0}")]
    PreStartRuntime(String),
    /// Bounded machine-plan JSON or its profile/workload binding was invalid.
    #[error(transparent)]
    MachinePlan(#[from] CommercialEnduranceMachinePlanError),
    /// Machine-plan file bytes differed from the externally sealed identity.
    #[error("commercial endurance machine plan differs from the sealed run identity")]
    MachinePlanIdentityMismatch,
    /// A phase workload path was absent.
    #[error("endurance workload is missing for phase '{0}'")]
    MissingWorkload(String),
    /// Workload path map had a missing or extra phase.
    #[error("endurance workload path map does not exactly close over the profile")]
    WorkloadClosure,
    /// Campaign monotonic arithmetic overflowed.
    #[error("endurance campaign monotonic time overflowed")]
    TimeOverflow,
    /// Campaign clock regressed relative to the phase origin.
    #[error("endurance campaign monotonic clock regressed")]
    TimeRegression,
    /// A started phase failed and its consuming cleanup also failed.
    #[error("started endurance phase failed ({primary}) and cleanup failed ({cleanup})")]
    StartedPhaseCleanup {
        /// Original execution or capture failure.
        primary: Box<EnduranceCampaignError>,
        /// Failure returned by the consuming shutdown path.
        cleanup: Box<EnduranceCampaignError>,
    },
    /// A nominally successful cleanup receipt still retained owned execution.
    #[error(
        "endurance phase cleanup was incomplete: status={status:?}, playback_workers_terminated={playback_workers_terminated}, supervised_children={supervised_child_processes_remaining}, export={export:?}"
    )]
    IncompletePhaseCleanup {
        /// Terminal status returned by the runtime.
        status: EndurancePhaseTerminalStatus,
        /// Playback/Preview/Audio/GPU closure projection.
        playback_workers_terminated: bool,
        /// Supervised descendants still retained.
        supervised_child_processes_remaining: u32,
        /// Complete Export shutdown receipt, retained without lossy projection.
        export: ExportQueueShutdownEvidence,
    },
    /// A started runtime attempted to terminate as NotRun.
    #[error("a started endurance phase cannot terminate as not-run")]
    InvalidTerminalStatus,
    /// A runtime returned owner facts sealed for a different phase kind.
    #[error("endurance snapshot phase mismatch: expected {expected:?}, got {actual:?}")]
    SnapshotPhaseMismatch {
        /// Kind required by the active phase.
        expected: EndurancePhaseKind,
        /// Kind sealed into the returned snapshot.
        actual: EndurancePhaseKind,
    },
    /// Checked-in workload bytes did not compile into the exact typed contract.
    #[error(transparent)]
    Workload(#[from] EnduranceWorkloadError),
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::atomic::{AtomicU64, Ordering};

    use mondrian_platform::{
        PreparedEnduranceQualification, ProcessMemoryProbeBackend, ProcessMemoryProbeResult,
    };
    use mondrian_playback::{PlaybackEvidenceCollector, PlaybackEvidenceConfig};

    use super::*;

    const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn empty_export_snapshot() -> ExportEnduranceSnapshot {
        ExportEnduranceSnapshot {
            schema_version: 3,
            observed_at_us: 0,
            shutdown_requested: false,
            worker_running: true,
            worker_terminated: false,
            activity_events: 0,
            admissions: 0,
            rejections: 0,
            completions: 0,
            failures: 0,
            cancellations: 0,
            rendered_frames: 0,
            durable_artifacts: 0,
            pending_jobs: 0,
            active_jobs: 0,
            worker_failed: false,
            audio_source_owners_started: 0,
            audio_source_owners_closed: 0,
            audio_source_owner_failures: 0,
            active_audio_source_owners: 0,
            audio_native_children: Default::default(),
        }
    }

    #[test]
    fn continuous_export_snapshot_seals_zero_realtime_owner_facts() {
        let playback = PlaybackEvidenceCollector::new(PlaybackEvidenceConfig::default())
            .expect("playback collector")
            .report();
        let snapshot = EnduranceRuntimeSnapshot::continuous_export(
            playback,
            ReferenceOutputDiagnostics::default(),
            empty_export_snapshot(),
        );

        assert_eq!(snapshot.capture_facts, EnduranceCaptureFacts::default());
    }

    #[test]
    fn terminal_projection_failure_is_retained_without_discarding_owner_facts() {
        let running = HeadlessEnduranceOwnerSnapshot::test_fixture(0, 5, 7, 2, 3);
        let projection = HeadlessEnduranceShutdownProjection {
            playback_owner_consumed: true,
            preview_closed: true,
            audio_closed: true,
            app_residual_owners_closed: true,
            app_background: None,
            gpu_closed: true,
            gpu_device_losses: 2,
            gpu_fatal_errors: 0,
            transport_shutdown_failed: false,
        };

        let (terminal, failure) = retain_terminal_owner_projection(
            running,
            projection,
            Some("capture App background terminal snapshot: overflow".to_owned()),
        );

        assert_eq!(
            failure.as_deref(),
            Some("capture App background terminal snapshot: overflow")
        );
        assert_eq!(terminal.playback_pending(), 1);
        assert_eq!(terminal.other_queue_depth(), 5);
        assert_eq!(terminal.owned_resource_units(), 7);
        assert_eq!(terminal.gpu_device_losses(), 2);
        assert_eq!(terminal.fatal_errors(), 4);
    }

    #[test]
    #[ignore = "requires a real Headless GPU Adapter and native scheduling admission"]
    fn active_realtime_session_gates_raw_access_and_still_closes_all_owners() {
        let mut state = AppState::new();
        let mut owners = EnduranceExecutionOwners::start(&state).expect("start execution owners");
        let expired = owners.prepare_stopped_picture(&mut state, Instant::now());
        assert!(expired
            .expect_err("expired preparation must reject before work")
            .to_string()
            .contains("deadline elapsed before admission"));
        assert!(owners.realtime.as_ref().expect("retained pair").preview().is_ok());
        state.set_playback_frame_running(0);
        assert!(state.is_playing());
        assert!(owners
            .prepare_stopped_picture(&mut state, Instant::now() + Duration::from_secs(1))
            .is_err());
        {
            let realtime = owners.realtime.as_mut().expect("paired realtime session");
            realtime.begin_realtime(&state, None).expect("begin realtime residency");
            assert!(realtime.preview().is_err());
            #[cfg(feature = "validation")]
            assert!(realtime.realtime_preview_diagnostics().is_ok());
            assert!(realtime.gpu().is_err());
            assert!(realtime.gpu_mut().is_err());
            assert!(realtime.bound_resources().is_err());
        }

        let closure = owners
            .shutdown_and_wait(state, std::time::Duration::from_secs(30))
            .expect("close active execution owners");

        assert!(closure.preview.all_workers_terminated());
        assert!(closure.waveform.all_resources_released());
        assert!(closure.app.audio.all_workers_terminated());
        assert!(closure.app.all_resources_released());
        assert!(closure.gpu.qualifies_normal_runtime());
        assert!(closure.all_workers_terminated());
    }

    #[derive(Default)]
    struct FakeClock(AtomicU64);

    impl EnduranceCampaignClock for FakeClock {
        fn elapsed_us(&self) -> u64 {
            self.0.load(Ordering::Relaxed)
        }
    }

    struct FakeMemory<'a>(&'a FakeClock);

    impl ProcessMemoryProbe for FakeMemory<'_> {
        fn process_memory(&self, scope: ProcessMemoryScope) -> ProcessMemoryProbeResult {
            self.0 .0.fetch_add(1, Ordering::Relaxed);
            ProcessMemoryProbeResult::observed(
                scope,
                ProcessMemoryProbeBackend::WindowsToolhelpProcessTree,
                1,
                1,
                100,
                100,
                100,
            )
        }
    }

    struct FakeRuntime<'a> {
        startup_delay_us: u64,
        clock: &'a FakeClock,
        preparation_calls: u32,
        begin_calls: u32,
        shutdown_calls: u32,
        machine_plan_sha256: Option<String>,
        kind: Option<mondrian_platform::EndurancePhaseKind>,
        phase_started_at_us: u64,
        verified_exports: u64,
        shutdown: bool,
    }

    impl<'a> FakeRuntime<'a> {
        fn new(clock: &'a FakeClock) -> Self {
            Self {
                startup_delay_us: 0,
                clock,
                preparation_calls: 0,
                begin_calls: 0,
                shutdown_calls: 0,
                machine_plan_sha256: None,
                kind: None,
                phase_started_at_us: 0,
                verified_exports: 0,
                shutdown: false,
            }
        }

        fn phase_elapsed_us(&self) -> u64 {
            self.clock.elapsed_us().saturating_sub(self.phase_started_at_us)
        }
    }

    impl EnduranceCampaignRuntime for FakeRuntime<'_> {
        fn begin_phase_preparation(&mut self) {
            self.preparation_calls += 1;
        }

        fn bind_machine_plan(
            &mut self,
            machine_plan: PreparedCommercialEnduranceMachinePlan,
        ) -> Result<(), EnduranceCampaignError> {
            self.machine_plan_sha256 = Some(machine_plan.sha256().to_owned());
            Ok(())
        }

        fn begin_phase(
            &mut self,
            requirement: &EndurancePhaseRequirement,
            workload: &PreparedEnduranceWorkload,
            phase_started_at_run_us: u64,
        ) -> Result<EndurancePhaseAdmission, EnduranceCampaignError> {
            assert!(self.machine_plan_sha256.is_some());
            self.begin_calls += 1;
            self.kind = Some(requirement.kind);
            self.phase_started_at_us = phase_started_at_run_us;
            self.verified_exports = 0;
            self.shutdown = false;
            self.clock.0.fetch_add(self.startup_delay_us, Ordering::Relaxed);
            Ok(
                if requirement.kind == mondrian_platform::EndurancePhaseKind::ContinuousExport {
                    EndurancePhaseAdmission::Started
                } else {
                    match workload.prepare_start(&Default::default()) {
                        Ok(_) => EndurancePhaseAdmission::Started,
                        Err(not_run) => EndurancePhaseAdmission::NotRun(not_run),
                    }
                },
            )
        }

        fn begin_measurement(
            &mut self,
            requirement: &EndurancePhaseRequirement,
            measurement_started_at_run_us: u64,
        ) -> Result<mondrian_platform::EndurancePhaseMeasurementTiming, EnduranceCampaignError>
        {
            let timing = mondrian_platform::EndurancePhaseMeasurementTiming {
                startup_started_at_run_us: self.phase_started_at_us,
                startup_deadline_at_run_us: self.phase_started_at_us + 120_000_000,
                owners_ready_at_run_us: self.clock.elapsed_us(),
                measurement_started_at_run_us,
                measurement_deadline_at_run_us: measurement_started_at_run_us
                    + requirement.minimum_duration_us,
            };
            self.phase_started_at_us = measurement_started_at_run_us;
            Ok(timing)
        }

        fn pump_until(
            &mut self,
            deadline_run_us: u64,
        ) -> Result<Vec<EnduranceCampaignEvent>, EnduranceCampaignError> {
            // Polling the real sampler thread must not advance synthetic time
            // by arbitrarily many quanta before the OS schedules that thread.
            // FakeMemory owns probe cost; only cadence milestones advance this
            // fixture's runtime clock. Dedicated blocking-probe tests exercise
            // continued real-time pumping separately.
            if deadline_run_us.saturating_sub(self.clock.elapsed_us())
                <= MEMORY_WAIT_PUMP_QUANTUM_US
            {
                std::thread::yield_now();
                return Ok(Vec::new());
            }
            self.clock.0.store(deadline_run_us, Ordering::Relaxed);
            if self.kind != Some(mondrian_platform::EndurancePhaseKind::ContinuousExport) {
                return Ok(Vec::new());
            }
            let target = (self.phase_elapsed_us() / 3_600_000_000).min(24);
            let mut events = Vec::new();
            while self.verified_exports < target {
                self.verified_exports += 1;
                events.push(EnduranceCampaignEvent::test_export_artifact_verified(
                    self.verified_exports * 3_600_000_000,
                    format!("artifact-{}", self.verified_exports),
                    SHA,
                    "independent-validator-v1",
                    SHA,
                ));
            }
            Ok(events)
        }

        fn snapshot(&mut self) -> Result<EnduranceRuntimeSnapshot, EnduranceCampaignError> {
            let elapsed = self.phase_elapsed_us();
            let is_export =
                self.kind == Some(mondrian_platform::EndurancePhaseKind::ContinuousExport);
            Ok(EnduranceRuntimeSnapshot {
                phase_kind: self.kind.expect("started phase kind"),
                playback: PlaybackEvidenceCollector::new(PlaybackEvidenceConfig::default())
                    .map_err(|error| EnduranceCampaignError::Runtime(error.to_string()))?
                    .report(),
                reference_output: ReferenceOutputDiagnostics::default(),
                export: ExportEnduranceSnapshot {
                    schema_version: 3,
                    observed_at_us: 0,
                    shutdown_requested: self.shutdown,
                    worker_running: !self.shutdown,
                    worker_terminated: self.shutdown,
                    activity_events: if is_export { elapsed / 60_000_000 } else { 0 },
                    admissions: self.verified_exports,
                    rejections: 0,
                    completions: self.verified_exports,
                    failures: 0,
                    cancellations: 0,
                    rendered_frames: if is_export {
                        u64::try_from(
                            u128::from(elapsed).saturating_mul(432_000)
                                / u128::from(86_400_000_000_u64),
                        )
                        .unwrap_or(u64::MAX)
                    } else {
                        0
                    },
                    durable_artifacts: self.verified_exports,
                    pending_jobs: 0,
                    active_jobs: 0,
                    worker_failed: false,
                    audio_source_owners_started: self.verified_exports,
                    audio_source_owners_closed: self.verified_exports,
                    audio_source_owner_failures: 0,
                    active_audio_source_owners: 0,
                    audio_native_children: Default::default(),
                },
                capture_facts: EnduranceCaptureFacts::default(),
            })
        }

        fn shutdown_phase(
            &mut self,
        ) -> Result<(EnduranceRuntimeClosure, Vec<EnduranceCampaignEvent>), EnduranceCampaignError>
        {
            self.shutdown_calls += 1;
            self.shutdown = true;
            Ok((
                EnduranceRuntimeClosure {
                    status: EndurancePhaseTerminalStatus::Completed,
                    playback_workers_terminated: true,
                    supervised_child_processes_remaining: 0,
                    export: ExportQueueShutdownEvidence {
                        schema_version: 5,
                        worker_started: true,
                        worker_terminated: true,
                        worker_start_failed: false,
                        worker_panicked: false,
                        worker_timed_out: false,
                        worker_detached: false,
                        worker_owner_abandoned: false,
                        pending_jobs: 0,
                        active_jobs: 0,
                        activity_events: self.phase_elapsed_us() / 60_000_000,
                        audio_source_owners_started: self.verified_exports,
                        audio_source_owners_closed: self.verified_exports,
                        audio_source_owner_failures: 0,
                        active_audio_source_owners: 0,
                        audio_native_children: Default::default(),
                    },
                },
                Vec::new(),
            ))
        }
    }

    struct CleanupRuntime {
        shutdown_calls: u32,
        cleanup_fails: bool,
        cleanup_incomplete: bool,
    }

    impl EnduranceCampaignRuntime for CleanupRuntime {
        fn bind_machine_plan(
            &mut self,
            _machine_plan: PreparedCommercialEnduranceMachinePlan,
        ) -> Result<(), EnduranceCampaignError> {
            Ok(())
        }

        fn begin_phase(
            &mut self,
            _requirement: &EndurancePhaseRequirement,
            _workload: &PreparedEnduranceWorkload,
            _phase_started_at_run_us: u64,
        ) -> Result<EndurancePhaseAdmission, EnduranceCampaignError> {
            unreachable!("cleanup test never admits a phase")
        }

        fn pump_until(
            &mut self,
            _deadline_run_us: u64,
        ) -> Result<Vec<EnduranceCampaignEvent>, EnduranceCampaignError> {
            unreachable!("cleanup test never pumps")
        }

        fn snapshot(&mut self) -> Result<EnduranceRuntimeSnapshot, EnduranceCampaignError> {
            unreachable!("cleanup test never snapshots")
        }

        fn shutdown_phase(
            &mut self,
        ) -> Result<(EnduranceRuntimeClosure, Vec<EnduranceCampaignEvent>), EnduranceCampaignError>
        {
            self.shutdown_calls += 1;
            if self.cleanup_fails {
                return Err(EnduranceCampaignError::Runtime("cleanup".to_owned()));
            }
            Ok((
                EnduranceRuntimeClosure {
                    status: EndurancePhaseTerminalStatus::Failed,
                    playback_workers_terminated: !self.cleanup_incomplete,
                    supervised_child_processes_remaining: 0,
                    export: ExportQueueShutdownEvidence {
                        schema_version: 5,
                        worker_started: true,
                        worker_terminated: true,
                        worker_start_failed: false,
                        worker_panicked: false,
                        worker_timed_out: false,
                        worker_detached: false,
                        worker_owner_abandoned: false,
                        pending_jobs: 0,
                        active_jobs: 0,
                        activity_events: 0,
                        audio_source_owners_started: 0,
                        audio_source_owners_closed: 0,
                        audio_source_owner_failures: 0,
                        active_audio_source_owners: 0,
                        audio_native_children: Default::default(),
                    },
                },
                Vec::new(),
            ))
        }
    }

    #[test]
    fn started_phase_failure_always_consumes_runtime_cleanup() {
        let mut runtime = CleanupRuntime {
            shutdown_calls: 0,
            cleanup_fails: false,
            cleanup_incomplete: false,
        };
        let error = cleanup_started_phase(
            &mut runtime,
            EnduranceCampaignError::Runtime("primary".to_owned()),
        );
        assert_eq!(runtime.shutdown_calls, 1);
        assert!(matches!(error, EnduranceCampaignError::Runtime(detail) if detail == "primary"));

        let mut runtime = CleanupRuntime {
            shutdown_calls: 0,
            cleanup_fails: true,
            cleanup_incomplete: false,
        };
        let error = cleanup_started_phase(
            &mut runtime,
            EnduranceCampaignError::Runtime("primary".to_owned()),
        );
        assert_eq!(runtime.shutdown_calls, 1);
        assert!(matches!(
            error,
            EnduranceCampaignError::StartedPhaseCleanup { primary, cleanup }
                if matches!(*primary, EnduranceCampaignError::Runtime(ref detail) if detail == "primary")
                    && matches!(*cleanup, EnduranceCampaignError::Runtime(ref detail) if detail == "cleanup")
        ));

        let mut runtime = CleanupRuntime {
            shutdown_calls: 0,
            cleanup_fails: false,
            cleanup_incomplete: true,
        };
        let error = cleanup_started_phase(
            &mut runtime,
            EnduranceCampaignError::Runtime("primary".to_owned()),
        );
        assert_eq!(runtime.shutdown_calls, 1);
        assert!(matches!(
            error,
            EnduranceCampaignError::StartedPhaseCleanup { cleanup, .. }
                if matches!(*cleanup, EnduranceCampaignError::IncompletePhaseCleanup {
                    playback_workers_terminated: false,
                    ..
                })
        ));
    }

    #[test]
    fn incomplete_cleanup_retains_joined_late_export_receipt() {
        let export = ExportQueueShutdownEvidence {
            schema_version: 5,
            worker_started: true,
            worker_start_failed: false,
            worker_terminated: true,
            worker_panicked: false,
            worker_timed_out: true,
            worker_detached: false,
            worker_owner_abandoned: false,
            pending_jobs: 0,
            active_jobs: 0,
            activity_events: 9,
            audio_source_owners_started: 1,
            audio_source_owners_closed: 1,
            audio_source_owner_failures: 0,
            active_audio_source_owners: 0,
            audio_native_children: Default::default(),
        };
        let closure = EnduranceRuntimeClosure {
            status: EndurancePhaseTerminalStatus::Completed,
            playback_workers_terminated: true,
            supervised_child_processes_remaining: 0,
            export,
        };

        assert!(!closure.proves_consuming_cleanup());
        let error = closure.incomplete_cleanup_error();
        assert!(matches!(
            error,
            EnduranceCampaignError::IncompletePhaseCleanup {
                export: retained,
                ..
            } if retained == export
        ));
    }

    fn campaign_fixture() -> (
        tempfile::TempDir,
        EnduranceCampaignRequest,
        EnduranceQualificationProfile,
        PathBuf,
    ) {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("workspace root");
        let profile_bytes =
            std::fs::read(root.join("tests/validation/commercial-endurance-qualification.json"))
                .expect("read profile");
        let profile_file_sha256 = format!("{:x}", Sha256::digest(&profile_bytes));
        let profile: EnduranceQualificationProfile =
            serde_json::from_slice(&profile_bytes).expect("parse profile");
        let temporary = tempfile::tempdir().expect("temporary campaign root");
        let evidence = temporary.path().join("evidence");
        std::fs::create_dir(&evidence).expect("create evidence directory");
        let machine_plan = temporary.path().join("machine-plan.json");
        let machine_plan_sha256 = super::super::endurance_machine_plan::write_test_machine_plan(
            &machine_plan,
            temporary.path(),
            &profile,
            24,
        );
        let authority = temporary.path().join("authority.json");
        let authority_bytes = serde_json::to_vec(&serde_json::json!({
            "schema_version": 2,
            "authority_id": "external-commercial-endurance-authority-v2",
            "run_id": "campaign-test-run",
            "profile_file_sha256": profile_file_sha256,
            "source_revision": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            "release_candidate_id": "mondrian-test-rc",
            "product_artifact_sha256": SHA,
            "runtime_image_sha256": SHA,
            "build_provenance_sha256": SHA,
            "machine_report_sha256": SHA,
            "platform_cell_sha256": SHA,
            "machine_plan_sha256": machine_plan_sha256,
            "single_use_challenge": "campaign-test-challenge",
            "phases": profile.phases.iter().map(|phase| serde_json::json!({
                "phase_id": phase.phase_id,
                "workload_sha256": phase.workload_sha256,
                "producer_owner": phase.producer_owner,
                "producer_verifier_id": phase.producer_verifier_id,
            })).collect::<Vec<_>>()
        }))
        .expect("serialize authority");
        let capture_authority_sha256 = format!("{:x}", Sha256::digest(&authority_bytes));
        std::fs::write(&authority, authority_bytes).expect("write authority");
        let workloads = profile
            .phases
            .iter()
            .map(|phase| {
                let file_name = match phase.kind {
                    EndurancePhaseKind::PlaybackReference => "playback-reference-v1.json",
                    EndurancePhaseKind::ContinuousExport => "continuous-export-v1.json",
                    EndurancePhaseKind::ConcurrentRecovery => "concurrent-recovery-v1.json",
                };
                (
                    phase.phase_id.clone(),
                    root.join("tests/validation/endurance-workloads").join(file_name),
                )
            })
            .collect();
        let request = EnduranceCampaignRequest {
            profile: profile.clone(),
            identity: EnduranceRunIdentity {
                run_id: "campaign-test-run".to_owned(),
                profile_file_sha256,
                source_revision: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_owned(),
                release_candidate_id: "mondrian-test-rc".to_owned(),
                product_artifact_sha256: SHA.to_owned(),
                runtime_image_sha256: SHA.to_owned(),
                build_provenance_sha256: SHA.to_owned(),
                machine_report_sha256: SHA.to_owned(),
                platform_cell_sha256: SHA.to_owned(),
                machine_plan_sha256: machine_plan_sha256.clone(),
                environment_before_sha256: SHA.to_owned(),
                environment_after_sha256: SHA.to_owned(),
            },
            machine_plan: PreparedCommercialEnduranceMachinePlan::load(&machine_plan, &profile, 24)
                .expect("prepare exact machine plan"),
            capture_authority_manifest_path: authority,
            capture_authority_sha256,
            evidence_directory: evidence.clone(),
            output_manifest_path: temporary.path().join("run.json"),
            workload_contracts: workloads,
        };
        (temporary, request, profile, evidence)
    }

    #[test]
    fn coordinator_begins_next_preparation_before_a_workload_load_failure() {
        let (temporary, mut request, profile, _) = campaign_fixture();
        let third = profile
            .phases
            .iter()
            .find(|phase| phase.kind == EndurancePhaseKind::ConcurrentRecovery)
            .expect("third phase");
        request.workload_contracts.insert(
            third.phase_id.clone(),
            temporary.path().join("missing-next-workload.json"),
        );
        let clock = FakeClock::default();
        let mut runtime = FakeRuntime::new(&clock);
        let error = run_endurance_campaign(request, &mut runtime, &FakeMemory(&clock), &clock)
            .expect_err("third workload must fail before owner admission");
        assert!(matches!(error, EnduranceCampaignError::Workload(_)));
        // First phase is NotRun; the second completes its consuming shutdown.
        // The third reaches preparation, but never begin or additional cleanup.
        assert_eq!(runtime.preparation_calls, 3);
        assert_eq!(runtime.begin_calls, 2);
        assert_eq!(runtime.shutdown_calls, 1);
    }

    #[derive(Clone, Copy)]
    enum CampaignFailpoint {
        PreStart,
        Begin,
        Pump,
        Event,
        Snapshot,
        PhaseProvenance,
        Memory,
        IncompleteShutdown,
    }

    struct FailpointRuntime<'a> {
        clock: &'a FakeClock,
        machine_plan_sha256: Option<String>,
        failpoint: CampaignFailpoint,
        begin_calls: u32,
        shutdown_calls: u32,
        snapshot_calls: u32,
        snapshots_at_shutdown: Option<u32>,
    }

    impl EnduranceCampaignRuntime for FailpointRuntime<'_> {
        fn begin_measurement(
            &mut self,
            requirement: &EndurancePhaseRequirement,
            measurement_started_at_run_us: u64,
        ) -> Result<mondrian_platform::EndurancePhaseMeasurementTiming, EnduranceCampaignError>
        {
            Ok(mondrian_platform::EndurancePhaseMeasurementTiming {
                startup_started_at_run_us: measurement_started_at_run_us,
                startup_deadline_at_run_us: measurement_started_at_run_us + 120_000_000,
                owners_ready_at_run_us: measurement_started_at_run_us,
                measurement_started_at_run_us,
                measurement_deadline_at_run_us: measurement_started_at_run_us
                    + requirement.minimum_duration_us,
            })
        }
        fn bind_machine_plan(
            &mut self,
            machine_plan: PreparedCommercialEnduranceMachinePlan,
        ) -> Result<(), EnduranceCampaignError> {
            self.machine_plan_sha256 = Some(machine_plan.sha256().to_owned());
            Ok(())
        }

        fn begin_phase(
            &mut self,
            _requirement: &EndurancePhaseRequirement,
            _workload: &PreparedEnduranceWorkload,
            _phase_started_at_run_us: u64,
        ) -> Result<EndurancePhaseAdmission, EnduranceCampaignError> {
            assert!(self.machine_plan_sha256.is_some());
            self.begin_calls += 1;
            match self.failpoint {
                CampaignFailpoint::PreStart => {
                    return Err(EnduranceCampaignError::PreStartRuntime(
                        "pre-start".to_owned(),
                    ));
                }
                CampaignFailpoint::Begin => {
                    return Err(EnduranceCampaignError::Runtime("begin".to_owned()));
                }
                _ => {}
            }
            Ok(EndurancePhaseAdmission::Started)
        }

        fn pump_until(
            &mut self,
            deadline_run_us: u64,
        ) -> Result<Vec<EnduranceCampaignEvent>, EnduranceCampaignError> {
            self.clock.0.store(deadline_run_us, Ordering::Relaxed);
            match self.failpoint {
                CampaignFailpoint::Pump => Err(EnduranceCampaignError::Runtime("pump".to_owned())),
                CampaignFailpoint::Event => {
                    Ok(vec![EnduranceCampaignEvent::test_export_artifact_verified(
                        0,
                        "wrong-phase-artifact",
                        SHA,
                        "independent-validator-v1",
                        SHA,
                    )])
                }
                _ => Ok(Vec::new()),
            }
        }

        fn snapshot(&mut self) -> Result<EnduranceRuntimeSnapshot, EnduranceCampaignError> {
            self.snapshot_calls += 1;
            if matches!(self.failpoint, CampaignFailpoint::Snapshot) {
                return Err(EnduranceCampaignError::Runtime("snapshot".to_owned()));
            }
            let playback = PlaybackEvidenceCollector::new(PlaybackEvidenceConfig::default())
                .map_err(|error| EnduranceCampaignError::Runtime(error.to_string()))?
                .report();
            if matches!(self.failpoint, CampaignFailpoint::PhaseProvenance) {
                return Ok(EnduranceRuntimeSnapshot::continuous_export(
                    playback,
                    ReferenceOutputDiagnostics::default(),
                    empty_export_snapshot(),
                ));
            }
            Ok(EnduranceRuntimeSnapshot {
                phase_kind: EndurancePhaseKind::PlaybackReference,
                playback,
                reference_output: ReferenceOutputDiagnostics::default(),
                export: empty_export_snapshot(),
                capture_facts: EnduranceCaptureFacts::default(),
            })
        }

        fn shutdown_phase(
            &mut self,
        ) -> Result<(EnduranceRuntimeClosure, Vec<EnduranceCampaignEvent>), EnduranceCampaignError>
        {
            self.shutdown_calls += 1;
            self.snapshots_at_shutdown = Some(self.snapshot_calls);
            Ok((
                EnduranceRuntimeClosure {
                    status: EndurancePhaseTerminalStatus::Failed,
                    playback_workers_terminated: !matches!(
                        self.failpoint,
                        CampaignFailpoint::IncompleteShutdown
                    ),
                    supervised_child_processes_remaining: 0,
                    export: ExportQueueShutdownEvidence {
                        schema_version: 5,
                        worker_started: true,
                        worker_terminated: true,
                        worker_start_failed: false,
                        worker_panicked: false,
                        worker_timed_out: false,
                        worker_detached: false,
                        worker_owner_abandoned: false,
                        pending_jobs: 0,
                        active_jobs: 0,
                        activity_events: 0,
                        audio_source_owners_started: 0,
                        audio_source_owners_closed: 0,
                        audio_source_owner_failures: 0,
                        active_audio_source_owners: 0,
                        audio_native_children: Default::default(),
                    },
                },
                Vec::new(),
            ))
        }
    }

    struct FailedMemory;

    impl ProcessMemoryProbe for FailedMemory {
        fn process_memory(&self, scope: ProcessMemoryScope) -> ProcessMemoryProbeResult {
            ProcessMemoryProbeResult::failed(
                scope,
                ProcessMemoryProbeBackend::WindowsToolhelpProcessTree,
                0,
                1,
                "memory probe failed",
            )
        }
    }

    #[test]
    fn coordinator_consumes_begin_pump_event_snapshot_and_probe_failures_once() {
        for failpoint in [
            CampaignFailpoint::Begin,
            CampaignFailpoint::Pump,
            CampaignFailpoint::Event,
            CampaignFailpoint::Snapshot,
            CampaignFailpoint::PhaseProvenance,
            CampaignFailpoint::Memory,
            CampaignFailpoint::IncompleteShutdown,
        ] {
            let (_temporary, request, _profile, _evidence) = campaign_fixture();
            let clock = FakeClock::default();
            let mut runtime = FailpointRuntime {
                clock: &clock,
                machine_plan_sha256: None,
                failpoint,
                begin_calls: 0,
                shutdown_calls: 0,
                snapshot_calls: 0,
                snapshots_at_shutdown: None,
            };
            let result = if matches!(failpoint, CampaignFailpoint::Memory) {
                run_endurance_campaign(request, &mut runtime, &FailedMemory, &clock)
            } else {
                run_endurance_campaign(request, &mut runtime, &FakeMemory(&clock), &clock)
            };
            assert!(result.is_err());
            assert_eq!(runtime.shutdown_calls, 1);
            if matches!(failpoint, CampaignFailpoint::Memory) {
                assert_eq!(runtime.snapshot_calls, 1);
            }
            if matches!(failpoint, CampaignFailpoint::IncompleteShutdown) {
                assert_eq!(
                    runtime.begin_calls, 1,
                    "must not admit the next serial phase"
                );
                assert_eq!(
                    runtime.snapshots_at_shutdown,
                    Some(runtime.snapshot_calls),
                    "must not capture a final sample after incomplete shutdown"
                );
                assert!(matches!(
                    &result,
                    Err(EnduranceCampaignError::IncompletePhaseCleanup {
                        playback_workers_terminated: false,
                        ..
                    })
                ));
            }
            if matches!(failpoint, CampaignFailpoint::PhaseProvenance) {
                assert!(matches!(
                    &result,
                    Err(EnduranceCampaignError::SnapshotPhaseMismatch {
                        expected: EndurancePhaseKind::PlaybackReference,
                        actual: EndurancePhaseKind::ContinuousExport,
                    })
                ));
            }
        }
    }

    #[test]
    fn machine_plan_identity_mismatch_rejects_before_any_runtime_owner() {
        let (_temporary, mut request, _profile, _evidence) = campaign_fixture();
        request.identity.machine_plan_sha256 = "b".repeat(64);
        let clock = FakeClock::default();
        let mut runtime = FailpointRuntime {
            clock: &clock,
            machine_plan_sha256: None,
            failpoint: CampaignFailpoint::Begin,
            begin_calls: 0,
            shutdown_calls: 0,
            snapshot_calls: 0,
            snapshots_at_shutdown: None,
        };

        let result = run_endurance_campaign(request, &mut runtime, &FakeMemory(&clock), &clock);

        assert!(matches!(
            result,
            Err(EnduranceCampaignError::MachinePlanIdentityMismatch)
        ));
        assert!(runtime.machine_plan_sha256.is_none());
        assert_eq!(runtime.begin_calls, 0);
        assert_eq!(runtime.shutdown_calls, 0);
        assert_eq!(runtime.snapshot_calls, 0);
    }

    #[test]
    fn coordinator_does_not_cleanup_a_pre_start_failure_without_owners() {
        let (_temporary, request, _profile, _evidence) = campaign_fixture();
        let clock = FakeClock::default();
        let mut runtime = FailpointRuntime {
            clock: &clock,
            machine_plan_sha256: None,
            failpoint: CampaignFailpoint::PreStart,
            begin_calls: 0,
            shutdown_calls: 0,
            snapshot_calls: 0,
            snapshots_at_shutdown: None,
        };

        let result = run_endurance_campaign(request, &mut runtime, &FakeMemory(&clock), &clock);

        assert!(matches!(
            result,
            Err(EnduranceCampaignError::PreStartRuntime(ref detail)) if detail == "pre-start"
        ));
        assert_eq!(runtime.begin_calls, 1);
        assert_eq!(runtime.shutdown_calls, 0);
        assert_eq!(runtime.snapshot_calls, 0);
    }

    #[test]
    fn nine_second_startup_precedes_full_day_measurement_and_first_probe_budget() {
        let (_temporary, request, profile, evidence) = campaign_fixture();
        let clock = FakeClock::default();
        let mut runtime = FakeRuntime::new(&clock);
        runtime.startup_delay_us = 9_000_000;
        let manifest = run_endurance_campaign(request, &mut runtime, &FakeMemory(&clock), &clock)
            .expect("synthetic scheduling contract only");
        let phase = &manifest.phases[1];
        let timing = phase.producer.measurement_timing.expect("actual activation timing");
        assert_eq!(
            timing.owners_ready_at_run_us - timing.startup_started_at_run_us,
            9_000_000
        );
        assert_eq!(
            timing.measurement_started_at_run_us,
            phase.started_at_run_us
        );
        assert_eq!(
            timing.measurement_deadline_at_run_us - phase.started_at_run_us,
            86_400_000_000
        );
        let read = |index: usize| -> mondrian_platform::EnduranceSampleChunk {
            serde_json::from_slice(
                &std::fs::read(evidence.join(&phase.chunks[index].file_name)).expect("chunk"),
            )
            .expect("typed chunk")
        };
        let first_chunk = read(0);
        let last_chunk = read(phase.chunks.len() - 1);
        let first = &first_chunk.samples[0];
        let last = last_chunk.samples.last().expect("terminal sample");
        assert_eq!(first.scheduled_at_us, 0);
        assert_eq!(first.started_at_us, 0);
        // OS scheduling does not add simulated work to the probe's one-unit cost.
        assert_eq!(first.completed_at_us, 1);
        assert!(first.completed_at_us - first.started_at_us <= profile.maximum_probe_latency_us);
        assert_eq!(last.scheduled_at_us, 86_400_000_000);
        assert_eq!(
            last.counters.export_frames - first.counters.export_frames,
            432_000
        );
        assert_eq!(
            last.counters.export_artifacts_verified - first.counters.export_artifacts_verified,
            24
        );
        // These are fake clock/owner counters, never physical qualification.
        assert!(manifest.phase_owner_history.is_empty());
    }

    #[test]
    fn coordinator_runs_serial_cadence_and_seals_not_run_hardware_phases() {
        let (_temporary, request, profile, evidence) = campaign_fixture();
        let clock = FakeClock::default();
        let mut runtime = FakeRuntime::new(&clock);
        let manifest = run_endurance_campaign(request, &mut runtime, &FakeMemory(&clock), &clock)
            .expect("run bounded campaign coordinator");
        assert_eq!(manifest.phases.len(), 3);
        assert_eq!(
            manifest.phases[0].terminal.status,
            EndurancePhaseTerminalStatus::NotRun
        );
        assert_eq!(
            manifest.phases[1].terminal.status,
            EndurancePhaseTerminalStatus::Completed
        );
        assert_eq!(
            manifest.phases[1].terminal.counters.export_artifacts_verified,
            24
        );
        assert_eq!(
            manifest.phases[2].terminal.status,
            EndurancePhaseTerminalStatus::NotRun
        );
        let prepared = PreparedEnduranceQualification::compile(profile).expect("compile profile");
        let result = prepared.evaluate(manifest, |receipt| {
            let bytes = std::fs::read(evidence.join(&receipt.file_name))
                .map_err(|_| mondrian_platform::EnduranceQualificationError::EmptyChunk)?;
            serde_json::from_slice(&bytes)
                .map_err(mondrian_platform::EnduranceQualificationError::Serialization)
        });
        // The fake clock/runtime prove cadence, not mapped native image or run
        // owner closure. A synthetic completed phase cannot qualify a campaign.
        assert!(matches!(
            result,
            Err(mondrian_platform::EnduranceQualificationError::InvalidRunOwnerClosure)
        ));
    }
}
