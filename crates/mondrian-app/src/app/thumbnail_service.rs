//! UI-independent bounded asset-thumbnail execution service.
//!
//! This Module owns source/color identity, admission, generation cancellation,
//! cache residency, failure memory, and terminal evidence. A Window Adapter may
//! project a resident raster into a Widget payload but owns no media work.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use mondrian_assets::{AssetKind, AssetRecord};
use mondrian_core::{
    AssetId, ExecutionCancellationToken, ExecutionTerminalDisposition, ExecutionTerminalEvidence,
};
use mondrian_media::MediaFileFingerprint;
use mondrian_timeline::sequence::ProgramColorContext;
use parking_lot::{Condvar, Mutex};

use crate::app::single_worker_activity::{SingleWorkerActivity, SingleWorkerPhase};

use analysis::{thumbnail_worker, ThumbnailColorContract};
use state::{
    push_terminal, push_terminal_identity, retain_failure, retain_failure_entry, retire_deferred,
    touch_asset, PendingThumbnail, ThumbnailCacheEntry, ThumbnailDispatchOutcome,
    ThumbnailFailureKey, ThumbnailJob, ThumbnailRequestKey, ThumbnailResult, ThumbnailState,
    ThumbnailWork, ThumbnailWorkResult, ThumbnailWorkerIdentity,
};

#[path = "thumbnail_service/analysis.rs"]
mod analysis;
#[path = "thumbnail_service/lifecycle.rs"]
mod lifecycle;
#[path = "thumbnail_service/source_observation.rs"]
mod source_observation;
#[path = "thumbnail_service/state.rs"]
mod state;
pub use lifecycle::{ThumbnailShutdownEvidence, ThumbnailShutdownUnavailable};
pub use source_observation::{
    AssetFileStatus, AssetProxyRequest, AssetProxyStatus, AssetSourceDemand,
};
#[cfg(test)]
#[path = "thumbnail_service/tests.rs"]
mod tests;

const THUMBNAIL_CACHE_ENTRY_CAPACITY: usize = 512;
const THUMBNAIL_CACHE_BYTE_BUDGET: usize = 128 * 1024 * 1024;
const THUMBNAIL_FAILURE_CAPACITY: usize = 256;
const THUMBNAIL_TERMINAL_CAPACITY: usize = 512;
const THUMBNAIL_PENDING_CAPACITY: usize = 512;
const THUMBNAIL_JOB_QUEUE_CAPACITY: usize = 16;
const THUMBNAIL_MAX_DEFERRED_DISPATCH_PER_POLL: usize = 8;
const SOURCE_OBSERVATION_DISPATCH_PER_POLL: usize = 4;
const THUMBNAIL_MAX_COMPLETED_RESULTS_PER_POLL: usize = 8;
const THUMBNAIL_COMPLETED_RESULTS_POLL_BUDGET: Duration = Duration::from_micros(2_000);

/// Stable machine-readable reason for a thumbnail failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ThumbnailFailureReason {
    /// Source path is missing or inaccessible.
    MissingSourceFile,
    /// Source exists but its exact open-file revision cannot authorize reuse.
    SourceRevisionUnavailable,
    /// Asset ingest has no primary video stream contract.
    MissingVideoStreamContract,
    /// Non-color YUV data cannot be interpreted as a presentation thumbnail.
    NonColorDataUnsupported,
    /// Missing-metadata policy rejected the input identity.
    InputColorRejected,
    /// An internal working identity reached a presentation-only boundary.
    InternalOutputIdentity,
    /// The raster contract cannot represent the requested encoded output.
    UnsupportedRasterOutput,
    /// Background thumbnail worker is unavailable.
    WorkerUnavailable,
    /// Bounded service admission was exhausted.
    AdmissionRejected,
    /// Media decode failed.
    DecodeFailed,
    /// Deterministic still decode was canceled.
    DecodeCanceled,
    /// Still decode unexpectedly returned a GPU-resident frame.
    UnexpectedGpuFrame,
    /// Source-to-working transform failed.
    InputTransformFailed,
    /// Working-to-display transform failed.
    OutputTransformFailed,
    /// Final raster payload shape was invalid.
    InvalidRasterPayload,
}

impl ThumbnailFailureReason {
    /// Stable diagnostic code for logs, tests, and telemetry.
    pub const fn code(self) -> &'static str {
        match self {
            Self::MissingSourceFile => "missing_source_file",
            Self::SourceRevisionUnavailable => "source_revision_unavailable",
            Self::MissingVideoStreamContract => "missing_video_stream_contract",
            Self::NonColorDataUnsupported => "non_color_data_unsupported",
            Self::InputColorRejected => "input_color_rejected",
            Self::InternalOutputIdentity => "internal_output_identity",
            Self::UnsupportedRasterOutput => "unsupported_raster_output",
            Self::WorkerUnavailable => "worker_unavailable",
            Self::AdmissionRejected => "admission_rejected",
            Self::DecodeFailed => "decode_failed",
            Self::DecodeCanceled => "decode_canceled",
            Self::UnexpectedGpuFrame => "unexpected_gpu_frame",
            Self::InputTransformFailed => "input_transform_failed",
            Self::OutputTransformFailed => "output_transform_failed",
            Self::InvalidRasterPayload => "invalid_raster_payload",
        }
    }
}

/// Structured thumbnail failure retained by the service and panel model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThumbnailFailure {
    /// Stable failure category.
    pub reason: ThumbnailFailureReason,
    /// Diagnostic detail for logs and support tooling.
    pub detail: String,
}

impl ThumbnailFailure {
    /// Build a structured thumbnail failure.
    pub fn new(reason: ThumbnailFailureReason, detail: impl Into<String>) -> Self {
        Self { reason, detail: detail.into() }
    }
}

/// Encoded color identity of a final thumbnail raster.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ThumbnailRasterColorSpace {
    /// IEC 61966-2-1 sRGB encoded RGB values.
    Srgb,
}

/// Validated UI-independent thumbnail raster.
#[derive(Debug, Clone)]
pub struct ThumbnailSampleFallback {
    /// Representative target whose decoded interval could not be proved.
    pub requested: mondrian_core::SourceSampleTarget,
    /// Alternate deterministic target actually decoded.
    pub selected: mondrian_core::SourceSampleTarget,
    /// Original failure, retained without claiming the requested frame succeeded.
    pub failure: ThumbnailFailure,
}

/// Validated UI-independent thumbnail raster.
#[derive(Debug, Clone)]
pub struct ThumbnailRasterFrame {
    /// Stable renderer-resource identity.
    pub resource_key: String,
    /// Raster width in pixels.
    pub width: u32,
    /// Raster height in pixels.
    pub height: u32,
    /// Encoded color identity.
    pub color_space: ThumbnailRasterColorSpace,
    /// Row-major RGBA8 payload.
    pub rgba: Arc<[u8]>,
    /// Visible alternate-sample evidence; None means the representative target succeeded.
    pub sample_fallback: Option<ThumbnailSampleFallback>,
}

impl ThumbnailRasterFrame {
    pub(super) fn new(
        resource_key: impl Into<String>,
        width: u32,
        height: u32,
        color_space: ThumbnailRasterColorSpace,
        rgba: impl Into<Arc<[u8]>>,
    ) -> Option<Self> {
        let rgba = rgba.into();
        let expected = width.checked_mul(height)?.checked_mul(4)? as usize;
        (width > 0 && height > 0 && rgba.len() == expected).then(|| Self {
            resource_key: resource_key.into(),
            width,
            height,
            color_space,
            rgba,
            sample_fallback: None,
        })
    }

    fn reserved_bytes(&self) -> usize {
        self.rgba.len()
    }
}

/// Current service lifecycle state for one asset thumbnail.
#[derive(Debug, Clone)]
pub enum ThumbnailLookupState {
    /// No thumbnail is expected for this asset or color context.
    Unavailable,
    /// Work is admitted, queued, or executing.
    Loading,
    /// The exact request failed.
    Failed(ThumbnailFailure),
    /// The exact request has a resident validated raster.
    Ready(ThumbnailRasterFrame),
}

/// One bounded terminal record for Headless verification.
#[derive(Debug, Clone)]
pub struct ThumbnailTerminalRecord {
    /// Shared terminal execution classification.
    pub evidence: ExecutionTerminalEvidence,
    /// Asset whose request terminated.
    pub asset_id: AssetId,
    /// Source fingerprint used by the request.
    pub fingerprint: MediaFileFingerprint,
    /// Wall duration after worker admission.
    pub elapsed: Duration,
    /// Domain failure category, when applicable.
    pub failure: Option<ThumbnailFailureReason>,
}

/// Immutable bounded thumbnail execution and residency evidence.
#[derive(Debug, Clone, Default)]
pub struct ThumbnailDiagnostics {
    /// Current color-context generation.
    pub generation: u64,
    /// Whether lookup may admit new automatic thumbnail work.
    pub automatic_admission_enabled: bool,
    /// Whether deferred work may enter the dedicated worker.
    pub dispatch_enabled: bool,
    /// Resident successful rasters.
    pub cached_entries: usize,
    /// Resident raster bytes.
    pub cached_bytes: usize,
    /// Configured raster byte budget.
    pub cache_byte_budget: usize,
    /// Admitted requests without a terminal result.
    pub pending_requests: usize,
    /// Outstanding read-only source observations on the same worker.
    pub source_observations_pending: usize,
    /// The worker is currently acquiring an open-file observation.
    pub source_observing: bool,
    /// Admitted requests waiting before physical execution.
    pub queued_requests: usize,
    /// Admitted requests waiting for worker transport capacity.
    pub deferred_requests: usize,
    /// Requests physically executing inside the thumbnail worker.
    pub running_requests: usize,
    /// Current physical worker phase.
    pub worker_phase: ThumbnailWorkerPhase,
    /// Completed worker results waiting for service publication.
    pub awaiting_publication: usize,
    /// Retained deduplicated failures.
    pub retained_failures: usize,
    /// Service-capacity rejections.
    pub rejections: u64,
    /// Successful completions.
    pub completions: u64,
    /// Failed attempts.
    pub failures: u64,
    /// Cooperatively canceled attempts.
    pub cancellations: u64,
    /// Stale results rejected at publication.
    pub superseded: u64,
    /// LRU evictions.
    pub evictions: u64,
    /// Failure counts by stable reason.
    pub failures_by_reason: HashMap<ThumbnailFailureReason, u64>,
    /// Bounded terminal execution records.
    pub terminal_records: Vec<ThumbnailTerminalRecord>,
}

/// Physical phase of the dedicated thumbnail worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThumbnailWorkerPhase {
    /// No request currently owns the worker.
    #[default]
    Idle,
    /// A request was dequeued but has not crossed the dispatch gate.
    WaitingForDispatch,
    /// A request is executing deterministic decode/color work.
    Running,
}

/// Production owner for asset-thumbnail execution.
pub struct AssetThumbnailService {
    state: Mutex<ThumbnailState>,
    jobs: Mutex<Option<mpsc::SyncSender<ThumbnailWork>>>,
    results: Mutex<Option<mpsc::Receiver<ThumbnailWorkResult>>>,
    lifecycle: Mutex<lifecycle::ThumbnailLifecycle>,
    dispatch_gate: Arc<ThumbnailDispatchGate>,
    worker_activity: Arc<SingleWorkerActivity<ThumbnailWorkerIdentity>>,
}

struct ThumbnailDispatchGate {
    enabled: Mutex<bool>,
    changed: Condvar,
    shutdown: AtomicBool,
    observing_source: AtomicBool,
}

impl ThumbnailDispatchGate {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            enabled: Mutex::new(true),
            changed: Condvar::new(),
            shutdown: AtomicBool::new(false),
            observing_source: AtomicBool::new(false),
        })
    }

    fn set_enabled(&self, enabled: bool) {
        *self.enabled.lock() = enabled;
        self.changed.notify_all();
    }

    fn wait_until_enabled(&self, cancellation: &ExecutionCancellationToken) -> bool {
        let mut enabled = self.enabled.lock();
        while !*enabled && !self.shutdown.load(Ordering::Acquire) && !cancellation.is_canceled() {
            self.changed.wait_for(&mut enabled, Duration::from_millis(5));
        }
        *enabled && !self.shutdown.load(Ordering::Acquire) && !cancellation.is_canceled()
    }
}

impl AssetThumbnailService {
    /// Start a bounded thumbnail service and dedicated deterministic-still worker.
    pub fn new() -> Arc<Self> {
        let service = Self::prepare();
        service.start_in_place();
        service
    }

    /// Prepare all service state without starting a native worker.
    pub(crate) fn prepare() -> Arc<Self> {
        let (job_tx, job_rx) = mpsc::sync_channel(THUMBNAIL_JOB_QUEUE_CAPACITY);
        let (result_tx, result_rx) = mpsc::sync_channel(THUMBNAIL_JOB_QUEUE_CAPACITY + 1);
        let dispatch_gate = ThumbnailDispatchGate::new();
        let worker_activity = Arc::new(SingleWorkerActivity::default());
        Arc::new(Self {
            state: Mutex::new(ThumbnailState::default()),
            jobs: Mutex::new(Some(job_tx)),
            results: Mutex::new(Some(result_rx)),
            lifecycle: Mutex::new(lifecycle::ThumbnailLifecycle::prepared(job_rx, result_tx)),
            dispatch_gate,
            worker_activity,
        })
    }

    /// Rotate execution generation when the resolved Project thumbnail context changes.
    pub fn set_color_context(&self, context: Option<ProgramColorContext>) {
        let mut state = self.state.lock();
        if state.closed {
            return;
        }
        if state.color_context == context {
            return;
        }
        for pending in state.pending.values() {
            pending.cancellation.cancel();
        }
        retire_deferred(&mut state);
        state.generation = state.generation.saturating_add(1).max(1);
        state.color_context = context;
        state.cache.clear();
        state.cache_lru.clear();
        state.cached_bytes = 0;
        state.failures.clear();
        state.failure_lru.clear();
        state.pending.clear();
        state.active.clear();
        state.sources.clear();
    }

    /// Apply product resource policy while preserving thumbnail-owned
    /// identity, cancellation, queue bounds, and terminal evidence.
    pub(crate) fn set_resource_policy(
        &self,
        admit_automatic: bool,
        dispatch_enabled: bool,
        cache_byte_budget: usize,
    ) {
        let should_dispatch = {
            let mut state = self.state.lock();
            if state.closed {
                return;
            }
            let cache_byte_budget = cache_byte_budget.max(1);
            if state.admit_automatic == admit_automatic
                && state.dispatch_enabled == dispatch_enabled
                && state.cache_byte_budget == cache_byte_budget
            {
                return;
            }
            state.admit_automatic = admit_automatic;
            state.dispatch_enabled = dispatch_enabled;
            state.cache_byte_budget = cache_byte_budget;
            trim_thumbnail_cache_to_budget(&mut state);
            dispatch_enabled
        };
        self.dispatch_gate.set_enabled(dispatch_enabled);
        if should_dispatch {
            self.dispatch_deferred(THUMBNAIL_MAX_DEFERRED_DISPATCH_PER_POLL);
        }
    }

    fn publish_source_observation(
        &self,
        result: source_observation::SourceObservationResult,
    ) -> bool {
        let asset_id = result.asset_id;
        let path = result.path.clone();
        let fingerprint = match &result.status {
            AssetFileStatus::Present(fingerprint) if fingerprint.authorizes_reuse() => {
                Some(*fingerprint)
            }
            _ => None,
        };
        let current = |candidate_path: &std::path::Path, revision: MediaFileFingerprint| {
            candidate_path == path && fingerprint == Some(revision)
        };
        let mut state = self.state.lock();
        if state.closed || !state.sources.publish(result, Instant::now()) {
            return false;
        }
        for (key, pending) in &state.pending {
            if key.asset_id == asset_id && !current(&key.path, key.fingerprint) {
                pending.cancellation.cancel();
            }
        }
        if state
            .active
            .get(&asset_id)
            .is_some_and(|key| !current(&key.path, key.fingerprint))
        {
            state.active.remove(&asset_id);
        }
        if state
            .cache
            .get(&asset_id)
            .is_some_and(|entry| !current(&entry.key.path, entry.key.fingerprint))
            && let Some(old) = state.cache.remove(&asset_id)
        {
            state.cached_bytes = state.cached_bytes.saturating_sub(old.frame.reserved_bytes());
            state.cache_lru.retain(|id| *id != asset_id);
        }
        if state
            .failures
            .get(&asset_id)
            .is_some_and(|entry| !current(&entry.key.path, entry.key.fingerprint))
        {
            state.failures.remove(&asset_id);
            state.failure_lru.retain(|id| *id != asset_id);
        }
        true
    }

    /// Keep one presentation observation per Asset in the current browser
    /// folder. No filesystem work occurs in this owner call.
    pub fn reconcile_file_sources(&self, demands: &[AssetSourceDemand<'_>]) {
        {
            let mut state = self.state.lock();
            if state.closed {
                return;
            }
            state.sources.reconcile(demands, Instant::now());
        }
        self.dispatch_source_observations(SOURCE_OBSERVATION_DISPATCH_PER_POLL);
    }

    /// Last completed read-only file fact. The next observation is admitted
    /// non-blockingly and shares the same worker and result transport.
    pub fn source_status(&self, asset: &AssetRecord) -> AssetFileStatus {
        let Some(path) = asset.file_path() else {
            return AssetFileStatus::Unobserved;
        };
        let mut state = self.state.lock();
        if state.closed {
            return AssetFileStatus::Unobserved;
        }
        state.sources.observe(asset.id, path, Instant::now())
    }

    /// Current observed proxy readiness for the exact visible source demand.
    pub fn proxy_status(&self, asset: &AssetRecord) -> AssetProxyStatus {
        self.state.lock().sources.proxy_status(asset)
    }

    fn dispatch_source_observations(&self, limit: usize) -> bool {
        let mut state = self.state.lock();
        if state.closed {
            return false;
        }
        state.sources.refresh_due(Instant::now());
        let mut changed = false;
        for _ in 0..limit {
            let Some(job) = state.sources.next_job() else {
                break;
            };
            match self.send_work(ThumbnailWork::Observe(job)) {
                Ok(()) => {}
                Err(mpsc::TrySendError::Full(ThumbnailWork::Observe(job))) => {
                    state.sources.requeue(job);
                    break;
                }
                Err(mpsc::TrySendError::Disconnected(ThumbnailWork::Observe(job))) => {
                    changed |= state.sources.disconnected(job, Instant::now());
                }
                Err(_) => unreachable!("only an observation was sent"),
            }
        }
        changed
    }

    /// Resolve or admit the exact thumbnail request without waiting for media work.
    pub fn thumbnail_for_asset(&self, asset: &AssetRecord) -> ThumbnailLookupState {
        if self.dispatch_gate.shutdown.load(Ordering::Acquire) {
            return ThumbnailLookupState::Unavailable;
        }
        if !matches!(asset.kind, AssetKind::Video | AssetKind::StillImage) {
            return ThumbnailLookupState::Unavailable;
        }
        let (generation, context) = {
            let state = self.state.lock();
            let Some(context) = state.color_context.clone() else {
                return ThumbnailLookupState::Unavailable;
            };
            (state.generation, context)
        };
        let Some(path) = asset.file_path().map(std::path::Path::to_path_buf) else {
            return ThumbnailLookupState::Unavailable;
        };
        let fingerprint = match self.source_status(asset) {
            AssetFileStatus::Unobserved => return ThumbnailLookupState::Loading,
            AssetFileStatus::Present(fingerprint) if fingerprint.authorizes_reuse() => fingerprint,
            AssetFileStatus::Present(fingerprint) => {
                return self.retain_immediate_failure(
                    asset.id,
                    path,
                    fingerprint,
                    None,
                    ThumbnailFailure::new(
                        ThumbnailFailureReason::SourceRevisionUnavailable,
                        "source revision could not be established",
                    ),
                );
            }
            AssetFileStatus::WorkerUnavailable => {
                return self.retain_immediate_failure(
                    asset.id,
                    path,
                    MediaFileFingerprint::default(),
                    None,
                    ThumbnailFailure::new(
                        ThumbnailFailureReason::WorkerUnavailable,
                        "asset source observation worker unavailable",
                    ),
                );
            }
            status => {
                let detail = match status {
                    AssetFileStatus::Missing => "thumbnail source is missing".to_owned(),
                    AssetFileStatus::Unavailable(detail) => detail,
                    _ => unreachable!("present and unobserved outcomes handled above"),
                };
                return self.retain_immediate_failure(
                    asset.id,
                    path,
                    MediaFileFingerprint::default(),
                    None,
                    ThumbnailFailure::new(ThumbnailFailureReason::MissingSourceFile, detail),
                );
            }
        };
        let color = match ThumbnailColorContract::resolve(asset, &context) {
            Ok(color) => color,
            Err(failure) => {
                return self.retain_immediate_failure(
                    asset.id,
                    path.clone(),
                    fingerprint,
                    None,
                    failure,
                );
            }
        };
        let source_sample = analysis::thumbnail_source_sample(asset);
        let key = ThumbnailRequestKey {
            asset_id: asset.id,
            path,
            fingerprint,
            color,
            source_sample,
        };
        {
            let mut state = self.state.lock();
            if let Some(entry) = state.cache.get(&asset.id).cloned()
                && entry.key == key
            {
                touch_asset(&mut state.cache_lru, asset.id);
                return ThumbnailLookupState::Ready(entry.frame);
            }
            if let Some(entry) = state.failures.get(&asset.id) {
                let failure_key = ThumbnailFailureKey {
                    asset_id: key.asset_id,
                    path: key.path.clone(),
                    fingerprint: key.fingerprint,
                    color: Some(key.color.clone()),
                    source_sample: Some(key.source_sample),
                };
                if entry.key == failure_key {
                    return ThumbnailLookupState::Failed(entry.failure.clone());
                }
            }
            if state.pending.contains_key(&key) {
                return ThumbnailLookupState::Loading;
            }
            if !state.admit_automatic {
                return ThumbnailLookupState::Loading;
            }
        }
        self.admit(key, generation)
    }

    /// Drain bounded completions and progressively feed the worker transport.
    pub fn poll_finished(&self) -> bool {
        self.poll_finished_with_budget(
            THUMBNAIL_MAX_COMPLETED_RESULTS_PER_POLL,
            THUMBNAIL_COMPLETED_RESULTS_POLL_BUDGET,
        )
    }

    fn poll_finished_with_budget(&self, max_results: usize, time_budget: Duration) -> bool {
        let mut changed = self.dispatch_source_observations(SOURCE_OBSERVATION_DISPATCH_PER_POLL);
        self.dispatch_deferred(THUMBNAIL_MAX_DEFERRED_DISPATCH_PER_POLL);
        let started = Instant::now();
        let results = self.results.lock();
        let mut drained = 0;
        let mut budget_exhausted = false;
        while drained < max_results {
            if drained > 0 && started.elapsed() >= time_budget {
                budget_exhausted = true;
                break;
            }
            let Some(receiver) = results.as_ref() else {
                break;
            };
            let result = match receiver.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Empty | mpsc::TryRecvError::Disconnected) => break,
            };
            drained += 1;
            changed |= match result {
                ThumbnailWorkResult::Decode(result) => self.publish(*result),
                ThumbnailWorkResult::Observe(result) => self.publish_source_observation(result),
            };
        }
        drop(results);
        changed |= self.dispatch_source_observations(SOURCE_OBSERVATION_DISPATCH_PER_POLL);
        self.dispatch_deferred(THUMBNAIL_MAX_DEFERRED_DISPATCH_PER_POLL);
        changed || budget_exhausted || (max_results > 0 && drained == max_results)
    }

    /// Snapshot bounded execution, cache, failure, and terminal evidence.
    pub fn diagnostics(&self) -> ThumbnailDiagnostics {
        let state = self.state.lock();
        let activity = self.worker_activity.snapshot();
        let running_owned = activity.current.as_ref().is_some_and(|(identity, phase)| {
            *phase == SingleWorkerPhase::Running
                && pending_thumbnail_owns_identity(&state, identity)
        });
        let awaiting_publication_owned = activity
            .awaiting_publication
            .iter()
            .filter(|identity| pending_thumbnail_owns_identity(&state, identity))
            .count();
        let awaiting_publication = activity.awaiting_publication.len();
        let worker_phase = match activity.current.as_ref().map(|(_, phase)| *phase) {
            None => ThumbnailWorkerPhase::Idle,
            Some(SingleWorkerPhase::WaitingForDispatch) => ThumbnailWorkerPhase::WaitingForDispatch,
            Some(SingleWorkerPhase::Running) => ThumbnailWorkerPhase::Running,
        };
        ThumbnailDiagnostics {
            generation: state.generation,
            automatic_admission_enabled: state.admit_automatic,
            dispatch_enabled: state.dispatch_enabled,
            cached_entries: state.cache.len(),
            cached_bytes: state.cached_bytes,
            cache_byte_budget: state.cache_byte_budget,
            pending_requests: state.pending.len(),
            source_observations_pending: state.sources.pending_count(),
            source_observing: self.dispatch_gate.observing_source.load(Ordering::Acquire),
            queued_requests: state
                .pending
                .len()
                .saturating_sub(usize::from(running_owned))
                .saturating_sub(awaiting_publication_owned),
            deferred_requests: state.deferred.len(),
            running_requests: usize::from(worker_phase == ThumbnailWorkerPhase::Running),
            worker_phase,
            awaiting_publication,
            retained_failures: state.failures.len(),
            rejections: state.counters.rejections,
            completions: state.counters.completions,
            failures: state.counters.failures,
            cancellations: state.counters.cancellations,
            superseded: state.counters.superseded,
            evictions: state.counters.evictions,
            failures_by_reason: state.counters.failures_by_reason.clone(),
            terminal_records: state.terminal_records.iter().cloned().collect(),
        }
    }

    fn admit(&self, key: ThumbnailRequestKey, generation: u64) -> ThumbnailLookupState {
        let cancellation = ExecutionCancellationToken::new();
        let job = ThumbnailJob {
            key: key.clone(),
            generation,
            cancellation: cancellation.clone(),
        };
        let mut state = self.state.lock();
        if state.closed {
            return ThumbnailLookupState::Unavailable;
        }
        if state.generation != generation || state.color_context.is_none() {
            cancellation.cancel();
            return ThumbnailLookupState::Loading;
        }
        if state.pending.len() >= THUMBNAIL_PENDING_CAPACITY {
            state.counters.rejections = state.counters.rejections.saturating_add(1);
            push_terminal(
                &mut state,
                &key,
                generation,
                ExecutionTerminalDisposition::Rejected,
                Duration::ZERO,
                Some(ThumbnailFailureReason::AdmissionRejected),
            );
            return ThumbnailLookupState::Failed(ThumbnailFailure::new(
                ThumbnailFailureReason::AdmissionRejected,
                "thumbnail service demand capacity is exhausted",
            ));
        }
        if let Some(previous) = state.active.insert(key.asset_id, key.clone())
            && previous != key
            && let Some(pending) = state.pending.get(&previous)
        {
            pending.cancellation.cancel();
        }
        state.pending.insert(key.clone(), PendingThumbnail { generation, cancellation });
        if !state.dispatch_enabled {
            state.deferred.push_back(job);
            return ThumbnailLookupState::Loading;
        }
        match self.send_job(job) {
            ThumbnailDispatchOutcome::Sent => ThumbnailLookupState::Loading,
            ThumbnailDispatchOutcome::Full(job) => {
                state.deferred.push_back(job);
                ThumbnailLookupState::Loading
            }
            ThumbnailDispatchOutcome::Closed(_) => {
                state.pending.remove(&key);
                state.active.remove(&key.asset_id);
                let failure = ThumbnailFailure::new(
                    ThumbnailFailureReason::WorkerUnavailable,
                    "thumbnail worker transport is disconnected",
                );
                retain_failure(&mut state, key.clone(), failure.clone());
                push_terminal(
                    &mut state,
                    &key,
                    generation,
                    ExecutionTerminalDisposition::Failed,
                    Duration::ZERO,
                    Some(failure.reason),
                );
                ThumbnailLookupState::Failed(failure)
            }
        }
    }

    fn dispatch_deferred(&self, max_jobs: usize) {
        for _ in 0..max_jobs {
            let mut state = self.state.lock();
            if state.closed || !state.dispatch_enabled {
                break;
            }
            let Some(job) = state.deferred.pop_front() else {
                break;
            };
            if job.cancellation.is_canceled() {
                state.pending.remove(&job.key);
                state.counters.cancellations = state.counters.cancellations.saturating_add(1);
                push_terminal(
                    &mut state,
                    &job.key,
                    job.generation,
                    ExecutionTerminalDisposition::Canceled,
                    Duration::ZERO,
                    Some(ThumbnailFailureReason::DecodeCanceled),
                );
                continue;
            }
            match self.send_job(job) {
                ThumbnailDispatchOutcome::Sent => {}
                ThumbnailDispatchOutcome::Full(job) => {
                    state.deferred.push_front(job);
                    break;
                }
                ThumbnailDispatchOutcome::Closed(job) => {
                    state.pending.remove(&job.key);
                    if state.active.get(&job.key.asset_id) == Some(&job.key) {
                        state.active.remove(&job.key.asset_id);
                    }
                    let failure = ThumbnailFailure::new(
                        ThumbnailFailureReason::WorkerUnavailable,
                        "thumbnail worker transport is disconnected",
                    );
                    retain_failure(&mut state, job.key.clone(), failure.clone());
                    push_terminal(
                        &mut state,
                        &job.key,
                        job.generation,
                        ExecutionTerminalDisposition::Failed,
                        Duration::ZERO,
                        Some(failure.reason),
                    );
                }
            }
        }
    }

    fn publish(&self, result: ThumbnailResult) -> bool {
        self.worker_activity.acknowledge_publication(&result.worker_identity());
        let mut state = self.state.lock();
        if state.closed {
            return false;
        }
        let owns = state
            .pending
            .get(&result.key)
            .is_some_and(|pending| pending.generation == result.generation);
        if owns {
            state.pending.remove(&result.key);
        }
        let current = owns
            && state.generation == result.generation
            && state.active.get(&result.key.asset_id) == Some(&result.key);
        if !current {
            let canceled = matches!(
                &result.result,
                Err(ThumbnailFailure { reason: ThumbnailFailureReason::DecodeCanceled, .. })
            );
            let (disposition, failure) = if canceled {
                state.counters.cancellations = state.counters.cancellations.saturating_add(1);
                (
                    ExecutionTerminalDisposition::Canceled,
                    Some(ThumbnailFailureReason::DecodeCanceled),
                )
            } else {
                state.counters.superseded = state.counters.superseded.saturating_add(1);
                (ExecutionTerminalDisposition::Superseded, None)
            };
            push_terminal(
                &mut state,
                &result.key,
                result.generation,
                disposition,
                result.elapsed,
                failure,
            );
            return false;
        }
        state.active.remove(&result.key.asset_id);
        match result.result {
            Ok(frame) => {
                state.counters.completions = state.counters.completions.saturating_add(1);
                let bytes = frame.reserved_bytes();
                if let Some(previous) = state.cache.remove(&result.key.asset_id) {
                    state.cached_bytes =
                        state.cached_bytes.saturating_sub(previous.frame.reserved_bytes());
                    state.cache_lru.retain(|asset_id| *asset_id != result.key.asset_id);
                }
                while !state.cache.is_empty()
                    && (state.cache.len() >= THUMBNAIL_CACHE_ENTRY_CAPACITY
                        || state.cached_bytes.saturating_add(bytes) > state.cache_byte_budget)
                {
                    let Some(asset_id) = state.cache_lru.pop_back() else {
                        break;
                    };
                    if let Some(evicted) = state.cache.remove(&asset_id) {
                        state.cached_bytes =
                            state.cached_bytes.saturating_sub(evicted.frame.reserved_bytes());
                        state.counters.evictions = state.counters.evictions.saturating_add(1);
                    }
                }
                if bytes <= state.cache_byte_budget {
                    state.cached_bytes = state.cached_bytes.saturating_add(bytes);
                    touch_asset(&mut state.cache_lru, result.key.asset_id);
                    state.cache.insert(
                        result.key.asset_id,
                        ThumbnailCacheEntry { key: result.key.clone(), frame },
                    );
                }
                state.failures.remove(&result.key.asset_id);
                state.failure_lru.retain(|asset_id| *asset_id != result.key.asset_id);
                push_terminal(
                    &mut state,
                    &result.key,
                    result.generation,
                    ExecutionTerminalDisposition::Completed,
                    result.elapsed,
                    None,
                );
                true
            }
            Err(failure) => {
                let canceled = failure.reason == ThumbnailFailureReason::DecodeCanceled;
                let disposition = if canceled {
                    state.counters.cancellations = state.counters.cancellations.saturating_add(1);
                    ExecutionTerminalDisposition::Canceled
                } else {
                    retain_failure(&mut state, result.key.clone(), failure.clone());
                    ExecutionTerminalDisposition::Failed
                };
                push_terminal(
                    &mut state,
                    &result.key,
                    result.generation,
                    disposition,
                    result.elapsed,
                    Some(failure.reason),
                );
                !canceled
            }
        }
    }

    fn retain_immediate_failure(
        &self,
        asset_id: AssetId,
        path: PathBuf,
        fingerprint: MediaFileFingerprint,
        color: Option<ThumbnailColorContract>,
        failure: ThumbnailFailure,
    ) -> ThumbnailLookupState {
        let mut state = self.state.lock();
        if state.closed {
            return ThumbnailLookupState::Unavailable;
        }
        let key = ThumbnailFailureKey {
            asset_id,
            path,
            fingerprint,
            color,
            source_sample: None,
        };
        let duplicate = state
            .failures
            .get(&asset_id)
            .is_some_and(|entry| entry.key == key && entry.failure.reason == failure.reason);
        if !duplicate {
            let generation = state.generation;
            retain_failure_entry(&mut state, key.clone(), failure.clone());
            push_terminal_identity(
                &mut state,
                asset_id,
                fingerprint,
                generation,
                ExecutionTerminalDisposition::Failed,
                Duration::ZERO,
                Some(failure.reason),
            );
        }
        ThumbnailLookupState::Failed(failure)
    }
}

impl Drop for AssetThumbnailService {
    fn drop(&mut self) {
        self.begin_shutdown();
        let lifecycle = self.lifecycle.get_mut();
        if lifecycle.worker.as_ref().is_some_and(std::thread::JoinHandle::is_finished)
            && let Some(worker) = lifecycle.worker.take()
        {
            let _ = crate::app::owned_worker_lifecycle::OwnedWorkerShutdown::join(worker);
        }
    }
}

fn pending_thumbnail_owns_identity(
    state: &ThumbnailState,
    identity: &ThumbnailWorkerIdentity,
) -> bool {
    state
        .pending
        .get(&identity.key)
        .is_some_and(|pending| pending.generation == identity.generation)
}

fn trim_thumbnail_cache_to_budget(state: &mut ThumbnailState) {
    while state.cached_bytes > state.cache_byte_budget
        || state.cache.len() > THUMBNAIL_CACHE_ENTRY_CAPACITY
    {
        let Some(asset_id) = state.cache_lru.pop_back() else {
            break;
        };
        if let Some(evicted) = state.cache.remove(&asset_id) {
            state.cached_bytes = state.cached_bytes.saturating_sub(evicted.frame.reserved_bytes());
            state.counters.evictions = state.counters.evictions.saturating_add(1);
        }
    }
}
