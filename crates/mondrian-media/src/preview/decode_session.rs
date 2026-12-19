//! Worker-family-specific FFmpeg Preview decode sessions.
//!
//! This deep module owns format/codec setup, request-scoped interrupt state,
//! stream discovery, seek/index use, packet/codec backpressure, forward reuse,
//! typed frame materialization, and final cancellation publication. The
//! parent module exposes only the request/outcome contract and session reset.

use super::codec::PreviewCodec;
use super::demux_source::{
    PreviewDemuxWorkerConfig, PreviewPacketRead, PreviewPacketSeek, PreviewPacketSource,
    PreviewPacketSourceOpen, PreviewPacketSourceOpenError, RetiredPacketSource,
};
use super::native_frame::{PreviewDecodeSessionOutputLease, PreviewNativeOutputTracker};
use super::*;

mod software_tail;
use software_tail::SoftwareTail;

thread_local! {
    static THREAD_PREVIEW_DECODE_CONTEXT: RefCell<PreviewDecodeSessionContext> = {
        RefCell::new(PreviewDecodeSessionContext::new())
    };
}

const PREVIEW_HARDWARE_FAILURE_QUARANTINE: Duration = Duration::from_secs(30);
const DEFAULT_INTERACTIVE_SESSIONS_PER_WORKER: usize = 8;
const DEFAULT_PLAYBACK_SESSIONS_PER_WORKER: usize = 8;

/// Access family for explicit worker-local decoder Session retirement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewDecodeSessionFamily {
    /// Stateful forward/reverse Timeline playback Sessions.
    Playback,
    /// Scrub and deterministic still Sessions.
    Interactive,
}

impl PreviewDecodeSessionFamily {
    /// Resolve the Session family for one public Preview access contract.
    pub const fn for_access_mode(access_mode: PreviewDecodeAccessMode) -> Self {
        match access_mode {
            PreviewDecodeAccessMode::PlaybackCursor => Self::Playback,
            PreviewDecodeAccessMode::ScrubCursor
            | PreviewDecodeAccessMode::RandomAccessStillFrame => Self::Interactive,
        }
    }
}

/// Reusable resources explicitly owned by one Preview decode worker family.
///
/// Clone this value only between workers in the same scheduling family.
/// Preview, Thumbnail, and Export families should receive distinct owners so
/// their cache policy and hardware-residency pressure remain independently
/// governable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreviewDecodeSessionResidencyConfig {
    max_interactive_sessions_per_worker: usize,
    max_playback_sessions_per_worker: usize,
}

impl PreviewDecodeSessionResidencyConfig {
    /// Divide a worker-family current-media grant into a conservative per-worker limit.
    pub fn from_family_resource_unit_budget(
        resource_unit_budget: usize,
        worker_count: usize,
    ) -> Self {
        let worker_count = worker_count.max(1);
        Self {
            max_interactive_sessions_per_worker: resource_unit_budget
                .max(1)
                .div_euclid(worker_count)
                .max(1),
            max_playback_sessions_per_worker: resource_unit_budget
                .max(1)
                .div_euclid(worker_count)
                .max(1),
        }
    }

    fn source_capacity(self) -> usize {
        self.max_playback_sessions_per_worker
            .saturating_add(self.max_interactive_sessions_per_worker)
            .saturating_add(1)
    }

    /// Maximum GPU-resident interactive decoder Sessions owned by one worker.
    pub const fn max_interactive_sessions_per_worker(self) -> usize {
        self.max_interactive_sessions_per_worker
    }

    /// Maximum source-local Playback decoder Sessions owned by one worker.
    pub const fn max_playback_sessions_per_worker(self) -> usize {
        self.max_playback_sessions_per_worker
    }
}

impl Default for PreviewDecodeSessionResidencyConfig {
    fn default() -> Self {
        Self::from_family_resource_unit_budget(DEFAULT_INTERACTIVE_SESSIONS_PER_WORKER, 1)
    }
}

/// Resource policy shared by the decoder Sessions in one Preview worker family.
#[derive(Debug)]
struct PreviewDecodeSessionResidencyPolicy {
    max_interactive_sessions_per_worker: AtomicUsize,
    max_playback_sessions_per_worker: AtomicUsize,
}

impl Default for PreviewDecodeSessionResidencyPolicy {
    fn default() -> Self {
        Self {
            max_interactive_sessions_per_worker: AtomicUsize::new(
                PreviewDecodeSessionResidencyConfig::default()
                    .max_interactive_sessions_per_worker(),
            ),
            max_playback_sessions_per_worker: AtomicUsize::new(
                DEFAULT_PLAYBACK_SESSIONS_PER_WORKER,
            ),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct PreviewDecodeWorkerResources {
    seek_index_cache: PreviewSeekIndexCache,
    hardware_device_contexts: HwDeviceContextPool,
    native_outputs: PreviewNativeOutputTracker,
    session_residency: Arc<PreviewDecodeSessionResidencyPolicy>,
    /// Serialize FFmpeg/driver Session destruction across this worker family.
    ///
    /// Decoder contexts remain worker-local, but hardware Sessions may share
    /// one immutable device root. Some Windows driver stacks enter the same
    /// D3D12 pool teardown from `avcodec_close`; concurrent destruction of
    /// sibling Sessions can race inside that provider even after every native
    /// output lease is released.
    session_retirement: Arc<Mutex<Option<SoftwareTail>>>,
}

impl PreviewDecodeWorkerResources {
    /// Attach a payload-free lifecycle wake before sharing this worker-family owner.
    ///
    /// The last native output release wakes the existing worker transport;
    /// workers must still inspect their Session leases and perform destruction.
    /// The waker must be nonblocking and must not panic or retain this owner.
    pub fn with_native_output_release_waker(mut self, waker: std::task::Waker) -> Self {
        self.native_outputs = self.native_outputs.with_release_waker(waker);
        self
    }

    /// Construct a worker-family resource owner from explicit cache and device pools.
    pub fn new(
        seek_index_cache: PreviewSeekIndexCache,
        hardware_device_contexts: HwDeviceContextPool,
    ) -> Self {
        Self {
            seek_index_cache,
            hardware_device_contexts,
            native_outputs: PreviewNativeOutputTracker::default(),
            session_residency: Arc::new(PreviewDecodeSessionResidencyPolicy::default()),
            session_retirement: Arc::default(),
        }
    }

    /// Apply the App-owned decoder Session residency decision to this worker family.
    pub fn reconfigure_session_residency(&self, config: PreviewDecodeSessionResidencyConfig) {
        self.session_residency.max_interactive_sessions_per_worker.store(
            config.max_interactive_sessions_per_worker(),
            Ordering::Release,
        );
        self.session_residency
            .max_playback_sessions_per_worker
            .store(config.max_playback_sessions_per_worker(), Ordering::Release);
    }

    /// Current per-worker interactive decoder Session residency grant.
    pub fn session_residency_config(&self) -> PreviewDecodeSessionResidencyConfig {
        PreviewDecodeSessionResidencyConfig {
            max_interactive_sessions_per_worker: self
                .session_residency
                .max_interactive_sessions_per_worker
                .load(Ordering::Acquire),
            max_playback_sessions_per_worker: self
                .session_residency
                .max_playback_sessions_per_worker
                .load(Ordering::Acquire),
        }
    }

    /// Shared seek-index cache for this worker family.
    pub fn seek_index_cache(&self) -> &PreviewSeekIndexCache {
        &self.seek_index_cache
    }

    /// Shared hardware-device context pool for this worker family.
    pub fn hardware_device_context_pool(&self) -> &HwDeviceContextPool {
        &self.hardware_device_contexts
    }

    /// Exact number of logical native outputs still owned anywhere in this
    /// worker family, including outputs whose originating Session was dropped.
    pub fn outstanding_native_output_count(&self) -> usize {
        self.native_outputs.outstanding()
    }

    fn native_output_tracker(&self) -> &PreviewNativeOutputTracker {
        &self.native_outputs
    }

    fn lock_session_retirement(&self) -> std::sync::MutexGuard<'_, Option<SoftwareTail>> {
        self.session_retirement.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Explicit owner of worker-family-specific FFmpeg Preview sessions.
///
/// Production schedulers should create one context per decode worker and keep
/// it on that worker thread. This makes codec, DPB, and hardware-surface-pool
/// residency follow the worker lifecycle instead of depending on an implicit
/// thread-local cache. The top-level convenience decode function retains a
/// thread-local context only for standalone compatibility callers and tests;
/// production Preview, Thumbnail, and Export workers own explicit contexts.
pub struct PreviewDecodeSessionContext {
    sessions: PreviewDecodeSessions,
    execution_observer: PreviewDecodeExecutionObserver,
    demux_worker: Option<PreviewDemuxWorkerConfig>,
    resources: PreviewDecodeWorkerResources,
    decoder_thread_limit: Option<usize>,
    hardware_failure_quarantine: HashMap<PreviewHardwareFailureQuarantineKey, Instant>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct PreviewHardwareFailureQuarantineKey {
    path: PathBuf,
    fingerprint: Option<MediaFileFingerprint>,
    video_stream_index: Option<u32>,
}

impl PreviewHardwareFailureQuarantineKey {
    fn from_request(request: &PreviewDecodeRequest<'_>) -> Self {
        Self {
            path: request.path.to_path_buf(),
            fingerprint: request.fingerprint,
            video_stream_index: request.video_stream_index,
        }
    }
}

/// Thread-safe construction authority for a Preview decode context.
///
/// The bootstrap contains no codec, demux, DPB, or frame-pool state and may
/// cross a worker-thread seam. Injected family resources may retain immutable,
/// FFmpeg-refcounted hardware device roots. It deliberately does not implement
/// `Clone`: concurrently built contexts need independent observers. Consuming
/// the bootstrap constructs the non-`Send` Session context on its owner thread.
pub struct PreviewDecodeSessionContextBootstrap {
    execution_observer: PreviewDecodeExecutionObserver,
    demux_worker: Option<PreviewDemuxWorkerConfig>,
    resources: PreviewDecodeWorkerResources,
    decoder_thread_limit: Option<usize>,
}

impl PreviewDecodeSessionContextBootstrap {
    /// Copy this construction authority for sequential worker recovery.
    ///
    /// The context built from the returned authority shares the same execution
    /// observer and worker-family resources. Call this only after the context
    /// built from the original authority has stopped executing; it must never
    /// create concurrent stage writers.
    pub fn clone_for_sequential_recovery(&self) -> Self {
        Self {
            execution_observer: self.execution_observer.clone(),
            demux_worker: self.demux_worker.clone(),
            resources: self.resources.clone(),
            decoder_thread_limit: self.decoder_thread_limit,
        }
    }

    /// Supply resources shared by the decode workers in this scheduling family.
    pub fn with_worker_resources(mut self, resources: PreviewDecodeWorkerResources) -> Self {
        self.resources = resources;
        self
    }

    /// Cap FFmpeg decoder threads opened by this worker context.
    ///
    /// A non-Playback scheduling lane may execute bounded Playback failover
    /// work. The explicit cap keeps that exceptional Session inside the
    /// App-owned CPU budget instead of multiplying the full Playback grant
    /// across workers.
    pub fn with_decoder_thread_limit(mut self, limit: usize) -> Self {
        self.decoder_thread_limit = Some(limit.max(1));
        self
    }

    /// Construct the worker-owned context on the current thread.
    pub fn build(self) -> PreviewDecodeSessionContext {
        PreviewDecodeSessionContext::with_execution_observer(
            self.execution_observer,
            self.demux_worker,
            self.resources,
            self.decoder_thread_limit,
        )
    }
}

impl PreviewDecodeSessionContext {
    /// Create an empty worker-local decode context.
    pub fn new() -> Self {
        Self::with_execution_observer(
            PreviewDecodeExecutionObserver::new(),
            None,
            PreviewDecodeWorkerResources::default(),
            None,
        )
    }

    /// Create an empty worker-local context with explicit family resources.
    pub fn with_worker_resources(resources: PreviewDecodeWorkerResources) -> Self {
        Self::with_execution_observer(PreviewDecodeExecutionObserver::new(), None, resources, None)
    }

    /// Create a worker bootstrap without retaining its observer.
    pub fn bootstrap() -> PreviewDecodeSessionContextBootstrap {
        PreviewDecodeSessionContextBootstrap {
            execution_observer: PreviewDecodeExecutionObserver::new(),
            demux_worker: None,
            resources: PreviewDecodeWorkerResources::default(),
            decoder_thread_limit: None,
        }
    }

    /// Create a worker bootstrap together with its read-only observer.
    ///
    /// The bootstrap is consumed on the worker thread. Its explicit sequential
    /// recovery copy may replace that context only after the previous context
    /// stops executing; callers must not create concurrent stage writers for
    /// the same evidence stream. The returned observer remains independently
    /// cloneable for diagnostics.
    pub fn observed_bootstrap() -> (
        PreviewDecodeSessionContextBootstrap,
        PreviewDecodeExecutionObserver,
    ) {
        let observer = PreviewDecodeExecutionObserver::new();
        (
            PreviewDecodeSessionContextBootstrap {
                execution_observer: observer.clone(),
                demux_worker: None,
                resources: PreviewDecodeWorkerResources::default(),
                decoder_thread_limit: None,
            },
            observer,
        )
    }

    /// Create an observed production bootstrap that isolates this context's
    /// container I/O in the packaged Mondrian executable.
    ///
    /// The executable must dispatch `--internal-demux-worker-v2` before
    /// starting UI state. Codec and GPU resources remain in this context's
    /// owner thread; only FFmpeg format operations cross the process seam.
    pub fn observed_bootstrap_with_demux_worker(
        executable: PathBuf,
    ) -> (
        PreviewDecodeSessionContextBootstrap,
        PreviewDecodeExecutionObserver,
    ) {
        let observer = PreviewDecodeExecutionObserver::new();
        (
            PreviewDecodeSessionContextBootstrap {
                execution_observer: observer.clone(),
                demux_worker: Some(PreviewDemuxWorkerConfig::new(executable, observer.clone())),
                resources: PreviewDecodeWorkerResources::default(),
                decoder_thread_limit: None,
            },
            observer,
        )
    }

    fn with_execution_observer(
        execution_observer: PreviewDecodeExecutionObserver,
        demux_worker: Option<PreviewDemuxWorkerConfig>,
        resources: PreviewDecodeWorkerResources,
        decoder_thread_limit: Option<usize>,
    ) -> Self {
        Self {
            sessions: PreviewDecodeSessions {
                playback: Vec::new(),
                interactive: Vec::new(),
                cpu_still: None,
                retired_sources: Vec::new(),
            },
            execution_observer,
            demux_worker,
            resources,
            decoder_thread_limit,
            hardware_failure_quarantine: HashMap::new(),
        }
    }

    /// Return the reusable resources owned by this context's worker family.
    pub fn worker_resources(&self) -> &PreviewDecodeWorkerResources {
        &self.resources
    }

    /// Release all codec sessions and their owned decode resources.
    pub fn clear(&mut self) {
        let mut retirement = self.resources.lock_session_retirement();
        *retirement = None;
        if !self.sessions.is_empty() {
            self.execution_observer
                .publish_stage(PreviewDecodeExecutionStage::SessionRetire);
            self.sessions.clear();
            self.execution_observer.finish_idle();
        }
        self.resources.hardware_device_contexts.release_idle();
    }

    /// Release one access family's Sessions without disturbing the other.
    ///
    /// A shared App worker may own a cold Playback source and interactive
    /// Sessions at different times. Family transitions therefore retire the
    /// obsolete codecs rather than destroying unrelated source locality. Healthy
    /// isolated workers may remain within the existing source-slot budget.
    /// Windows workers must acknowledge closing their input before retention
    /// so proxy rebuilds and atomic source replacement remain possible.
    /// Immutable device roots retain only the pool's existing idle allowance;
    /// full context clearing and explicit pressure trimming release those roots.
    /// On a transition to Interactive, one drained software picture pair can
    /// move to the next exact Still. Clearing Interactive or all drops it.
    pub fn clear_family(&mut self, family: PreviewDecodeSessionFamily) {
        let mut retirement = self.resources.lock_session_retirement();
        match family {
            PreviewDecodeSessionFamily::Playback if retirement.is_none() => {
                *retirement = self
                    .sessions
                    .playback
                    .iter_mut()
                    .rev()
                    .flatten()
                    .find_map(SoftwareTail::take_from);
            }
            PreviewDecodeSessionFamily::Interactive => *retirement = None,
            _ => {}
        }
        if !self.sessions.family_is_empty(family) {
            self.execution_observer
                .publish_stage(PreviewDecodeExecutionStage::SessionRetire);
            let source_capacity = self.resources.session_residency_config().source_capacity();
            self.sessions.clear_family(family, source_capacity);
            self.execution_observer.finish_idle();
        }
    }

    /// Whether every decoder-native output issued by this context is released.
    ///
    /// A scheduler must prove this before acknowledging a decoder-residency
    /// family retirement; dropping the codec owner alone does not revoke frame
    /// references already published to a completion queue or renderer.
    pub fn native_outputs_released(&self) -> bool {
        self.resources.native_outputs.is_released()
    }

    /// Whether every native output issued by one Session family is released.
    pub fn family_native_outputs_released(&self, family: PreviewDecodeSessionFamily) -> bool {
        self.sessions.family_native_outputs_released(family)
    }

    /// Number of live decoder Sessions owned by this context.
    ///
    /// This lightweight lifecycle fact lets worker/job owners prove that an
    /// explicit retirement boundary released codec, DPB, and hardware-surface-pool
    /// residency. Healthy isolated demux sources can outlive family retirement;
    /// full context clearing releases those owners. It does not expose decoder internals.
    pub fn resident_session_count(&self) -> usize {
        self.sessions.resident_session_count()
    }

    /// Decode one request using sessions explicitly owned by this context.
    pub fn decode_cancellable(
        &mut self,
        mut request: PreviewDecodeRequest<'_>,
        should_cancel: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<PreviewDecodeOutcome> {
        let _execution = self.execution_observer.begin_request();
        tracing::debug!(
            request_sequence = self.execution_observer.snapshot().request_sequence,
            worker_thread = std::thread::current().name(),
            path = %request.path.display(),
            source_sample = ?request.source_sample,
            access_mode = ?request.access_mode,
            "started observed Preview decoder request"
        );
        let should_cancel: PreviewDecodeCancelProbe = Arc::new(should_cancel);
        let requested_hardware = request.hardware_decode_request;
        let quarantine_key = PreviewHardwareFailureQuarantineKey::from_request(&request);
        let now = Instant::now();
        let quarantined = self
            .hardware_failure_quarantine
            .get(&quarantine_key)
            .is_some_and(|retry_after| *retry_after > now);
        if !quarantined {
            self.hardware_failure_quarantine.remove(&quarantine_key);
        }
        if hardware_request_allows_runtime_software_recovery(requested_hardware) && quarantined {
            request.hardware_decode_request = PreviewHardwareDecodeRequest::Auto;
        }
        let first = decode_preview_frame_outcome_in_sessions(
            &mut self.sessions,
            &self.execution_observer,
            request,
            &self.resources,
            self.demux_worker.as_ref(),
            self.decoder_thread_limit,
            Arc::clone(&should_cancel),
        );
        if let Err(error) = &first {
            preview_trace(format!(
                "[preview] decode request failed before runtime recovery: {error}"
            ));
        }
        match first {
            Ok(outcome) if quarantined => {
                Ok(mark_runtime_hardware_fallback(outcome, requested_hardware))
            }
            Ok(outcome) => Ok(outcome),
            Err(hardware_error)
                if hardware_request_allows_runtime_software_recovery(requested_hardware)
                    && request.hardware_decode_request != PreviewHardwareDecodeRequest::Auto
                    && runtime_decode_error_allows_hardware_recovery(&hardware_error)
                    && !should_cancel() =>
            {
                self.sessions.clear();
                self.resources.hardware_device_contexts.release_idle();
                let retry_after =
                    now.checked_add(PREVIEW_HARDWARE_FAILURE_QUARANTINE).unwrap_or(now);
                self.hardware_failure_quarantine.insert(quarantine_key, retry_after);
                let mut software_request = request;
                software_request.hardware_decode_request = PreviewHardwareDecodeRequest::Auto;
                match decode_preview_frame_outcome_in_sessions(
                    &mut self.sessions,
                    &self.execution_observer,
                    software_request,
                    &self.resources,
                    self.demux_worker.as_ref(),
                    self.decoder_thread_limit,
                    should_cancel,
                ) {
                    Ok(outcome) => Ok(mark_runtime_hardware_fallback(
                        outcome,
                        requested_hardware,
                    )),
                    Err(software_error) => Err(MondrianError::DecodeFailed {
                        asset_id: request.path.display().to_string(),
                        reason: format!(
                            "hardware-preferred decode failed ({hardware_error}); bounded software recovery also failed ({software_error})"
                        ),
                    }),
                }
            }
            Err(error) => Err(error),
        }
    }
}

fn hardware_request_allows_runtime_software_recovery(
    request: PreviewHardwareDecodeRequest,
) -> bool {
    matches!(
        request,
        PreviewHardwareDecodeRequest::PreferHardwareDecode
            | PreviewHardwareDecodeRequest::PreferGpuResident
    )
}

fn runtime_decode_error_allows_hardware_recovery(error: &MondrianError) -> bool {
    matches!(error, MondrianError::DecodeFailed { .. })
}

fn admit_external_decode_recovery(error: MondrianError) -> Result<()> {
    if crate::FfmpegCommandError::is_cause_of(&error) {
        return Err(error);
    }
    preview_trace(format!(
        "[preview] external ffmpeg CPU RGBA decode failed, fallback software: {error}"
    ));
    Ok(())
}

fn mark_runtime_hardware_fallback(
    mut outcome: PreviewDecodeOutcome,
    requested_hardware: PreviewHardwareDecodeRequest,
) -> PreviewDecodeOutcome {
    let diagnostics = match &mut outcome {
        PreviewDecodeOutcome::Frame(frame) => Some(&mut frame.diagnostics),
        PreviewDecodeOutcome::FloatFrame(frame) => Some(&mut frame.diagnostics),
        PreviewDecodeOutcome::Unorm16Frame(frame) => Some(&mut frame.diagnostics),
        PreviewDecodeOutcome::CpuYuvFrame(frame) => Some(&mut frame.diagnostics),
        PreviewDecodeOutcome::NativeGpuFrame(frame) => Some(&mut frame.diagnostics),
        PreviewDecodeOutcome::Canceled(_) => None,
    };
    if let Some(diagnostics) = diagnostics {
        diagnostics.hardware_decode_request = requested_hardware;
        diagnostics.native_decode_fallback =
            Some(PreviewNativeDecodeFallback::RuntimeHardwareFailure);
    }
    outcome
}

#[cfg(test)]
mod runtime_recovery_tests {
    use super::*;

    #[cfg(feature = "validation")]
    #[test]
    fn command_admission_rejection_cannot_enter_either_software_recovery_path() {
        let error: MondrianError = crate::FfmpegCommandError::from(
            crate::QualifiedFfmpegToolchainError::CapsuleNamespaceChanged,
        )
        .into();
        let error = admit_external_decode_recovery(error).expect_err("no software retry");
        assert!(crate::FfmpegCommandError::is_cause_of(&error));
        assert!(!runtime_decode_error_allows_hardware_recovery(&error));
        assert!(admit_external_decode_recovery(MondrianError::DecodeFailed {
            asset_id: "ordinary codec failure".to_owned(),
            reason: "unsupported external decoder".to_owned(),
        })
        .is_ok());
    }

    #[test]
    fn runtime_software_recovery_never_weakens_required_gpu_residency() {
        assert!(hardware_request_allows_runtime_software_recovery(
            PreviewHardwareDecodeRequest::PreferHardwareDecode
        ));
        assert!(hardware_request_allows_runtime_software_recovery(
            PreviewHardwareDecodeRequest::PreferGpuResident
        ));
        assert!(!hardware_request_allows_runtime_software_recovery(
            PreviewHardwareDecodeRequest::RequireGpuResident
        ));
        assert!(!hardware_request_allows_runtime_software_recovery(
            PreviewHardwareDecodeRequest::Auto
        ));
    }

    #[test]
    fn runtime_software_recovery_only_retries_decode_failures() {
        assert!(runtime_decode_error_allows_hardware_recovery(
            &MondrianError::DecodeFailed {
                asset_id: "asset".to_owned(),
                reason: "receive_frame failed".to_owned(),
            }
        ));
        assert!(!runtime_decode_error_allows_hardware_recovery(
            &MondrianError::DecodeTimeout {
                asset_id: "asset".to_owned(),
                access_mode: "playback".to_owned(),
                budget_ms: 1,
                frame: 0,
                secs: 0.0,
            }
        ));
        assert!(!runtime_decode_error_allows_hardware_recovery(
            &MondrianError::Cancelled
        ));
    }
}

impl Default for PreviewDecodeSessionContext {
    fn default() -> Self {
        Self::new()
    }
}

/// Drop the current thread's cached preview decode sessions.
///
/// Preview playback has an independent FFmpeg session; latest-wins Viewer
/// scrub and GPU-resident still requests share resource-governed interactive Sessions while
/// CPU still extraction remains physically separate. Call this at explicit
/// lifecycle boundaries, such as perf probes, project/media shutdown, or tests
/// that intentionally open threaded software decoders.
pub fn clear_thread_local_preview_decode_session() {
    THREAD_PREVIEW_DECODE_CONTEXT.with(|context| {
        context.borrow_mut().clear();
    });
}

struct PreviewDecodeSessions {
    /// Source-local Playback Sessions ordered from least to most recently
    /// selected. A composited frame can require several video sources, and
    /// lookahead may overlap an edit boundary; one global cursor would make
    /// those valid requests repeatedly destroy each other's codec locality.
    playback: Vec<Option<PreviewDecodeSession>>,
    /// Latest-wins Viewer Sessions. Scrub and exact Still retain distinct seek
    /// policies while physical residency follows the worker-family grant.
    interactive: Vec<Option<PreviewDecodeSession>>,
    cpu_still: Option<PreviewDecodeSession>,
    // Only open cursors retain stream metadata alongside the isolated worker.
    // Codec, DPB, decoded frames and hardware contexts have already been consumed.
    retired_sources: Vec<RetiredPreviewPacketSource>,
}

struct RetiredPreviewPacketSource {
    path: PathBuf,
    fingerprint: MediaFileFingerprint,
    requested_video_stream_index: Option<u32>,
    packet_source: RetiredPacketSource,
}

impl PreviewDecodeSessions {
    fn is_empty(&self) -> bool {
        self.playback.iter().all(Option::is_none)
            && self.interactive.iter().all(Option::is_none)
            && self.cpu_still.is_none()
            && self.retired_sources.is_empty()
    }

    fn available_slot(
        &mut self,
        access_mode: PreviewDecodeAccessMode,
        hardware_decode_request: PreviewHardwareDecodeRequest,
        interactive_capacity: usize,
        contract_matches: impl FnMut(&PreviewDecodeSession) -> bool,
    ) -> Option<PreviewDecodeSessionSlot> {
        match access_mode {
            PreviewDecodeAccessMode::PlaybackCursor => None,
            PreviewDecodeAccessMode::ScrubCursor => {
                self.available_interactive_slot(interactive_capacity, contract_matches)
            }
            PreviewDecodeAccessMode::RandomAccessStillFrame
                if hardware_decode_request.prefers_gpu_residency() =>
            {
                self.available_interactive_slot(interactive_capacity, contract_matches)
            }
            PreviewDecodeAccessMode::RandomAccessStillFrame => {
                Some(PreviewDecodeSessionSlot::CpuStill)
            }
        }
    }

    fn available_playback_slot(
        &mut self,
        playback_capacity: usize,
        mut contract_matches: impl FnMut(&PreviewDecodeSession) -> bool,
    ) -> Option<PreviewDecodeSessionSlot> {
        let playback_capacity = playback_capacity.max(1);
        while self.playback.len() > playback_capacity {
            let Some(released) = self.playback.iter().position(|session| {
                session.as_ref().is_none_or(PreviewDecodeSession::native_output_released)
            }) else {
                break;
            };
            self.playback.remove(released);
        }

        if let Some(index) = self
            .playback
            .iter()
            .position(|session| session.as_ref().is_some_and(&mut contract_matches))
        {
            let matched = self.playback.remove(index);
            self.playback.push(matched);
            return Some(PreviewDecodeSessionSlot::Playback(self.playback.len() - 1));
        }

        if let Some(index) = self
            .interactive
            .iter()
            .position(|session| session.as_ref().is_some_and(&mut contract_matches))
        {
            let released = self.interactive[index]
                .as_ref()
                .is_some_and(PreviewDecodeSession::native_output_released);
            if !released {
                return None;
            }
            let destination = self.available_empty_playback_slot(playback_capacity)?;
            let transferred = self.interactive[index].take();
            self.playback[destination] = transferred;
            return Some(PreviewDecodeSessionSlot::Playback(destination));
        }

        self.available_empty_playback_slot(playback_capacity)
            .map(PreviewDecodeSessionSlot::Playback)
    }

    fn available_empty_playback_slot(&mut self, playback_capacity: usize) -> Option<usize> {
        if self.playback.len() < playback_capacity {
            self.playback.push(None);
            return Some(self.playback.len() - 1);
        }
        let released = self.playback.iter().position(|session| {
            session.as_ref().is_none_or(PreviewDecodeSession::native_output_released)
        })?;
        self.playback.remove(released);
        self.playback.push(None);
        Some(self.playback.len() - 1)
    }

    fn available_interactive_slot(
        &mut self,
        interactive_capacity: usize,
        mut contract_matches: impl FnMut(&PreviewDecodeSession) -> bool,
    ) -> Option<PreviewDecodeSessionSlot> {
        let interactive_capacity = interactive_capacity.max(1);
        while self.interactive.len() > interactive_capacity {
            let Some(released) = self.interactive.iter().rposition(|session| {
                session.as_ref().is_none_or(PreviewDecodeSession::native_output_released)
            }) else {
                break;
            };
            self.interactive.remove(released);
        }
        // A released matching decoder retains useful source/codec locality.
        // Only replacement needs an arbitrary free slot; matching never waives
        // the Interactive family's native-output release barrier.
        if let Some(index) = self.interactive.iter().position(|session| {
            session.as_ref().is_some_and(|session| {
                session.native_output_released() && contract_matches(session)
            })
        }) {
            return Some(PreviewDecodeSessionSlot::Interactive(index));
        }

        if let Some(index) = self
            .playback
            .iter()
            .position(|session| session.as_ref().is_some_and(&mut contract_matches))
        {
            let released = self.playback[index]
                .as_ref()
                .is_some_and(PreviewDecodeSession::native_output_released);
            if !released {
                return None;
            }
            let selected = self.available_empty_interactive_slot(interactive_capacity)?;
            let PreviewDecodeSessionSlot::Interactive(destination) = selected else {
                return None;
            };
            self.interactive[destination] = self.playback[index].take();
            return Some(selected);
        }

        self.available_empty_interactive_slot(interactive_capacity)
    }

    fn available_empty_interactive_slot(
        &mut self,
        interactive_capacity: usize,
    ) -> Option<PreviewDecodeSessionSlot> {
        let selected = select_interactive_session_slot(
            self.interactive.iter().map(|session| {
                session.as_ref().is_none_or(PreviewDecodeSession::native_output_released)
            }),
            self.interactive.len(),
            interactive_capacity,
        )?;
        if matches!(selected, PreviewDecodeSessionSlot::Interactive(index) if index == self.interactive.len())
        {
            self.interactive.push(None);
        }
        Some(selected)
    }

    fn slot_mut(&mut self, slot: PreviewDecodeSessionSlot) -> &mut Option<PreviewDecodeSession> {
        match slot {
            PreviewDecodeSessionSlot::Playback(index) => &mut self.playback[index],
            PreviewDecodeSessionSlot::Interactive(index) => &mut self.interactive[index],
            PreviewDecodeSessionSlot::CpuStill => &mut self.cpu_still,
        }
    }

    fn resident_session_count(&self) -> usize {
        self.playback
            .iter()
            .filter(|session| session.is_some())
            .count()
            .saturating_add(self.interactive.iter().filter(|session| session.is_some()).count())
            .saturating_add(usize::from(self.cpu_still.is_some()))
    }

    fn family_is_empty(&self, family: PreviewDecodeSessionFamily) -> bool {
        match family {
            PreviewDecodeSessionFamily::Playback => self.playback.iter().all(Option::is_none),
            PreviewDecodeSessionFamily::Interactive => {
                self.interactive.iter().all(Option::is_none) && self.cpu_still.is_none()
            }
        }
    }

    fn family_native_outputs_released(&self, family: PreviewDecodeSessionFamily) -> bool {
        match family {
            PreviewDecodeSessionFamily::Playback => self.playback.iter().all(|session| {
                session.as_ref().is_none_or(PreviewDecodeSession::native_output_released)
            }),
            PreviewDecodeSessionFamily::Interactive => {
                self.interactive.iter().all(|session| {
                    session.as_ref().is_none_or(PreviewDecodeSession::native_output_released)
                }) && self
                    .cpu_still
                    .as_ref()
                    .is_none_or(PreviewDecodeSession::native_output_released)
            }
        }
    }

    fn clear_family(&mut self, family: PreviewDecodeSessionFamily, source_capacity: usize) {
        let retired = match family {
            PreviewDecodeSessionFamily::Playback => std::mem::take(&mut self.playback),
            PreviewDecodeSessionFamily::Interactive => {
                let mut retired = std::mem::take(&mut self.interactive);
                retired.push(self.cpu_still.take());
                retired
            }
        };
        for session in retired.into_iter().flatten() {
            if let Some(source) = session.retire_into_packet_source() {
                self.retired_sources.push(source);
            }
        }
        self.trim_retired_sources(source_capacity.saturating_sub(self.resident_session_count()));
    }

    fn trim_retired_sources(&mut self, capacity: usize) {
        let excess = self.retired_sources.len().saturating_sub(capacity);
        self.retired_sources.drain(..excess);
    }

    fn take_retired_source(
        &mut self,
        request: &PreviewDecodeSessionOpenRequest<'_>,
        isolated: bool,
    ) -> Option<RetiredPacketSource> {
        // A changed file revision must never regain its old open-file authority.
        self.retired_sources.retain(|source| {
            source.packet_source.is_healthy()
                && (source.path != request.path || source.fingerprint == request.fingerprint)
        });
        if !isolated || !request.fingerprint.authorizes_reuse() {
            return None;
        }
        let index = self.retired_sources.iter().rposition(|source| {
            source.path == request.path
                && source.fingerprint == request.fingerprint
                && source.requested_video_stream_index == request.video_stream_index
        })?;
        Some(self.retired_sources.remove(index).packet_source)
    }

    fn clear(&mut self) {
        self.playback.clear();
        self.interactive.clear();
        self.cpu_still = None;
        self.retired_sources.clear();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PreviewDecodeSessionSlot {
    Playback(usize),
    Interactive(usize),
    CpuStill,
}

fn select_interactive_session_slot(
    mut released_slots: impl Iterator<Item = bool>,
    slot_count: usize,
    capacity: usize,
) -> Option<PreviewDecodeSessionSlot> {
    if let Some(index) = released_slots.position(|released| released) {
        return Some(PreviewDecodeSessionSlot::Interactive(index));
    }
    (slot_count < capacity.max(1)).then_some(PreviewDecodeSessionSlot::Interactive(slot_count))
}

use decoded_surface_window::DecodedSurfaceWindow;
use hardware_decode::{
    preview_hardware_decode_get_format, PreviewHardwareDecodeContextState,
    PreviewHardwareDecodePlan,
};

struct PreviewDecodeSession {
    path: PathBuf,
    fingerprint: MediaFileFingerprint,
    requested_video_stream_index: Option<u32>,
    max_width: Option<u32>,
    max_height: Option<u32>,
    representation: PreviewDecodeRepresentation,
    backend: PreviewDecodeBackend,
    hardware_decode_request: PreviewHardwareDecodeRequest,
    hardware_decode_device_selector: Option<HwAccelDeviceSelector>,
    source_color: PreviewSourceColorContract,
    field_processing: super::PreviewSourceFieldProcessing,
    codec_id: ffmpeg::codec::Id,
    packet_source: Option<PreviewPacketSource>,
    source_parameters: ffmpeg::codec::Parameters,
    source_stream_rate: ffmpeg::Rational,
    // Declared after `packet_source` so a direct AVFormatContext releases its callback use
    // before the callback state is dropped.
    interrupt_state: Arc<PreviewDecodeInterruptState>,
    // These decoder-dependent frame owners must be declared before `decoder`
    // and its hardware contexts. Rust drops struct fields in declaration order;
    // releasing every retained AVFrame/native surface first keeps the codec,
    // DPB, surface pool, and device alive while FFmpeg unrefs those frames.
    // Relying on Session retirement call sites to clear them is insufficient:
    // error unwinding and ordinary Option replacement must have the same order.
    /// Selected frame at the decoder cursor. Historical still hits leave it in place.
    last_decoded_frame: Option<RetainedDecodedCandidate>,
    /// First decoded successor retained to prove the selected frame's exclusive
    /// presentation boundary and seed the next forward request.
    next_decoded_frame: Option<RetainedDecodedCandidate>,
    /// Bounded decoded prefix retained across overlapped Playback prefetch and
    /// visible-current requests.
    playback_decode_window: DecodedSurfaceWindow<RetainedDecodedCandidate>,
    /// Bounded decoded GOP tail for reverse traversal and proven CPU still predecessors.
    reverse_decode_window: DecodedSurfaceWindow<RetainedDecodedCandidate>,
    playback_ring: PreviewPlaybackRing,
    /// Session-owned progressive/pass-through or BWDIF field processor.
    field_processor: super::field_processing::PreviewFieldProcessingSession,
    decoder: PreviewCodec,
    scaler: Option<super::scaler::PreviewScaler>,
    scaler_format_contract: Option<(
        ffmpeg::util::format::pixel::Pixel,
        ffmpeg::util::format::pixel::Pixel,
    )>,
    /// Last color contract applied to the retained scaler. Per-frame
    /// reconfiguration is skipped while the contract is unchanged, which is
    /// the ordinary case inside one session.
    scaler_color_contract: Option<DecodedRgbaFrameContract>,
    stream_index: usize,
    stream_tb: ffmpeg::Rational,
    /// Absolute stream PTS representing media-source-local time zero.
    stream_start_pts: i64,
    /// The freshly opened demux cursor still owns the source's initial packet
    /// prefix. Neither codec flush nor cancellation restores this fact.
    at_demux_origin: bool,
    frame_duration_pts: i64,
    target_width: u32,
    target_height: u32,
    _hardware_decode_context_state: Option<Box<PreviewHardwareDecodeContextState>>,
    hardware_device_context: Option<HwAccelDeviceContext>,
    threading_kind: PreviewDecodeThreadingKind,
    threading_count: usize,
    hardware_decode_plan: PreviewHardwareDecodePlan,
    decoded_surface_format: DecodedVideoSurfaceFormat,
    family_native_outputs: PreviewNativeOutputTracker,
    session_native_outputs: PreviewNativeOutputTracker,
    /// Monotonic maximum decoded presentation timestamp since the last seek.
    last_pts: Option<i64>,
    duplicate_decoded_pts: Option<i64>,
    reached_eof: bool,
    seek_index: PreviewSeekIndex,
}

impl Drop for PreviewDecodeSession {
    fn drop(&mut self) {
        // Drop runs before fields are destroyed. Clear every private AVFrame and
        // native-frame owner explicitly so this invariant remains correct even
        // if a future refactor accidentally changes field declaration order.
        self.last_decoded_frame = None;
        self.next_decoded_frame = None;
        self.playback_decode_window.clear();
        self.reverse_decode_window.clear();
        self.playback_ring.clear();
        self.field_processor.reset();
    }
}

struct PreviewDecodeForwardResult {
    frame: Option<PreviewDecodedFramePayload>,
    selected_extent: Option<DecodedTemporalExtent>,
    retained_selected_frame: Option<RetainedDecodedCandidate>,
    retained_next_frame: Option<RetainedDecodedCandidate>,
    decoded_frame_count: usize,
    canceled: bool,
    isolated_demux_terminated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DecodedTemporalCandidate {
    Before,
    After,
}

pub(super) fn select_decoded_temporal_candidate(
    requested_pts: i64,
    access_mode: PreviewDecodeAccessMode,
    before: Option<DecodedTemporalExtent>,
    after: Option<DecodedTemporalExtent>,
) -> Option<(DecodedTemporalCandidate, DecodedTemporalExtent)> {
    let before = before.map(|extent| {
        after.map_or(extent, |successor| {
            extent.with_successor(successor.start_pts)
        })
    });
    if let Some(extent) = before.filter(|extent| extent.covers(requested_pts)) {
        return Some((DecodedTemporalCandidate::Before, extent));
    }
    if let Some(extent) = after.filter(|extent| extent.covers(requested_pts)) {
        return Some((DecodedTemporalCandidate::After, extent));
    }

    match access_mode {
        PreviewDecodeAccessMode::ScrubCursor => match (before, after) {
            (Some(before), Some(after)) => {
                if before.distance_to(requested_pts) <= after.distance_to(requested_pts) {
                    Some((DecodedTemporalCandidate::Before, before))
                } else {
                    Some((DecodedTemporalCandidate::After, after))
                }
            }
            (Some(before), None) => Some((DecodedTemporalCandidate::Before, before)),
            (None, Some(after)) => Some((DecodedTemporalCandidate::After, after)),
            (None, None) => None,
        },
        PreviewDecodeAccessMode::PlaybackCursor
        | PreviewDecodeAccessMode::RandomAccessStillFrame => None,
    }
}

pub(super) fn duration_only_selection_is_unconfirmed(
    requested_pts: i64,
    access_mode: PreviewDecodeAccessMode,
    before: Option<DecodedTemporalExtent>,
    after: Option<DecodedTemporalExtent>,
) -> bool {
    access_mode != PreviewDecodeAccessMode::ScrubCursor
        && after.is_none()
        && before.is_some_and(|extent| {
            requested_pts > extent.start_pts
                && !extent.source.confirms_interval()
                && extent.covers(requested_pts)
        })
}

pub(super) fn retained_selection_is_exact_and_confirmed(
    requested_pts: i64,
    access_mode: PreviewDecodeAccessMode,
    before: Option<DecodedTemporalExtent>,
    after: Option<DecodedTemporalExtent>,
) -> bool {
    !duration_only_selection_is_unconfirmed(requested_pts, access_mode, before, after)
        && select_decoded_temporal_candidate(requested_pts, access_mode, before, after)
            .is_some_and(|(_, extent)| extent.covers(requested_pts))
}

pub(super) fn decoded_temporal_candidate_within_selection_distance(
    selected_extent: DecodedTemporalExtent,
    requested_pts: i64,
    max_select_distance_pts: i64,
) -> bool {
    selected_extent.covers(requested_pts)
        || selected_extent.distance_to(requested_pts) <= max_select_distance_pts
}

enum PreviewSeekToTarget {
    Complete(PreviewSeekResolution),
    DirectCanceled(PreviewDecodeCancellationCheckpoint),
    IsolatedCanceled(PreviewDecodeCancellationCheckpoint),
}

#[derive(Debug, Clone)]
pub(super) enum PreviewDecodedFramePayload {
    CpuRgba(RgbaFrame),
    CpuFloat(FloatRgbaFrame),
    CpuUnorm16(Unorm16RgbaFrame),
    CpuYuv(CpuYuvFrame),
    NativeGpu(PreviewNativeDecodedFrame),
}

impl From<RgbaFrame> for PreviewDecodedFramePayload {
    fn from(frame: RgbaFrame) -> Self {
        Self::CpuRgba(frame)
    }
}

impl From<FloatRgbaFrame> for PreviewDecodedFramePayload {
    fn from(frame: FloatRgbaFrame) -> Self {
        Self::CpuFloat(frame)
    }
}

impl From<Unorm16RgbaFrame> for PreviewDecodedFramePayload {
    fn from(frame: Unorm16RgbaFrame) -> Self {
        Self::CpuUnorm16(frame)
    }
}

impl From<CpuYuvFrame> for PreviewDecodedFramePayload {
    fn from(frame: CpuYuvFrame) -> Self {
        Self::CpuYuv(frame)
    }
}

impl PreviewDecodedFramePayload {
    pub(super) fn reserved_cpu_bytes(&self) -> usize {
        match self {
            Self::CpuRgba(frame) => frame.rgba().len(),
            Self::CpuFloat(frame) => frame.rgba().len().saturating_mul(std::mem::size_of::<f32>()),
            Self::CpuUnorm16(frame) => {
                frame.rgba().len().saturating_mul(std::mem::size_of::<u16>())
            }
            Self::CpuYuv(frame) => frame.retained_bytes(),
            Self::NativeGpu(_) => 0,
        }
    }

    pub(super) fn into_playback_ring_hit(self, elapsed: Duration) -> Self {
        match self {
            Self::CpuRgba(frame) => Self::CpuRgba(frame.into_playback_ring_hit(elapsed)),
            Self::CpuFloat(frame) => Self::CpuFloat(frame.into_playback_ring_hit(elapsed)),
            Self::CpuUnorm16(frame) => Self::CpuUnorm16(frame.into_playback_ring_hit(elapsed)),
            Self::CpuYuv(frame) => Self::CpuYuv(frame.into_playback_ring_hit(elapsed)),
            Self::NativeGpu(frame) => Self::NativeGpu(frame),
        }
    }

    pub(super) fn with_temporal_selection(
        self,
        requested_pts: i64,
        selected_extent: Option<DecodedTemporalExtent>,
    ) -> Self {
        match self {
            Self::CpuRgba(frame) => {
                Self::CpuRgba(frame.with_temporal_selection(requested_pts, selected_extent))
            }
            Self::CpuFloat(frame) => {
                Self::CpuFloat(frame.with_temporal_selection(requested_pts, selected_extent))
            }
            Self::CpuUnorm16(frame) => {
                Self::CpuUnorm16(frame.with_temporal_selection(requested_pts, selected_extent))
            }
            Self::CpuYuv(frame) => {
                Self::CpuYuv(frame.with_temporal_selection(requested_pts, selected_extent))
            }
            Self::NativeGpu(frame) => Self::NativeGpu(frame),
        }
    }

    pub(super) fn with_access_policy(self, policy: PreviewDecodeAccessPolicy) -> Self {
        match self {
            Self::CpuRgba(frame) => Self::CpuRgba(frame.with_access_policy(policy)),
            Self::CpuFloat(frame) => Self::CpuFloat(frame.with_access_policy(policy)),
            Self::CpuUnorm16(frame) => Self::CpuUnorm16(frame.with_access_policy(policy)),
            Self::CpuYuv(frame) => Self::CpuYuv(frame.with_access_policy(policy)),
            Self::NativeGpu(frame) => Self::NativeGpu(frame),
        }
    }

    pub(super) fn with_seek_index_diagnostics(
        self,
        diagnostics: PreviewSeekIndexDiagnostics,
        resolution: PreviewSeekResolution,
    ) -> Self {
        match self {
            Self::CpuRgba(frame) => {
                Self::CpuRgba(frame.with_seek_index_diagnostics(diagnostics, resolution))
            }
            Self::CpuFloat(frame) => {
                Self::CpuFloat(frame.with_seek_index_diagnostics(diagnostics, resolution))
            }
            Self::CpuUnorm16(frame) => {
                Self::CpuUnorm16(frame.with_seek_index_diagnostics(diagnostics, resolution))
            }
            Self::CpuYuv(frame) => {
                Self::CpuYuv(frame.with_seek_index_diagnostics(diagnostics, resolution))
            }
            Self::NativeGpu(frame) => Self::NativeGpu(frame),
        }
    }

    pub(super) fn with_stage_durations(self, durations: PreviewDecodeStageDurations) -> Self {
        match self {
            Self::CpuRgba(frame) => Self::CpuRgba(frame.with_stage_durations(durations)),
            Self::CpuFloat(frame) => Self::CpuFloat(frame.with_stage_durations(durations)),
            Self::CpuUnorm16(frame) => Self::CpuUnorm16(frame.with_stage_durations(durations)),
            Self::CpuYuv(frame) => Self::CpuYuv(frame.with_stage_durations(durations)),
            Self::NativeGpu(frame) => Self::NativeGpu(frame),
        }
    }

    pub(super) fn with_hardware_decode_plan(self, plan: &PreviewHardwareDecodePlan) -> Self {
        match self {
            Self::CpuRgba(frame) => Self::CpuRgba(frame.with_hardware_decode_plan(plan)),
            Self::CpuFloat(frame) => Self::CpuFloat(frame.with_hardware_decode_plan(plan)),
            Self::CpuUnorm16(frame) => Self::CpuUnorm16(frame.with_hardware_decode_plan(plan)),
            Self::CpuYuv(frame) => Self::CpuYuv(frame.with_hardware_decode_plan(plan)),
            Self::NativeGpu(frame) => Self::NativeGpu(frame),
        }
    }

    pub(super) fn with_decoded_surface_format(self, format: DecodedVideoSurfaceFormat) -> Self {
        match self {
            Self::CpuRgba(frame) => Self::CpuRgba(frame.with_decoded_surface_format(format)),
            Self::CpuFloat(frame) => Self::CpuFloat(frame.with_decoded_surface_format(format)),
            Self::CpuUnorm16(frame) => Self::CpuUnorm16(frame.with_decoded_surface_format(format)),
            Self::CpuYuv(frame) => Self::CpuYuv(frame.with_decoded_surface_format(format)),
            Self::NativeGpu(frame) => Self::NativeGpu(frame),
        }
    }

    // Persist the origin with the pixels. A ring hit resets the per-call
    // diagnostics and cannot reconstruct the original hardware transfer.
    pub(super) fn with_cpu_provenance(
        self,
        plan: &PreviewHardwareDecodePlan,
        format: DecodedVideoSurfaceFormat,
    ) -> Self {
        match self.with_hardware_decode_plan(plan).with_decoded_surface_format(format) {
            Self::CpuRgba(frame) => Self::CpuRgba(frame.with_decode_execution()),
            Self::CpuFloat(frame) => Self::CpuFloat(frame.with_decode_execution()),
            Self::CpuUnorm16(frame) => Self::CpuUnorm16(frame.with_decode_execution()),
            Self::CpuYuv(frame) => Self::CpuYuv(frame.with_decode_execution()),
            Self::NativeGpu(frame) => Self::NativeGpu(frame),
        }
    }

    pub(super) fn into_outcome(self) -> PreviewDecodeOutcome {
        match self {
            Self::CpuRgba(frame) => PreviewDecodeOutcome::Frame(frame),
            Self::CpuFloat(frame) => PreviewDecodeOutcome::FloatFrame(frame),
            Self::CpuUnorm16(frame) => PreviewDecodeOutcome::Unorm16Frame(frame),
            Self::CpuYuv(frame) => PreviewDecodeOutcome::CpuYuvFrame(frame),
            Self::NativeGpu(frame) => PreviewDecodeOutcome::NativeGpuFrame(frame),
        }
    }
}

struct RetainedDecodedFrame(ffmpeg::util::frame::video::Video);

impl RetainedDecodedFrame {
    fn retain(frame: &ffmpeg::util::frame::video::Video, path: &Path) -> Result<Self> {
        // SAFETY: frame.as_ptr() is valid for this borrow. av_frame_clone
        // creates an independently owned frame and retains every AVBufferRef,
        // including hardware decoder surfaces.
        let retained = unsafe { ffmpeg::ffi::av_frame_clone(frame.as_ptr()) };
        if retained.is_null() {
            return Err(MondrianError::DecodeFailed {
                asset_id: path.display().to_string(),
                reason: "FFmpeg could not retain a decoded frame candidate".to_owned(),
            });
        }
        // SAFETY: retained is a fresh av_frame_clone allocation. ffmpeg-next's
        // Video drop calls av_frame_free exactly once for this pointer.
        Ok(Self(unsafe {
            ffmpeg::util::frame::video::Video::wrap(retained)
        }))
    }

    fn frame(&self) -> &ffmpeg::util::frame::video::Video {
        &self.0
    }

    fn reserved_bytes(&self) -> usize {
        let frame = self.frame();
        #[cfg(target_os = "macos")]
        if let Some(bytes) = super::native_frame::ffmpeg_cv_pixel_buffer_allocation_bytes(frame) {
            return bytes;
        }
        let plane_bytes = (0..frame.planes()).fold(0usize, |total, plane| {
            total.saturating_add(
                frame.stride(plane).saturating_mul(frame.plane_height(plane) as usize),
            )
        });
        if plane_bytes > 0 {
            return plane_bytes;
        }
        // Backends without an allocation-size query may expose no CPU linesize.
        // Keep the existing fallback charge alongside their independent retained
        // surface count; CoreVideo uses its actual allocation size above.
        (frame.width() as usize)
            .saturating_mul(frame.height() as usize)
            .saturating_mul(4)
            .max(1)
    }
}

struct RetainedDecodedCandidate {
    extent: DecodedTemporalExtent,
    frame: RetainedDecodedFrame,
}

impl RetainedDecodedCandidate {
    fn retain(
        start_pts: i64,
        frame: &ffmpeg::util::frame::video::Video,
        path: &Path,
    ) -> Result<Self> {
        Ok(Self {
            extent: DecodedTemporalExtent::from_decoded_frame(start_pts, frame),
            frame: RetainedDecodedFrame::retain(frame, path)?,
        })
    }

    fn try_clone(&self, path: &Path) -> Result<Self> {
        Ok(Self {
            extent: self.extent,
            frame: RetainedDecodedFrame::retain(self.frame.frame(), path)?,
        })
    }

    fn reserved_bytes(&self) -> usize {
        self.frame.reserved_bytes()
    }
}

/// Bounded candidate window around one requested stream PTS.
///
/// Insertion is the sole owner of candidate ordering: regardless of decoder
/// output order it retains the greatest PTS at/before the target and the least
/// PTS after it. Equal-PTS decoded outputs keep the first frame deterministically
/// and record ambiguity so exact access can fail closed after the ready queue is
/// drained. Scrub may still use that deterministic first candidate; its ordinary
/// interval-coverage evidence continues to decide whether the result is Degraded.
struct RetainedDecodedCandidateWindow {
    target_pts: i64,
    before: Option<RetainedDecodedCandidate>,
    after: Option<RetainedDecodedCandidate>,
    duplicate_pts: Option<i64>,
    retain_still_predecessors: bool,
    draining_software: bool,
}

fn advance_decoded_pts_high_water(high_water: &mut Option<i64>, observed_pts: i64) {
    *high_water = Some(high_water.map_or(observed_pts, |current| current.max(observed_pts)));
}

impl RetainedDecodedCandidateWindow {
    fn new(target_pts: i64) -> Self {
        Self {
            target_pts,
            before: None,
            after: None,
            duplicate_pts: None,
            retain_still_predecessors: false,
            draining_software: false,
        }
    }

    fn confirm_terminal_duration(&mut self, reached_eof: bool, last_pts: Option<i64>) {
        // A packet budget can also end a decode. Only the highest PTS after
        // actual drain can prove the finite duration of the last picture.
        if reached_eof
            && let Some(last) = self.after.as_mut().or(self.before.as_mut())
            && Some(last.extent.start_pts) == last_pts
            && last.extent.source == PreviewTemporalExtentSource::FrameDuration
        {
            last.extent.source = PreviewTemporalExtentSource::TerminalDuration;
        }
    }

    fn seed(&mut self, candidate: RetainedDecodedCandidate) {
        self.insert(candidate, false);
    }

    fn retained_neighbors<'a>(
        &self,
        retained: impl IntoIterator<Item = &'a RetainedDecodedCandidate>,
    ) -> [Option<&'a RetainedDecodedCandidate>; 2] {
        let mut neighbors = [None::<&RetainedDecodedCandidate>; 2];
        for candidate in retained {
            let pts = candidate.extent.start_pts;
            let after = pts > self.target_pts;
            let slot = &mut neighbors[usize::from(after)];
            if Self::should_replace(after, pts, slot.map(|current| current.extent.start_pts)) {
                *slot = Some(candidate);
            }
        }
        neighbors
    }

    // Both timestamps in a comparison belong to the same side of the target.
    // Equal timestamps keep the first candidate in the original seed order.
    fn should_replace(after: bool, candidate_pts: i64, current_pts: Option<i64>) -> bool {
        current_pts.is_none_or(|current| {
            if after {
                candidate_pts < current
            } else {
                candidate_pts > current
            }
        })
    }

    fn observe(
        &mut self,
        frame_pts: i64,
        frame: &ffmpeg::util::frame::video::Video,
        path: &Path,
        pts_high_water: &mut Option<i64>,
    ) -> Result<Option<RetainedDecodedCandidate>> {
        advance_decoded_pts_high_water(pts_high_water, frame_pts);
        // Only clone when this decoded frame can enter the window. During a
        // long-GOP forward scan almost every intermediate frame is outside
        // the retained before/after slots; cloning each one would allocate an
        // AVFrame plus buffer references per candidate for nothing.
        if self.would_retain(frame_pts) {
            return Ok(self.insert(
                RetainedDecodedCandidate::retain(frame_pts, frame, path)?,
                true,
            ));
        }
        // Drain can emit several pictures past the target. Retain the
        // lookahead's nearest successor PTS without another surface.
        if let Some(after) = &mut self.after
            && frame_pts > after.extent.start_pts
        {
            after.extent = after.extent.with_successor(frame_pts);
        }
        Ok(None)
    }

    fn would_retain(&self, candidate_pts: i64) -> bool {
        let after = candidate_pts > self.target_pts;
        let slot = if after { &self.after } else { &self.before };
        let current_pts = slot.as_ref().map(|current| current.extent.start_pts);
        current_pts == Some(candidate_pts)
            || Self::should_replace(after, candidate_pts, current_pts)
    }

    fn insert(
        &mut self,
        mut candidate: RetainedDecodedCandidate,
        newly_decoded: bool,
    ) -> Option<RetainedDecodedCandidate> {
        let candidate_pts = candidate.extent.start_pts;
        let after = candidate_pts > self.target_pts;
        let slot = if after {
            &mut self.after
        } else {
            &mut self.before
        };
        let current_pts = slot.as_ref().map(|current| current.extent.start_pts);
        if Self::should_replace(after, candidate_pts, current_pts) {
            // Ready frames can arrive out of PTS order. If this decoded
            // frame replaces the lookahead, the old one bounds it. Cached
            // seeds alone do not establish adjacency.
            if newly_decoded
                && after
                && let Some(successor) = current_pts
            {
                candidate.extent = candidate.extent.with_successor(successor);
            }
            return slot.replace(candidate);
        }
        if newly_decoded && current_pts == Some(candidate_pts) {
            self.duplicate_pts.get_or_insert(candidate_pts);
        }
        None
    }

    fn before(&self) -> Option<&RetainedDecodedCandidate> {
        self.before.as_ref()
    }

    fn after(&self) -> Option<&RetainedDecodedCandidate> {
        self.after.as_ref()
    }

    fn duplicate_pts(&self) -> Option<i64> {
        self.duplicate_pts
    }

    fn validate_exact_ordering(
        &self,
        path: &Path,
        access_mode: PreviewDecodeAccessMode,
    ) -> Result<()> {
        if access_mode == PreviewDecodeAccessMode::ScrubCursor {
            return Ok(());
        }
        let Some(duplicate_pts) = self.duplicate_pts() else {
            return Ok(());
        };
        Err(MondrianError::DecodeTemporalMismatch {
            asset_id: path.display().to_string(),
            access_mode: access_mode.as_str().to_owned(),
            requested_pts: Some(self.target_pts),
            selected_pts: Some(duplicate_pts),
            selected_duration_pts: None,
        })
    }

    fn take_successor(
        &mut self,
        selected_extent: DecodedTemporalExtent,
    ) -> Option<RetainedDecodedCandidate> {
        self.after
            .take()
            .filter(|candidate| candidate.extent.start_pts > selected_extent.start_pts)
    }
}

impl PreviewDecodeForwardResult {
    fn frame(
        frame: PreviewDecodedFramePayload,
        selected_extent: DecodedTemporalExtent,
        retained_selected_frame: RetainedDecodedCandidate,
        retained_next_frame: Option<RetainedDecodedCandidate>,
        decoded_frame_count: usize,
    ) -> Self {
        debug_assert_eq!(selected_extent, retained_selected_frame.extent);
        debug_assert!(retained_next_frame
            .as_ref()
            .is_none_or(|next| next.extent.start_pts > selected_extent.start_pts));
        Self {
            frame: Some(frame),
            selected_extent: Some(selected_extent),
            retained_selected_frame: Some(retained_selected_frame),
            retained_next_frame,
            decoded_frame_count,
            canceled: false,
            isolated_demux_terminated: false,
        }
    }

    fn empty(decoded_frame_count: usize) -> Self {
        Self {
            frame: None,
            selected_extent: None,
            retained_selected_frame: None,
            retained_next_frame: None,
            decoded_frame_count,
            canceled: false,
            isolated_demux_terminated: false,
        }
    }

    fn canceled(decoded_frame_count: usize) -> Self {
        Self {
            frame: None,
            selected_extent: None,
            retained_selected_frame: None,
            retained_next_frame: None,
            decoded_frame_count,
            canceled: true,
            isolated_demux_terminated: false,
        }
    }

    fn isolated_demux_canceled(decoded_frame_count: usize) -> Self {
        Self {
            frame: None,
            selected_extent: None,
            retained_selected_frame: None,
            retained_next_frame: None,
            decoded_frame_count,
            canceled: true,
            isolated_demux_terminated: true,
        }
    }
}

use seek_index::{PreviewSeekIndex, PreviewSeekIndexDiagnostics, PreviewSeekResolution};

use playback_ring::PreviewPlaybackRing;

fn preview_decode_context_from_parameters(
    parameters: ffmpeg::codec::Parameters,
    threading: ffmpeg::codec::threading::Config,
    stream_time_base: ffmpeg::Rational,
    path: &Path,
) -> Result<ffmpeg::codec::context::Context> {
    let mut context =
        ffmpeg::codec::context::Context::from_parameters(parameters).map_err(|e| {
            MondrianError::DecodeFailed {
                asset_id: path.display().to_string(),
                reason: e.to_string(),
            }
        })?;
    context.set_threading(threading);
    // AVCodecParameters does not carry packet time base. FFmpeg needs this
    // before codec open to preserve packet duration on decoded AVFrames.
    // SAFETY: context is newly allocated and exclusively owned here.
    unsafe { (*context.as_mut_ptr()).pkt_timebase = stream_time_base.into() };
    Ok(context)
}

fn configure_preview_hardware_decode_context(
    context: &mut ffmpeg::codec::context::Context,
    plan: &PreviewHardwareDecodePlan,
    device_context_pool: &HwDeviceContextPool,
) -> std::result::Result<
    (Box<PreviewHardwareDecodeContextState>, HwAccelDeviceContext),
    HwAccelDeviceContextProbe,
> {
    let backend = plan.probe.candidate_backend.ok_or_else(|| {
        HwAccelDeviceContextProbe::unavailable(
            HwAccelBackend::None,
            "no platform hardware decode backend candidate",
        )
    })?;
    let hw_pixel_format = plan
        .ffmpeg_codec_config
        .hw_pixel_format
        .and_then(HwAccelPixelFormat::to_ffmpeg)
        .ok_or_else(|| {
            HwAccelDeviceContextProbe::deferred(
                backend,
                plan.ffmpeg_codec_config.ffmpeg_device_type_available,
                "FFmpeg codec config did not expose a usable hardware pixel format",
            )
        })?;
    let device_context = device_context_pool.acquire(backend, plan.device_selector)?;
    if let Err(reason) = device_context.attach_to_codec_context(context) {
        let newly_created = device_context.newly_created();
        device_context.retire_after_setup_failure(format!(
            "{} hardware device codec attachment failed: {reason}",
            backend.as_str()
        ));
        return Err(HwAccelDeviceContextProbe::acquired(
            backend,
            newly_created,
            format!("hardware device was acquired but codec attachment failed: {reason}"),
        ));
    }

    let mut state =
        Box::new(PreviewHardwareDecodeContextState { preferred_hw_pixel_format: hw_pixel_format });
    // SAFETY: `context` is the live decoder context under construction. The
    // `opaque` pointer borrows the boxed `state`; the caller stores `state` in
    // a field declared after the decoder so the box outlives every FFmpeg
    // `get_format` callback. `extra_hw_frames` and `get_format` are plain
    // field writes through the valid context pointer.
    unsafe {
        // NVDEC's default safe-output mode copies into independently owned CUDA
        // allocations. App output leases therefore do not consume its decoder
        // surface pool. Adding the generic external-lease headroom here creates
        // more than 32 decode surfaces and fails cuvidCreateDecoder on NVIDIA.
        // Keep FFmpeg's codec/DPB/thread sizing; do not enable UNSAFE_OUTPUT.
        (*context.as_mut_ptr()).extra_hw_frames =
            preview_hardware_extra_frames(plan.request, backend);
        (*context.as_mut_ptr()).opaque = (&mut *state) as *mut _ as *mut c_void;
        (*context.as_mut_ptr()).get_format = Some(preview_hardware_decode_get_format);
    }
    Ok((state, device_context))
}

pub(super) fn preview_create_rgba_scaler(
    source_format: ffmpeg::util::format::pixel::Pixel,
    destination_format: ffmpeg::util::format::pixel::Pixel,
    source_width: u32,
    source_height: u32,
    target_width: u32,
    target_height: u32,
    path: &Path,
) -> Result<super::scaler::PreviewScaler> {
    super::scaler::PreviewScaler::get(
        source_format,
        source_width,
        source_height,
        destination_format,
        target_width,
        target_height,
        // The default RGB converter reuses one chroma sample for each horizontal
        // pixel pair, even for 4:4:4 input. Preserve the decoded chroma grid.
        // Truncated conversion maps limited-range white to 253 instead of 255
        // on the ARM path. Preserve code endpoints before the working transform.
        // FAST_BILINEAR changes chroma coordinates on x86 instead of retaining
        // the frame-derived sample positions. Use the exact bilinear filter.
        ffmpeg::software::scaling::flag::Flags::BILINEAR
            | ffmpeg::software::scaling::flag::Flags::FULL_CHR_H_INT
            | ffmpeg::software::scaling::flag::Flags::ACCURATE_RND,
    )
    .map_err(|e| MondrianError::DecodeFailed {
        asset_id: path.display().to_string(),
        reason: e.to_string(),
    })
}

#[derive(Debug, Clone, Copy)]
struct PreviewDecodeSessionOpenRequest<'a> {
    path: &'a Path,
    fingerprint: MediaFileFingerprint,
    video_stream_index: Option<u32>,
    max_width: Option<u32>,
    max_height: Option<u32>,
    representation: PreviewDecodeRepresentation,
    access_mode: PreviewDecodeAccessMode,
    backend: PreviewDecodeBackend,
    hardware_decode_request: PreviewHardwareDecodeRequest,
    hardware_decode_device_selector: Option<HwAccelDeviceSelector>,
    source_color: PreviewSourceColorContract,
    field_processing: super::PreviewSourceFieldProcessing,
    decoder_thread_limit: Option<usize>,
}

impl PreviewDecodeSession {
    fn retire_into_packet_source(mut self) -> Option<RetiredPreviewPacketSource> {
        if !self.native_output_released()
            || !self.fingerprint.authorizes_reuse()
            || !self
                .packet_source
                .as_ref()
                .is_some_and(|source| source.is_isolated() && source.is_healthy())
        {
            return None;
        }
        let source = self.packet_source.take()?;
        let packet_source = if cfg!(windows) {
            // FFmpeg's Windows file I/O denies delete sharing. Keep only
            // the process, never the file, stream parameters or seek cursor.
            let PreviewPacketSource::Isolated { session, .. } = source else {
                return None;
            };
            RetiredPacketSource::Released(session.release_input()?)
        } else {
            RetiredPacketSource::Open(PreviewPacketSourceOpen {
                source,
                at_demux_origin: self.at_demux_origin,
                parameters: self.source_parameters.clone(),
                stream_index: self.stream_index,
                stream_tb: self.stream_tb,
                stream_start_pts: self.stream_start_pts,
                stream_rate: self.source_stream_rate,
                seek_index: std::mem::take(&mut self.seek_index),
            })
        };
        let retired = RetiredPreviewPacketSource {
            path: self.path.clone(),
            fingerprint: self.fingerprint,
            requested_video_stream_index: self.requested_video_stream_index,
            packet_source,
        };
        // Consume all codec/native-frame owners before publishing the idle source.
        drop(self);
        Some(retired)
    }

    fn open(
        request: PreviewDecodeSessionOpenRequest<'_>,
        resources: &PreviewDecodeWorkerResources,
        demux_worker: Option<&PreviewDemuxWorkerConfig>,
        should_cancel: &(dyn Fn() -> bool + Send + Sync),
        interrupt_state: Arc<PreviewDecodeInterruptState>,
        retained_source: Option<RetiredPacketSource>,
    ) -> std::result::Result<Self, PreviewPacketSourceOpenError> {
        let source = PreviewPacketSource::open(
            request.path,
            request.fingerprint,
            request.video_stream_index,
            resources.seek_index_cache(),
            demux_worker,
            retained_source,
            &interrupt_state,
            should_cancel,
        )?;
        Self::from_packet_source(
            source,
            interrupt_state,
            request,
            resources.hardware_device_context_pool(),
            resources.native_output_tracker(),
        )
        .map_err(PreviewPacketSourceOpenError::Failed)
    }

    fn from_packet_source(
        source: PreviewPacketSourceOpen,
        interrupt_state: Arc<PreviewDecodeInterruptState>,
        request: PreviewDecodeSessionOpenRequest<'_>,
        hardware_device_context_pool: &HwDeviceContextPool,
        family_native_outputs: &PreviewNativeOutputTracker,
    ) -> Result<Self> {
        let PreviewDecodeSessionOpenRequest {
            path,
            fingerprint,
            video_stream_index: requested_video_stream_index,
            max_width,
            max_height,
            representation,
            access_mode,
            backend,
            hardware_decode_request,
            hardware_decode_device_selector,
            source_color,
            field_processing,
            decoder_thread_limit,
        } = request;
        if field_processing.requires_cpu_decode()
            && hardware_decode_request.requires_gpu_residency()
        {
            return Err(MondrianError::DecodeFailed {
                asset_id: path.display().to_string(),
                reason: "required GPU-resident decode is incompatible with the qualified CPU BWDIF field-processing Adapter"
                    .to_owned(),
            });
        }
        let PreviewPacketSourceOpen {
            source,
            at_demux_origin,
            parameters,
            stream_index,
            stream_tb,
            stream_start_pts,
            stream_rate,
            seek_index,
        } = source;
        let source_parameters = parameters.clone();
        let codec_id = parameters.id();

        let mut hardware_decode_plan = PreviewHardwareDecodePlan::resolve(
            hardware_decode_request,
            access_mode,
            backend,
            codec_id,
            hardware_decode_device_selector,
        );
        let stream_profile = unsafe {
            // `parameters` owns a valid AVCodecParameters allocation for this
            // Session open. FFmpeg stores the demux-probed profile directly in
            // this field before decoder construction.
            ffmpeg::codec::Profile::from((codec_id, (*parameters.as_ptr()).profile))
        };
        hardware_decode_plan.apply_stream_profile(stream_profile);
        let requested_threading = preview_decode_threading_config_for_codec(
            codec_id,
            HwAccelBackend::None,
            access_mode,
            decoder_thread_limit,
        );
        let software_threading = ffmpeg::codec::threading::Config {
            kind: requested_threading.kind.to_ffmpeg(),
            count: requested_threading.count,
        };
        let mut preopened_software_decoder = None;
        if let Some(candidate_backend) = hardware_decode_plan.probe.candidate_backend
            && let Some(identity) = hardware_device_context_pool
                .renderer_device_identity(candidate_backend, hardware_decode_device_selector)
            && hardware_decode_plan.requires_stream_geometry_probe(
                identity,
                codec_id,
                stream_profile,
            )
        {
            let probe_context = preview_decode_context_from_parameters(
                parameters.clone(),
                software_threading,
                stream_tb,
                path,
            )?;
            let probe_decoder =
                probe_context.decoder().video().map_err(|error| MondrianError::DecodeFailed {
                    asset_id: path.display().to_string(),
                    reason: format!(
                        "software decoder geometry probe failed before hardware admission: {error}"
                    ),
                })?;
            let (coded_width, coded_height) = unsafe {
                let raw = probe_decoder.as_ptr();
                (
                    (*raw).coded_width.max(0) as u32,
                    (*raw).coded_height.max(0) as u32,
                )
            };
            if hardware_decode_plan.apply_stream_geometry(
                identity,
                codec_id,
                stream_profile,
                coded_width,
                coded_height,
            ) {
                if hardware_decode_request.requires_gpu_residency() {
                    return Err(MondrianError::DecodeFailed {
                        asset_id: path.display().to_string(),
                        reason: hardware_decode_plan.probe.reason.clone(),
                    });
                }
                preview_trace(format!(
                    "[preview] {}, fallback software",
                    hardware_decode_plan.probe.reason
                ));
                preopened_software_decoder = Some(probe_decoder);
            }
        }

        #[cfg(target_os = "macos")]
        let native_decoder = {
            // SAFETY: These source parameters remain owned throughout setup.
            let raw = unsafe { &*parameters.as_ptr() };
            let direct_codec = ((codec_id == ffmpeg::codec::Id::PRORES
                && super::videotoolbox::prores_chroma_format_for_tag(raw.codec_tag.swap_bytes())
                    .is_some())
                || (codec_id == ffmpeg::codec::Id::HEVC
                    && super::videotoolbox::hevc::source_sampling(raw.profile, raw.format)
                        .is_some()
                    && raw.color_range == ffmpeg::ffi::AVColorRange::AVCOL_RANGE_MPEG))
                && hardware_decode_request.prefers_gpu_residency()
                && backend != PreviewDecodeBackend::Software
                && !field_processing.requires_cpu_decode()
                && hardware_decode_plan.probe.candidate_backend
                    == Some(HwAccelBackend::VideoToolbox);
            if direct_codec {
                let range = source_color.range.resolve_for_frame(
                    crate::decoder::decoded_video_range_from_ffmpeg(raw.color_range.into()),
                );
                match PreviewCodec::videotoolbox(&parameters, stream_tb, range) {
                    Ok(decoder) => Some(decoder),
                    Err(super::codec::PreviewCodecError::Hevc(
                        super::videotoolbox::hevc::HevcContractError::UnsupportedLayers,
                    )) => {
                        // The direct adapter cannot interpret auxiliary layers.
                        // Leave the complete stream with the existing FFmpeg
                        // codec adapter; its output still has to prove residency
                        // and retains unknown hardware execution when unobserved.
                        preview_trace("[preview] direct VideoToolbox single-layer capability unavailable; retaining FFmpeg codec ownership for the complete HEVC stream".to_owned());
                        None
                    }
                    Err(error) => {
                        return Err(MondrianError::DecodeFailed {
                            asset_id: path.display().to_string(),
                            reason: format!("direct VideoToolbox codec setup failed: {error}"),
                        });
                    }
                }
            } else {
                None
            }
        };
        #[cfg(not(target_os = "macos"))]
        let native_decoder: Option<PreviewCodec> = None;

        let mut hardware_decode_context_state = None;
        let mut hardware_device_context = None;
        interrupt_state.set_execution_stage(PreviewDecodeExecutionStage::SessionSetup);
        let hardware_decoder = if native_decoder.is_none()
            && !field_processing.requires_cpu_decode()
            && hardware_decode_plan.should_configure_hardware_decoder(access_mode)
            && backend != PreviewDecodeBackend::Software
        {
            loop {
                let requested_threading = preview_decode_threading_config_for_codec(
                    codec_id,
                    hardware_decode_plan.probe.candidate_backend.unwrap_or(HwAccelBackend::None),
                    access_mode,
                    decoder_thread_limit,
                );
                let hardware_threading = ffmpeg::codec::threading::Config {
                    kind: requested_threading.kind.to_ffmpeg(),
                    count: requested_threading.count,
                };
                let mut context = preview_decode_context_from_parameters(
                    parameters.clone(),
                    hardware_threading,
                    stream_tb,
                    path,
                )?;
                interrupt_state.set_execution_stage(PreviewDecodeExecutionStage::HardwareDevice);
                match configure_preview_hardware_decode_context(
                    &mut context,
                    &hardware_decode_plan,
                    hardware_device_context_pool,
                ) {
                    Ok((state, device_context)) => {
                        hardware_decode_plan.mark_device_context_acquired(
                            device_context.backend(),
                            device_context.newly_created(),
                        );
                        if hardware_decode_plan.allows_cpu_transfer_fallback() {
                            hardware_decode_plan
                                .mark_hardware_cpu_transfer_configured(device_context.backend());
                        }
                        interrupt_state.set_execution_stage(PreviewDecodeExecutionStage::CodecOpen);
                        match context.decoder().video() {
                            Ok(decoder) => {
                                hardware_decode_context_state = Some(state);
                                hardware_device_context = Some(device_context);
                                break Some(decoder);
                            }
                            Err(error) => {
                                let reason = error.to_string();
                                device_context.retire_after_setup_failure(format!(
                                    "{} hardware decoder failed to open: {reason}",
                                    device_context.backend().as_str()
                                ));
                                hardware_decode_plan.mark_decoder_open_failed(reason.clone());
                                if hardware_decode_plan
                                    .advance_hardware_candidate(access_mode, backend)
                                {
                                    continue;
                                }
                                if hardware_decode_request.requires_gpu_residency() {
                                    return Err(MondrianError::DecodeFailed {
                                        asset_id: path.display().to_string(),
                                        reason: format!(
                                            "required GPU-resident FFmpeg decoders failed to open: {}",
                                            hardware_decode_plan.probe.reason
                                        ),
                                    });
                                }
                                preview_trace(format!(
                                    "[preview] compatible hardware decoder backends failed to open, fallback software: {reason}"
                                ));
                                break None;
                            }
                        }
                    }
                    Err(probe) => {
                        let reason = probe.reason.clone();
                        hardware_decode_plan.mark_device_context_setup_failed(probe);
                        if hardware_decode_plan.advance_hardware_candidate(access_mode, backend) {
                            continue;
                        }
                        if hardware_decode_request.requires_gpu_residency() {
                            return Err(MondrianError::DecodeFailed {
                                asset_id: path.display().to_string(),
                                reason: format!(
                                    "required GPU-resident FFmpeg decoder setup failed: {}",
                                    hardware_decode_plan.probe.reason
                                ),
                            });
                        }
                        preview_trace(format!(
                            "[preview] compatible hardware device backends failed, fallback software: {reason}"
                        ));
                        break None;
                    }
                }
            }
        } else {
            None
        };

        let decoder = match native_decoder {
            Some(decoder) => decoder,
            None => PreviewCodec::Ffmpeg(match hardware_decoder {
                Some(decoder) => decoder,
                None => {
                    interrupt_state.set_execution_stage(PreviewDecodeExecutionStage::CodecOpen);
                    match preopened_software_decoder {
                        Some(decoder) => decoder,
                        None => preview_decode_context_from_parameters(
                            parameters,
                            software_threading,
                            stream_tb,
                            path,
                        )?
                        .decoder()
                        .video()
                        .map_err(|error| MondrianError::DecodeFailed {
                            asset_id: path.display().to_string(),
                            reason: error.to_string(),
                        })?,
                    }
                }
            }),
        };
        hardware_decode_plan.native_decode_path = decoder.native_decode_path();
        interrupt_state.set_execution_stage(PreviewDecodeExecutionStage::SessionSetup);
        let active_threading = decoder.threading();
        let threading_kind = PreviewDecodeThreadingKind::from_ffmpeg(active_threading.kind);
        let threading_count = active_threading.count;
        let decoded_surface_format = decoded_surface_format_from_pixel(decoder.format());

        let (target_width, target_height) =
            fit_target_size(decoder.width(), decoder.height(), max_width, max_height);

        // The materializer selects RGBA8 or RGBA64LE from the actual decoded
        // frame sampling. Defer construction so hardware-transfer formats and
        // decoder format changes cannot reuse a scaler with the wrong output
        // precision contract.
        let scaler = None;
        let scaler_format_contract = None;

        let frame_duration_pts = estimate_frame_duration_pts(stream_tb, stream_rate).max(1);

        Ok(Self {
            path: path.to_path_buf(),
            fingerprint,
            requested_video_stream_index,
            max_width,
            max_height,
            representation,
            backend,
            hardware_decode_request,
            hardware_decode_device_selector,
            source_color,
            field_processing,
            codec_id,
            packet_source: Some(source),
            source_parameters,
            source_stream_rate: stream_rate,
            interrupt_state,
            decoder,
            scaler,
            scaler_format_contract,
            scaler_color_contract: None,
            stream_index,
            stream_tb,
            stream_start_pts,
            frame_duration_pts,
            at_demux_origin,
            target_width,
            target_height,
            _hardware_decode_context_state: hardware_decode_context_state,
            hardware_device_context,
            threading_kind,
            threading_count,
            hardware_decode_plan,
            decoded_surface_format,
            family_native_outputs: family_native_outputs.clone(),
            session_native_outputs: PreviewNativeOutputTracker::default(),
            last_pts: None,
            duplicate_decoded_pts: None,
            last_decoded_frame: None,
            next_decoded_frame: None,
            playback_decode_window: DecodedSurfaceWindow::new(
                PREVIEW_PLAYBACK_DECODE_WINDOW_CAPACITY,
                PREVIEW_PLAYBACK_DECODE_WINDOW_BYTE_BUDGET,
            ),
            reverse_decode_window: DecodedSurfaceWindow::new(
                PREVIEW_REVERSE_DECODE_WINDOW_CAPACITY,
                PREVIEW_REVERSE_DECODE_WINDOW_BYTE_BUDGET,
            ),
            reached_eof: false,
            playback_ring: PreviewPlaybackRing::new(
                PREVIEW_PLAYBACK_SESSION_RING_CAPACITY,
                PREVIEW_PLAYBACK_SESSION_RING_BYTE_BUDGET,
            ),
            field_processor: super::field_processing::PreviewFieldProcessingSession::new(
                field_processing,
                stream_tb,
                path,
            ),
            seek_index,
        })
    }

    fn matches_decoder_contract(
        &self,
        request: &PreviewDecodeSessionOpenRequest<'_>,
        demux_worker_available: bool,
    ) -> bool {
        self.packet_source.as_ref().is_some_and(|source| {
            source.is_healthy()
                && packet_source_execution_family_matches(
                    source.is_isolated(),
                    demux_worker_available,
                )
        }) && self.path == request.path
            && request.fingerprint.authorizes_reuse()
            && self.fingerprint == request.fingerprint
            && self.requested_video_stream_index == request.video_stream_index
            && self.backend == request.backend
            && self.hardware_decode_request == request.hardware_decode_request
            && self.hardware_decode_device_selector == request.hardware_decode_device_selector
            && self
                .hardware_device_context
                .as_ref()
                .is_none_or(HwAccelDeviceContext::is_current_generation)
            && self.source_color == request.source_color
            && self.field_processing == request.field_processing
    }

    /// Rebind output materialization without retiring the source decoder.
    ///
    /// Both candidate windows and delayed fields precede output scaling.
    /// Discarding them here would leave the codec ahead of its field filter
    /// and force historical samples to seek again. Only the scaler and its
    /// materialized Playback ring depend on the output contract.
    fn rebind_output_contract(
        &mut self,
        representation: PreviewDecodeRepresentation,
        max_width: Option<u32>,
        max_height: Option<u32>,
    ) {
        if self.representation == representation
            && self.max_width == max_width
            && self.max_height == max_height
        {
            return;
        }
        let (target_width, target_height) = fit_target_size(
            self.decoder.width(),
            self.decoder.height(),
            max_width,
            max_height,
        );
        self.representation = representation;
        self.max_width = max_width;
        self.max_height = max_height;
        self.target_width = target_width;
        self.target_height = target_height;
        self.scaler = None;
        self.scaler_format_contract = None;
        self.scaler_color_contract = None;
        self.playback_ring.clear();
    }

    fn native_output_released(&self) -> bool {
        self.session_native_outputs.is_released()
    }

    fn retire_hardware_device_context(&self) {
        if let Some(device_context) = &self.hardware_device_context {
            device_context.retire_after_runtime_failure(
                "runtime video decode failure retired the hardware device context",
            );
        }
    }

    /// Restore a deterministic decode entry after cooperative cancellation.
    ///
    /// The codec allocation and immutable hardware device remain reusable, but
    /// demux/codec position cannot: cancellation may have occurred after a
    /// packet was submitted or while reordered output was only partly drained.
    /// Clearing decoded position forces indexed seek + flush unless the source
    /// still owns its untouched initial packet prefix.
    fn recover_after_cancellation(&mut self) {
        self.flush_decode_position();
        self.decoder.skip_frame(ffmpeg::codec::discard::Discard::Default);
        self.playback_ring.clear();
    }

    /// Seek and cancellation both invalidate the entire source-time cursor.
    /// A seek can retain already materialized pictures for the same output.
    fn flush_decode_position(&mut self) {
        // SAFETY: this worker exclusively owns the open decoder and calls flush
        // between codec operations.
        self.interrupt_state
            .set_execution_stage(PreviewDecodeExecutionStage::CodecFlush);
        self.decoder.flush();
        self.last_pts = None;
        self.duplicate_decoded_pts = None;
        self.last_decoded_frame = None;
        self.next_decoded_frame = None;
        self.playback_decode_window.clear();
        self.reached_eof = false;
        self.reverse_decode_window.clear();
        self.field_processor.reset();
    }

    fn decode_at(
        &mut self,
        source_sample: SourceSampleTarget,
        access_mode: PreviewDecodeAccessMode,
        adaptive_hints: PreviewDecodeAdaptiveHints,
        should_cancel: &(dyn Fn() -> bool + Send + Sync),
    ) -> Result<PreviewDecodeOutcome> {
        if should_cancel() {
            return Ok(PreviewDecodeOutcome::Canceled(
                self.interrupt_state
                    .cancellation(PreviewDecodeCancellationCheckpoint::BeforeInputOpen),
            ));
        }

        let stream_target_pts =
            source_sample_to_stream_pts(source_sample, self.stream_tb, self.stream_start_pts)
                .map_err(|reason| MondrianError::DecodeFailed {
                    asset_id: self.path.display().to_string(),
                    reason,
                })?;
        let target_pts = source_sample_to_selection_pts(
            source_sample,
            self.stream_tb,
            self.stream_start_pts,
            self.field_processor.selection_scale(),
        )
        .map_err(|reason| MondrianError::DecodeFailed {
            asset_id: self.path.display().to_string(),
            reason,
        })?;
        let policy = PreviewDecodeAccessPolicy::for_access_mode(access_mode).adapt_for_request(
            &self.seek_index,
            stream_target_pts,
            self.frame_duration_pts,
            adaptive_hints,
        );
        let decode_target_pts = policy.decode_target_pts(stream_target_pts);
        let selection_frame_duration_pts =
            self.field_processor.selection_duration_pts(self.frame_duration_pts);
        self.decoder.skip_frame(if policy.keyframe_only {
            ffmpeg::codec::discard::Discard::NonKey
        } else {
            ffmpeg::codec::discard::Discard::Default
        });
        if adaptive_hints.playback_direction == PreviewPlaybackDirection::Forward
            && !self.retains_still_predecessors(access_mode)
        {
            self.reverse_decode_window.clear();
        }

        self.interrupt_state
            .set_checkpoint(PreviewDecodeCancellationCheckpoint::CacheLookup);
        let cache_lookup_started_at = Instant::now();
        let allow_cpu_cache = !self.hardware_decode_request.prefers_gpu_residency();
        if allow_cpu_cache
            && policy.use_playback_ring
            && let Some((selected_extent, hit)) = self.playback_ring.get(target_pts)
        {
            if should_cancel() {
                return Ok(PreviewDecodeOutcome::Canceled(
                    self.interrupt_state
                        .cancellation(PreviewDecodeCancellationCheckpoint::CacheLookup)
                        .with_session_attempt(PreviewDecodeSessionDisposition::BypassedCache, 0),
                ));
            }
            return Ok(hit
                .into_playback_ring_hit(cache_lookup_started_at.elapsed())
                .with_temporal_selection(target_pts, Some(selected_extent))
                .with_access_policy(policy)
                .with_seek_index_diagnostics(
                    self.seek_index.diagnostics(),
                    PreviewSeekResolution::default(),
                )
                .with_stage_durations(PreviewDecodeStageDurations {
                    cache_lookup_us: duration_us(cache_lookup_started_at.elapsed()),
                    ..PreviewDecodeStageDurations::default()
                })
                .with_hardware_decode_plan(&self.hardware_decode_plan)
                .with_decoded_surface_format(self.decoded_surface_format)
                .into_outcome());
        }
        let cache_lookup_us = duration_us(cache_lookup_started_at.elapsed());

        let reverse_window_covers_target = adaptive_hints.playback_direction
            == PreviewPlaybackDirection::Reverse
            && self.reverse_window_covers_target(target_pts);
        let retained_selection_covers_target = [
            self.last_decoded_frame.as_ref(),
            self.next_decoded_frame.as_ref(),
        ]
        .into_iter()
        .flatten()
        .any(|candidate| candidate.extent.covers(target_pts))
            || (policy.access_mode == PreviewDecodeAccessMode::PlaybackCursor
                && self
                    .playback_decode_window
                    .values()
                    .any(|candidate| candidate.extent.covers(target_pts)));
        let should_continue_forward = retained_selection_covers_target
            || self
                .last_pts
                .map(|last| {
                    policy.can_continue_forward(
                        last,
                        target_pts,
                        selection_frame_duration_pts,
                        self.reached_eof,
                    )
                })
                .unwrap_or(false);

        // A container index is a seek locator, not proof of an independently
        // decodable packet. Seeking the first PTS can skip the initial key
        // packet's earlier DTS even when that index claims a keyframe there.
        // A pristine source already owns the initial packet prefix.
        let can_decode_origin = self.at_demux_origin && decode_target_pts == self.stream_start_pts;
        let still_hit = self.retained_still_candidates(access_mode, target_pts)?;
        let seek_performed = !(should_continue_forward
            || reverse_window_covers_target
            || still_hit.is_some()
            || can_decode_origin);
        let mut seek_resolution = PreviewSeekResolution::default();
        let mut seek_us = 0;
        if seek_performed {
            if should_cancel() {
                return Ok(PreviewDecodeOutcome::Canceled(
                    self.interrupt_state.cancellation(PreviewDecodeCancellationCheckpoint::Seek),
                ));
            }
            self.interrupt_state.set_checkpoint(PreviewDecodeCancellationCheckpoint::Seek);
            let seek_started_at = Instant::now();
            // An explicit seek can discover a closer root even when the codec
            // is warm. Recovery seeks in decode_forward still only retreat.
            let sought = self.seek_to_target(decode_target_pts, policy, true, should_cancel);
            seek_resolution = match sought {
                Ok(PreviewSeekToTarget::Complete(resolution)) => resolution,
                Ok(PreviewSeekToTarget::DirectCanceled(checkpoint)) => {
                    return Ok(PreviewDecodeOutcome::Canceled(
                        self.interrupt_state.cancellation(checkpoint),
                    ));
                }
                Ok(PreviewSeekToTarget::IsolatedCanceled(checkpoint)) => {
                    return Ok(PreviewDecodeOutcome::Canceled(
                        PreviewDecodeCancellation::isolated_demux_termination(checkpoint),
                    ));
                }
                Err(_) if should_cancel() => {
                    return Ok(PreviewDecodeOutcome::Canceled(
                        self.interrupt_state
                            .cancellation(PreviewDecodeCancellationCheckpoint::Seek),
                    ));
                }
                Err(error) => return Err(error),
            };
            seek_us = duration_us(seek_started_at.elapsed());
        }

        if should_cancel() {
            return Ok(PreviewDecodeOutcome::Canceled(
                self.interrupt_state.cancellation(PreviewDecodeCancellationCheckpoint::Codec),
            ));
        }
        let decode_started_at = Instant::now();
        let session_output_lease = PreviewDecodeSessionOutputLease::acquire(
            &self.family_native_outputs,
            &self.session_native_outputs,
        )
        .map_err(|error| MondrianError::DecodeFailed {
            asset_id: self.path.display().to_string(),
            reason: error.to_string(),
        })?;
        // A historical hit did not rewind the codec. Replacing its cursor with
        // the older pair would discard already consumed pictures, making the
        // next codec output look like an immediate successor across that gap.
        let preserve_cursor = still_hit.is_some();
        let candidates = match still_hit {
            Some(hit) => hit,
            None => {
                self.take_forward_candidates(target_pts, policy, adaptive_hints.playback_direction)?
            }
        };
        let mut result = self.decode_forward_until(
            candidates,
            decode_target_pts,
            policy,
            adaptive_hints.playback_direction,
            &session_output_lease,
            &mut seek_resolution,
            should_cancel,
        )?;
        if !preserve_cursor {
            self.last_decoded_frame = result.retained_selected_frame.take();
            self.next_decoded_frame = result.retained_next_frame.take();
        }
        if result.canceled {
            let cancellation = if result.isolated_demux_terminated {
                PreviewDecodeCancellation::isolated_demux_termination(
                    PreviewDecodeCancellationCheckpoint::PacketRead,
                )
            } else {
                self.interrupt_state.cancellation(PreviewDecodeCancellationCheckpoint::Codec)
            };
            return Ok(PreviewDecodeOutcome::Canceled(cancellation));
        }
        if let Some(frame) = result.frame {
            let frame =
                frame.with_cpu_provenance(&self.hardware_decode_plan, self.decoded_surface_format);
            // Cache the materialized picture, not this request's decode work.
            // A later request may still need to decode its successor.
            if policy.use_playback_ring
                && !matches!(frame, PreviewDecodedFramePayload::NativeGpu(_))
                && let Some(extent) = result.selected_extent
            {
                self.playback_ring.put(extent, frame.clone());
            }
            match frame {
                PreviewDecodedFramePayload::CpuRgba(frame) => {
                    let conversion_us = frame
                        .diagnostics
                        .stage_durations
                        .hardware_transfer_us
                        .saturating_add(frame.diagnostics.stage_durations.swscale_us)
                        .saturating_add(frame.diagnostics.stage_durations.rgba_copy_us);
                    let packet_decode_us =
                        duration_us(decode_started_at.elapsed()).saturating_sub(conversion_us);
                    let frame = frame
                        .with_access_mode(access_mode)
                        .with_stage_durations(PreviewDecodeStageDurations {
                            cache_lookup_us,
                            seek_us,
                            packet_decode_us,
                            ..PreviewDecodeStageDurations::default()
                        })
                        .with_decode_work(seek_performed, result.decoded_frame_count)
                        .with_temporal_selection(target_pts, result.selected_extent)
                        .with_access_policy(policy)
                        .with_forward_reused(should_continue_forward)
                        .with_seek_index_diagnostics(self.seek_index.diagnostics(), seek_resolution)
                        .with_threading(self.threading_kind, self.threading_count);
                    return Ok(PreviewDecodeOutcome::Frame(frame));
                }
                PreviewDecodedFramePayload::CpuFloat(frame) => {
                    let conversion_us = frame
                        .diagnostics
                        .stage_durations
                        .hardware_transfer_us
                        .saturating_add(frame.diagnostics.stage_durations.swscale_us)
                        .saturating_add(frame.diagnostics.stage_durations.rgba_copy_us);
                    let packet_decode_us =
                        duration_us(decode_started_at.elapsed()).saturating_sub(conversion_us);
                    let frame = frame
                        .with_access_mode(access_mode)
                        .with_stage_durations(PreviewDecodeStageDurations {
                            cache_lookup_us,
                            seek_us,
                            packet_decode_us,
                            ..PreviewDecodeStageDurations::default()
                        })
                        .with_decode_work(seek_performed, result.decoded_frame_count)
                        .with_temporal_selection(target_pts, result.selected_extent)
                        .with_access_policy(policy)
                        .with_forward_reused(should_continue_forward)
                        .with_seek_index_diagnostics(self.seek_index.diagnostics(), seek_resolution)
                        .with_threading(self.threading_kind, self.threading_count);
                    return Ok(PreviewDecodeOutcome::FloatFrame(frame));
                }
                PreviewDecodedFramePayload::CpuUnorm16(frame) => {
                    let conversion_us = frame
                        .diagnostics
                        .stage_durations
                        .hardware_transfer_us
                        .saturating_add(frame.diagnostics.stage_durations.swscale_us)
                        .saturating_add(frame.diagnostics.stage_durations.rgba_copy_us);
                    let packet_decode_us =
                        duration_us(decode_started_at.elapsed()).saturating_sub(conversion_us);
                    let frame = frame
                        .with_access_mode(access_mode)
                        .with_stage_durations(PreviewDecodeStageDurations {
                            cache_lookup_us,
                            seek_us,
                            packet_decode_us,
                            ..PreviewDecodeStageDurations::default()
                        })
                        .with_decode_work(seek_performed, result.decoded_frame_count)
                        .with_temporal_selection(target_pts, result.selected_extent)
                        .with_access_policy(policy)
                        .with_forward_reused(should_continue_forward)
                        .with_seek_index_diagnostics(self.seek_index.diagnostics(), seek_resolution)
                        .with_threading(self.threading_kind, self.threading_count);
                    return Ok(PreviewDecodeOutcome::Unorm16Frame(frame));
                }
                PreviewDecodedFramePayload::CpuYuv(frame) => {
                    let conversion_us = frame
                        .diagnostics
                        .stage_durations
                        .hardware_transfer_us
                        .saturating_add(frame.diagnostics.stage_durations.rgba_copy_us);
                    let packet_decode_us =
                        duration_us(decode_started_at.elapsed()).saturating_sub(conversion_us);
                    let frame = frame
                        .with_access_mode(access_mode)
                        .with_stage_durations(PreviewDecodeStageDurations {
                            cache_lookup_us,
                            seek_us,
                            packet_decode_us,
                            ..PreviewDecodeStageDurations::default()
                        })
                        .with_decode_work(seek_performed, result.decoded_frame_count)
                        .with_temporal_selection(target_pts, result.selected_extent)
                        .with_access_policy(policy)
                        .with_forward_reused(should_continue_forward)
                        .with_seek_index_diagnostics(self.seek_index.diagnostics(), seek_resolution)
                        .with_threading(self.threading_kind, self.threading_count);
                    return Ok(PreviewDecodeOutcome::CpuYuvFrame(frame));
                }
                PreviewDecodedFramePayload::NativeGpu(mut frame) => {
                    let mut diagnostics = frame
                        .diagnostics
                        .with_access_mode(access_mode)
                        .with_temporal_selection(target_pts, result.selected_extent);
                    diagnostics.stage_durations.accumulate(PreviewDecodeStageDurations {
                        cache_lookup_us,
                        seek_us,
                        packet_decode_us: duration_us(decode_started_at.elapsed()),
                        ..PreviewDecodeStageDurations::default()
                    });
                    diagnostics.seek_performed = seek_performed;
                    diagnostics.decoded_frame_count =
                        result.decoded_frame_count.min(u32::MAX as usize) as u32;
                    diagnostics = diagnostics.with_access_policy(policy);
                    diagnostics.forward_reused = should_continue_forward;
                    let seek_index = self.seek_index.diagnostics();
                    diagnostics.seek_index_available = seek_index.available;
                    diagnostics.seek_index_keyframes = seek_index.keyframes;
                    diagnostics.seek_index_observed_packets = seek_index.observed_packets;
                    diagnostics.seek_index_source = seek_index.source;
                    diagnostics.seek_index_used = seek_resolution.used_index;
                    diagnostics.seek_index_anchor_pts = seek_resolution.anchor_pts;
                    diagnostics.origin_restart_seek_error =
                        seek_resolution.origin_restart_seek_error;
                    diagnostics.threading_kind = self.threading_kind;
                    diagnostics.threading_count =
                        self.threading_count.min(u32::MAX as usize) as u32;
                    frame.diagnostics =
                        diagnostics.with_hardware_decode_plan(&self.hardware_decode_plan);
                    return Ok(PreviewDecodeOutcome::NativeGpuFrame(frame));
                }
            }
        }

        Err(MondrianError::DecodeFailed {
            asset_id: self.path.display().to_string(),
            reason: "no decodable frame".to_string(),
        })
    }

    fn reverse_window_covers_target(&self, target_pts: i64) -> bool {
        let mut before = None;
        let mut after = None;
        for candidate in self.reverse_decode_window.values() {
            let extent = candidate.extent;
            if extent.start_pts <= target_pts {
                if before.is_none_or(|current: DecodedTemporalExtent| {
                    extent.start_pts > current.start_pts
                }) {
                    before = Some(extent);
                }
            } else if after
                .is_none_or(|current: DecodedTemporalExtent| extent.start_pts < current.start_pts)
            {
                after = Some(extent);
            }
        }
        select_decoded_temporal_candidate(
            target_pts,
            PreviewDecodeAccessMode::PlaybackCursor,
            before,
            after,
        )
        .is_some()
    }

    fn retains_still_predecessors(&self, mode: PreviewDecodeAccessMode) -> bool {
        mode == PreviewDecodeAccessMode::RandomAccessStillFrame
            && self.hardware_decode_request == PreviewHardwareDecodeRequest::Auto
            && self.hardware_device_context.is_none()
            && !self.field_processor.requires_temporal_preroll()
    }

    fn retained_still_candidates(
        &self,
        mode: PreviewDecodeAccessMode,
        target_pts: i64,
    ) -> Result<Option<RetainedDecodedCandidateWindow>> {
        // A newly opened Still can inherit two proven software pictures,
        // never the Playback cursor. A real seek clears this window.
        if mode == PreviewDecodeAccessMode::RandomAccessStillFrame && self.last_pts.is_none() {
            let Some(hit) = self.playback_decode_window.values().find(|frame| {
                frame.extent.source.confirms_interval() && frame.extent.covers(target_pts)
            }) else {
                return Ok(None);
            };
            let mut window = RetainedDecodedCandidateWindow::new(target_pts);
            window.seed(hit.try_clone(&self.path)?);
            return Ok(Some(window));
        }
        if !self.retains_still_predecessors(mode)
            || self
                .last_decoded_frame
                .as_ref()
                .is_none_or(|last| target_pts >= last.extent.start_pts)
        {
            return Ok(None);
        }
        let stored = self.reverse_decode_window.values();
        let current = self.last_decoded_frame.iter().chain(self.next_decoded_frame.iter());
        let mut window = RetainedDecodedCandidateWindow::new(target_pts);
        let [Some(before), Some(after)] = window.retained_neighbors(stored.chain(current)) else {
            return Ok(None);
        };
        // A retained frame can prove coverage only with the original observed
        // successor. An evicted or discarded interval must go through a seek.
        if before.extent.source != PreviewTemporalExtentSource::SuccessorBoundary
            || before.extent.end_pts() != Some(after.extent.start_pts)
            || !before.extent.covers(target_pts)
        {
            return Ok(None);
        }
        window.seed(before.try_clone(self.path.as_path())?);
        window.seed(after.try_clone(self.path.as_path())?);
        Ok(Some(window))
    }

    fn observe_decoded_candidate(
        &mut self,
        candidates: &mut RetainedDecodedCandidateWindow,
        frame_pts: i64,
        frame: &ffmpeg::util::frame::video::Video,
        access_mode: PreviewDecodeAccessMode,
        playback_direction: PreviewPlaybackDirection,
    ) -> Result<()> {
        let processed = self.field_processor.push(frame_pts, frame)?;
        for frame in processed {
            self.observe_progressive_candidate(
                candidates,
                &frame,
                access_mode,
                playback_direction,
            )?;
        }
        Ok(())
    }

    fn observe_progressive_candidate(
        &mut self,
        candidates: &mut RetainedDecodedCandidateWindow,
        frame: &ffmpeg::util::frame::video::Video,
        access_mode: PreviewDecodeAccessMode,
        playback_direction: PreviewPlaybackDirection,
    ) -> Result<()> {
        let processed_pts = frame.pts().ok_or_else(|| MondrianError::DecodeFailed {
            asset_id: self.path.display().to_string(),
            reason: "field processor emitted a frame without presentation time".to_owned(),
        })?;
        let previous_pts = self.last_pts;
        let displaced = candidates.observe(
            processed_pts,
            frame,
            self.path.as_path(),
            &mut self.last_pts,
        )?;
        if access_mode == PreviewDecodeAccessMode::PlaybackCursor
            && playback_direction == PreviewPlaybackDirection::Forward
        {
            let retained =
                RetainedDecodedCandidate::retain(processed_pts, frame, self.path.as_path())?;
            let reserved_bytes = retained.reserved_bytes();
            // Drain can evict a missing predecessor just before its
            // subframe is requested. Keep proven pictures whose pixels
            // have no second owner. Admission and time selection stay exact.
            if candidates.draining_software
                && candidates.duplicate_pts().is_none()
                && let (Some(before), Some(after)) = (candidates.before(), candidates.after())
                && previous_pts.is_some_and(|p| p >= after.extent.start_pts && p < processed_pts)
                && self.playback_decode_window.values().all(|entry| {
                    Some(entry.extent.start_pts) == previous_pts
                        || entry.extent.source == PreviewTemporalExtentSource::SuccessorBoundary
                })
            {
                let ring = &mut self.playback_ring;
                self.playback_decode_window.release_duplicate(
                    processed_pts,
                    reserved_bytes,
                    1,
                    |entry| {
                        let pts = entry.extent.start_pts;
                        entry.extent.source == PreviewTemporalExtentSource::SuccessorBoundary
                            && (pts == before.extent.start_pts
                                || pts == after.extent.start_pts
                                || ring.promote_confirmed(entry.extent))
                    },
                );
            }
            if let Some(previous) = self.playback_decode_window.insert_forward(
                previous_pts,
                processed_pts,
                reserved_bytes,
                retained,
            ) {
                // A later subframe lookup checks coverage before selecting its
                // neighbors. Keep the observed boundary across output rescaling,
                // even when packet duration rounded down in the stream clock.
                previous.extent = previous.extent.with_successor(processed_pts);
                self.playback_ring.confirm_extent(previous.extent);
            }
        }
        if playback_direction == PreviewPlaybackDirection::Reverse {
            let retained =
                RetainedDecodedCandidate::retain(processed_pts, frame, self.path.as_path())?;
            let reserved_bytes = retained.reserved_bytes();
            self.reverse_decode_window.insert(processed_pts, reserved_bytes, retained);
        } else if candidates.retain_still_predecessors {
            if previous_pts.is_some_and(|pts| pts >= processed_pts) {
                self.reverse_decode_window.clear();
            } else if let Some(mut predecessor) = displaced
                && Some(predecessor.extent.start_pts) == previous_pts
            {
                // Move the existing candidate rather than retain a second
                // AVFrame. The shared window applies its existing byte cap.
                predecessor.extent = predecessor.extent.with_successor(processed_pts);
                let reserved = predecessor.reserved_bytes();
                self.reverse_decode_window.insert(
                    predecessor.extent.start_pts,
                    reserved,
                    predecessor,
                );
            }
        }
        Ok(())
    }

    fn seek_to_target(
        &mut self,
        target_pts: i64,
        policy: PreviewDecodeAccessPolicy,
        allow_nearer_locator: bool,
        should_cancel: &(dyn Fn() -> bool + Send + Sync),
    ) -> Result<PreviewSeekToTarget> {
        if self.stream_tb.denominator() <= 0 || self.stream_tb.numerator() <= 0 {
            // time_base 无效：无法计算合理的安全窗口，直接报错
            // 而非静默返回 Ok(())（静默返回会导致从文件当前位置解码，产生错误帧）
            return Err(MondrianError::DecodeFailed {
                asset_id: self.path.display().to_string(),
                reason: format!(
                    "invalid stream time_base {}/{}: cannot seek to pts={}",
                    self.stream_tb.numerator(),
                    self.stream_tb.denominator(),
                    target_pts
                ),
            });
        }

        // A first random request has not observed any packet yet. Preserve
        // evidence from the pristine prefix before a container locator can
        // skip it. The real key packet's DTS can precede the first indexed PTS.
        // This reads through the same packet owner and never materializes a
        // hidden frame or introduces a second decoding path.
        let mut probe_work_units = 0;
        if self.at_demux_origin {
            loop {
                if policy.forward_decode_budget_exhausted(probe_work_units) {
                    return Err(MondrianError::DecodeFailed {
                        asset_id: self.path.display().to_string(),
                        reason: "initial seek packet probe exhausted the forward-work budget"
                            .to_owned(),
                    });
                }
                self.at_demux_origin = false;
                self.interrupt_state
                    .set_checkpoint(PreviewDecodeCancellationCheckpoint::PacketRead);
                let source =
                    self.packet_source.as_mut().ok_or_else(|| MondrianError::DecodeFailed {
                        asset_id: self.path.display().to_string(),
                        reason: "retired decoder has no packet source".to_owned(),
                    })?;
                let packet = match source.read_next(&self.path, should_cancel)? {
                    PreviewPacketRead::Packet(packet) => packet,
                    PreviewPacketRead::End => {
                        return Err(MondrianError::DecodeFailed {
                            asset_id: self.path.display().to_string(),
                            reason: "initial seek packet probe reached EOF before video".to_owned(),
                        });
                    }
                    PreviewPacketRead::DirectCanceled => {
                        return Ok(PreviewSeekToTarget::DirectCanceled(
                            PreviewDecodeCancellationCheckpoint::PacketRead,
                        ));
                    }
                    PreviewPacketRead::IsolatedCanceled => {
                        return Ok(PreviewSeekToTarget::IsolatedCanceled(
                            PreviewDecodeCancellationCheckpoint::PacketRead,
                        ));
                    }
                };
                if should_cancel() {
                    return Ok(PreviewSeekToTarget::DirectCanceled(
                        PreviewDecodeCancellationCheckpoint::PacketRead,
                    ));
                }
                probe_work_units += 1;
                if packet.stream() == self.stream_index {
                    self.seek_index.observe_packet(&packet);
                    break;
                }
            }
        }
        // Decode dependencies include the field processor's temporal window,
        // not only codec keyframes. Seek from the preceding decode root while
        // retaining the original exact sample as the selection target. If no
        // root is known, the pristine origin is the only proven predecessor;
        // the existing work budget still bounds this decode.
        let target_pts = if self.field_processor.requires_temporal_preroll() {
            match self.seek_index.keyframe_at_or_before(target_pts) {
                Some(anchor) if anchor > self.stream_start_pts => anchor - 1,
                Some(anchor) => anchor,
                None => self.stream_start_pts,
            }
        } else {
            target_pts
        };
        let mut seek_anchor_pts = self.seek_index.keyframe_at_or_before(target_pts);
        // A distant still seek may have only an early decode root.
        // Ask the demuxer for one closer candidate, then use the same
        // verified decode-order anchor path as an ordinary exact seek.
        if allow_nearer_locator
            && policy.access_mode == PreviewDecodeAccessMode::RandomAccessStillFrame
            && policy.seek_strategy == PreviewDecodeSeekStrategy::KeyframeBefore
            && !self.field_processor.requires_temporal_preroll()
            && !policy.forward_decode_budget_exhausted(probe_work_units.saturating_add(1))
            && let Some(known) = seek_anchor_pts
            && pts_distance_to_frames(target_pts.saturating_sub(known), self.frame_duration_pts)
                > PREVIEW_EXACT_SEEK_LOCATOR_MIN_DISTANCE_FRAMES
        {
            self.interrupt_state.set_checkpoint(PreviewDecodeCancellationCheckpoint::Seek);
            let source =
                self.packet_source.as_mut().ok_or_else(|| MondrianError::DecodeFailed {
                    asset_id: self.path.display().to_string(),
                    reason: "retired decoder has no packet source".to_owned(),
                })?;
            match source.seek(
                self.stream_index,
                known,
                target_pts,
                target_pts,
                ffmpeg::ffi::AVSEEK_FLAG_BACKWARD,
                &self.path,
                should_cancel,
            )? {
                PreviewPacketSeek::Complete => {
                    self.interrupt_state
                        .set_checkpoint(PreviewDecodeCancellationCheckpoint::PacketRead);
                    match source.read_next(&self.path, should_cancel)? {
                        PreviewPacketRead::Packet(packet) => {
                            probe_work_units += 1;
                            if packet.stream() == self.stream_index
                                && let Some(anchor) =
                                    nearer_exact_seek_anchor(&packet, known, target_pts)
                            {
                                self.seek_index.observe_packet(&packet);
                                seek_anchor_pts = Some(anchor);
                            }
                        }
                        PreviewPacketRead::End => {}
                        PreviewPacketRead::DirectCanceled => {
                            return Ok(PreviewSeekToTarget::DirectCanceled(
                                PreviewDecodeCancellationCheckpoint::PacketRead,
                            ));
                        }
                        PreviewPacketRead::IsolatedCanceled => {
                            return Ok(PreviewSeekToTarget::IsolatedCanceled(
                                PreviewDecodeCancellationCheckpoint::PacketRead,
                            ));
                        }
                    }
                }
                PreviewPacketSeek::Unavailable(_) => {}
                PreviewPacketSeek::DirectCanceled => {
                    return Ok(PreviewSeekToTarget::DirectCanceled(
                        PreviewDecodeCancellationCheckpoint::Seek,
                    ));
                }
                PreviewPacketSeek::IsolatedCanceled => {
                    return Ok(PreviewSeekToTarget::IsolatedCanceled(
                        PreviewDecodeCancellationCheckpoint::Seek,
                    ));
                }
            }
            if should_cancel() {
                return Ok(PreviewSeekToTarget::DirectCanceled(
                    PreviewDecodeCancellationCheckpoint::Seek,
                ));
            }
        }

        let (min_ts, seek_target_ts, max_ts, seek_flags, mut used_anchor_pts) = match policy
            .seek_strategy
        {
            PreviewDecodeSeekStrategy::KeyframeBefore => {
                // Container indexes identify decode timestamps, not the target
                // picture's presentation timestamp. Seek the known key packet
                // itself; some demuxers otherwise land on a dependent packet
                // between that root and the requested PTS.
                let seek_target = seek_anchor_pts.unwrap_or(target_pts);
                (
                    seek_anchor_pts.unwrap_or(i64::MIN),
                    seek_target,
                    seek_target,
                    ffmpeg::ffi::AVSEEK_FLAG_BACKWARD,
                    seek_anchor_pts,
                )
            }
            PreviewDecodeSeekStrategy::BoundedAnyFrame => {
                let window_numerator = i64::try_from(policy.any_seek_window_ms).map_err(|_| {
                    MondrianError::DecodeFailed {
                        asset_id: self.path.display().to_string(),
                        reason: format!(
                            "seek window {} ms exceeds exact time range",
                            policy.any_seek_window_ms
                        ),
                    }
                })?;
                let seek_window = TimelineTime::new(window_numerator, 1_000).map_err(|error| {
                    MondrianError::DecodeFailed {
                        asset_id: self.path.display().to_string(),
                        reason: format!("invalid exact seek window: {error}"),
                    }
                })?;
                let seek_window_pts = duration_to_time_base_ticks(
                    seek_window,
                    i64::from(self.stream_tb.numerator()),
                    i64::from(self.stream_tb.denominator()),
                )
                .map_err(|reason| MondrianError::DecodeFailed {
                    asset_id: self.path.display().to_string(),
                    reason,
                })?
                .max(1);
                let window_min_ts = target_pts.saturating_sub(seek_window_pts);
                let used_anchor_pts = seek_anchor_pts.filter(|anchor| {
                    *anchor <= target_pts
                        && pts_distance_to_frames(
                            target_pts.saturating_sub(*anchor),
                            self.frame_duration_pts,
                        ) <= policy.forward_decode_budget_frames
                });
                if let Some(anchor_pts) = used_anchor_pts {
                    (
                        anchor_pts,
                        anchor_pts,
                        anchor_pts,
                        ffmpeg::ffi::AVSEEK_FLAG_BACKWARD,
                        Some(anchor_pts),
                    )
                } else {
                    (
                        window_min_ts,
                        target_pts,
                        target_pts.saturating_add(seek_window_pts),
                        ffmpeg::ffi::AVSEEK_FLAG_ANY,
                        None,
                    )
                }
            }
        };

        self.at_demux_origin = false;
        self.interrupt_state.set_checkpoint(PreviewDecodeCancellationCheckpoint::Seek);
        let source = self.packet_source.as_mut().ok_or_else(|| MondrianError::DecodeFailed {
            asset_id: self.path.display().to_string(),
            reason: "retired decoder has no packet source".to_owned(),
        })?;
        let seek = source.seek(
            self.stream_index,
            min_ts,
            seek_target_ts,
            max_ts,
            seek_flags,
            &self.path,
            should_cancel,
        )?;
        let mut origin_restart_seek_error = None;
        match seek {
            PreviewPacketSeek::DirectCanceled => {
                return Ok(PreviewSeekToTarget::DirectCanceled(
                    PreviewDecodeCancellationCheckpoint::Seek,
                ));
            }
            PreviewPacketSeek::IsolatedCanceled => {
                return Ok(PreviewSeekToTarget::IsolatedCanceled(
                    PreviewDecodeCancellationCheckpoint::Seek,
                ));
            }
            PreviewPacketSeek::Complete => {}
            PreviewPacketSeek::Unavailable(code) => {
                if !self.fingerprint.authorizes_reuse() {
                    return Err(MondrianError::DecodeFailed {
                        asset_id: self.path.display().to_string(),
                        reason: format!("seek failed with code {code}; source revision does not authorize reopening"),
                    });
                }
                let config = self
                    .packet_source
                    .take()
                    .expect("live packet source")
                    .retire_for_origin_restart(&self.path)?;
                let opened = match PreviewPacketSource::open(
                    &self.path,
                    self.fingerprint,
                    Some(self.stream_index as u32),
                    &PreviewSeekIndexCache::default(),
                    config.as_ref(),
                    None,
                    &self.interrupt_state,
                    should_cancel,
                ) {
                    Ok(opened) => opened,
                    Err(PreviewPacketSourceOpenError::DirectCanceled) => {
                        return Ok(PreviewSeekToTarget::DirectCanceled(
                            PreviewDecodeCancellationCheckpoint::InputOpen,
                        ))
                    }
                    Err(PreviewPacketSourceOpenError::IsolatedCanceled(checkpoint)) => {
                        return Ok(PreviewSeekToTarget::IsolatedCanceled(checkpoint))
                    }
                    Err(PreviewPacketSourceOpenError::Failed(error)) => return Err(error),
                };
                if opened.stream_index != self.stream_index
                    || opened.stream_tb != self.stream_tb
                    || opened.stream_start_pts != self.stream_start_pts
                    || opened.parameters.id() != self.codec_id
                {
                    return Err(MondrianError::DecodeFailed {
                        asset_id: self.path.display().to_string(),
                        reason: "reopened origin contradicts the bound stream contract".to_owned(),
                    });
                }
                self.packet_source = Some(opened.source);
                self.at_demux_origin = true;
                used_anchor_pts = None;
                origin_restart_seek_error = Some(code);
            }
        }
        self.flush_decode_position();
        Ok(PreviewSeekToTarget::Complete(PreviewSeekResolution {
            used_index: used_anchor_pts.is_some(),
            anchor_pts: used_anchor_pts,
            probe_work_units,
            origin_restart_seek_error,
        }))
    }

    fn take_forward_candidates(
        &mut self,
        target_pts: i64,
        policy: PreviewDecodeAccessPolicy,
        playback_direction: PreviewPlaybackDirection,
    ) -> Result<RetainedDecodedCandidateWindow> {
        let mut candidates = RetainedDecodedCandidateWindow::new(target_pts);
        let retained_windows = (playback_direction == PreviewPlaybackDirection::Reverse)
            .then_some(&self.reverse_decode_window)
            .into_iter()
            .chain(
                (policy.access_mode == PreviewDecodeAccessMode::PlaybackCursor)
                    .then_some(&self.playback_decode_window),
            );
        // Compare borrowed metadata first, then retain only the two candidates
        // that the window can use.
        for retained in candidates
            .retained_neighbors(retained_windows.flat_map(DecodedSurfaceWindow::values))
            .into_iter()
            .flatten()
        {
            candidates.seed(retained.try_clone(self.path.as_path())?);
        }
        for retained in [
            self.last_decoded_frame.take(),
            self.next_decoded_frame.take(),
        ]
        .into_iter()
        .flatten()
        {
            // When the cursor moves, its proven successor can lose its
            // last reference. Exchange it for a duplicate of the new
            // selection. Leave the two handoff pictures untouched.
            if self.reached_eof
                && policy.access_mode == PreviewDecodeAccessMode::PlaybackCursor
                && playback_direction == PreviewPlaybackDirection::Forward
                && self.hardware_decode_request == PreviewHardwareDecodeRequest::Auto
                && self.hardware_device_context.is_none()
                && !self.field_processor.requires_temporal_preroll()
                && !candidates.would_retain(retained.extent.start_pts)
                && retained.extent.source == PreviewTemporalExtentSource::SuccessorBoundary
                && self.playback_ring.confirmed_pixels(retained.extent).is_none()
                && let Some(current) = candidates.before()
                && current.extent.source == PreviewTemporalExtentSource::SuccessorBoundary
                && current.extent.covers(target_pts)
            {
                self.playback_decode_window.restore_older(
                    retained.extent.start_pts,
                    retained.reserved_bytes(),
                    retained,
                    |entry| entry.extent == current.extent,
                );
                continue;
            }
            candidates.seed(retained);
        }
        Ok(candidates)
    }

    fn decode_forward_until(
        &mut self,
        mut candidates: RetainedDecodedCandidateWindow,
        stream_target_pts: i64,
        policy: PreviewDecodeAccessPolicy,
        playback_direction: PreviewPlaybackDirection,
        session_output_lease: &PreviewDecodeSessionOutputLease,
        seek_resolution: &mut PreviewSeekResolution,
        should_cancel: &(dyn Fn() -> bool + Send + Sync),
    ) -> Result<PreviewDecodeForwardResult> {
        let interrupt_state = Arc::clone(&self.interrupt_state);
        interrupt_state.set_checkpoint(PreviewDecodeCancellationCheckpoint::Codec);
        let target_pts = candidates.target_pts;
        candidates.duplicate_pts = self.duplicate_decoded_pts;
        let mut frames_decoded: usize = 0;
        let mut video_packets_submitted: usize = seek_resolution.probe_work_units;
        let mut awaiting_seek_root = seek_resolution.anchor_pts.is_some();
        let mut non_reference_discard_until_pts = exact_seek_non_reference_discard_until_pts(
            policy,
            stream_target_pts,
            self.frame_duration_pts,
        );
        if self.retains_still_predecessors(policy.access_mode)
            && seek_resolution
                .anchor_pts
                .zip(non_reference_discard_until_pts)
                .is_some_and(|(anchor, full_decode_start)| anchor >= full_decode_start)
        {
            // This seek begins inside the ordinary full-decode preroll.
            // Keep its presentation prefix complete before saving intervals.
            non_reference_discard_until_pts = None;
            candidates.retain_still_predecessors = true;
        }
        self.decoder.skip_frame(
            non_reference_discard_until_pts
                .map_or(ffmpeg::codec::discard::Discard::Default, |_| {
                    ffmpeg::codec::discard::Discard::NonReference
                }),
        );
        let selection_scale = self.field_processor.selection_scale();
        let exact_select_distance_pts = self
            .field_processor
            .selection_duration_pts(self.frame_duration_pts)
            .saturating_mul(2)
            .max(1)
            .min(
                seconds_to_stream_pts(PREVIEW_MAX_SELECT_DISTANCE_SECS, self.stream_tb)
                    .saturating_mul(selection_scale)
                    .max(1),
            );
        let max_select_distance_pts = if policy.keyframe_only {
            self.seek_index
                .adjacent_keyframe_radius(stream_target_pts)
                .map(|radius| radius.saturating_mul(selection_scale))
                .unwrap_or(exact_select_distance_pts)
                .max(exact_select_distance_pts)
        } else {
            exact_select_distance_pts
        };
        let choose_and_convert = |session: &mut Self,
                                  candidates: &RetainedDecodedCandidateWindow|
         -> Result<
            Option<(
                DecodedTemporalExtent,
                PreviewDecodedFramePayload,
                RetainedDecodedCandidate,
            )>,
        > {
            if should_cancel() {
                return Ok(None);
            }
            let path = session.path.as_path();
            let before = candidates.before();
            let after = candidates.after();
            let before_extent = before.map(|candidate| candidate.extent);
            let after_extent = after.map(|candidate| candidate.extent);
            if duration_only_selection_is_unconfirmed(
                target_pts,
                policy.access_mode,
                before_extent,
                after_extent,
            ) {
                return Ok(None);
            }
            let Some((candidate, selected_extent)) = select_decoded_temporal_candidate(
                target_pts,
                policy.access_mode,
                before_extent,
                after_extent,
            ) else {
                return Ok(None);
            };
            let selected_frame = match candidate {
                DecodedTemporalCandidate::Before => before.map(|candidate| candidate.frame.frame()),
                DecodedTemporalCandidate::After => after.map(|candidate| candidate.frame.frame()),
            }
            .ok_or_else(|| MondrianError::DecodeFailed {
                asset_id: path.display().to_string(),
                reason: "temporal selector lost its retained decoded-frame candidate".to_owned(),
            })?;

            if !decoded_temporal_candidate_within_selection_distance(
                selected_extent,
                target_pts,
                max_select_distance_pts,
            ) {
                return Ok(None);
            }

            if should_cancel() {
                return Ok(None);
            }
            let retained_selected_frame = RetainedDecodedCandidate {
                extent: selected_extent,
                frame: RetainedDecodedFrame::retain(selected_frame, path)?,
            };
            // A subframe can miss the ring until decoding proves its boundary.
            // Only reuse pixels after exact selection, retaining the new cursor
            // and accounting for all packets decoded to establish that proof.
            if policy.use_playback_ring
                && playback_direction == PreviewPlaybackDirection::Forward
                && !session.hardware_decode_request.prefers_gpu_residency()
                && let Some(frame) = session.playback_ring.confirmed_pixels(selected_extent)
            {
                return Ok(Some((selected_extent, frame, retained_selected_frame)));
            }
            interrupt_state
                .set_checkpoint(PreviewDecodeCancellationCheckpoint::FrameMaterialization);
            let frame = materialize_decoded_frame_with_session_output_lease(
                selected_frame,
                session.representation,
                &mut session.hardware_decode_plan,
                &mut session.scaler,
                &mut session.scaler_format_contract,
                &mut session.scaler_color_contract,
                session.target_width,
                session.target_height,
                path,
                session.source_color,
                session_output_lease.clone(),
            )?;
            Ok(Some((selected_extent, frame, retained_selected_frame)))
        };

        let retained_selection_is_exact = retained_selection_is_exact_and_confirmed(
            target_pts,
            policy.access_mode,
            candidates.before().map(|candidate| candidate.extent),
            candidates.after().map(|candidate| candidate.extent),
        );
        if retained_selection_is_exact {
            self.duplicate_decoded_pts = candidates.duplicate_pts();
            candidates.validate_exact_ordering(self.path.as_path(), policy.access_mode)?;
            // A retained surface can predate drain. Preserve the proven end
            // at an exact start without changing which requests take this path.
            candidates.confirm_terminal_duration(self.reached_eof, self.last_pts);
            let selection = choose_and_convert(self, &candidates)?;
            if should_cancel() {
                return Ok(PreviewDecodeForwardResult::canceled(frames_decoded));
            }
            let Some((selected_extent, frame, retained_selected_frame)) = selection else {
                return Err(MondrianError::DecodeFailed {
                    asset_id: self.path.display().to_string(),
                    reason:
                        "exact retained temporal candidate could not be materialized consistently"
                            .to_owned(),
                });
            };
            return Ok(PreviewDecodeForwardResult::frame(
                frame,
                selected_extent,
                retained_selected_frame,
                candidates.take_successor(selected_extent),
                frames_decoded,
            ));
        }

        // A prior forward request may have returned as soon as it found its
        // target while the frame-threaded decoder still held reordered output.
        // Consume that output before submitting another packet: FFmpeg requires
        // callers to receive frames after AVERROR(EAGAIN), and the retained
        // frames are also the best candidates for the next playback position.
        while let DecodedVideoReceive::Frame(decoded) =
            receive_decoded_video_frame(&mut self.decoder, &interrupt_state, self.path.as_path())?
        {
            if should_cancel() {
                return Ok(PreviewDecodeForwardResult::canceled(frames_decoded));
            }
            frames_decoded += 1;
            if let Some(frame_pts) = decoded.pts {
                self.observe_decoded_candidate(
                    &mut candidates,
                    frame_pts,
                    &decoded.frame,
                    policy.access_mode,
                    playback_direction,
                )?;
            }
        }

        // Selection happens only after FFmpeg's complete ready queue reaches
        // EAGAIN. A first future frame cannot hide a later ready frame with a
        // smaller PTS, and duplicate PTS evidence is visible before exact
        // publication is considered.
        self.duplicate_decoded_pts = candidates.duplicate_pts();
        candidates.validate_exact_ordering(self.path.as_path(), policy.access_mode)?;
        if let Some((selected_extent, frame, retained_selected_frame)) =
            choose_and_convert(self, &candidates)?
        {
            if should_cancel() {
                return Ok(PreviewDecodeForwardResult::canceled(frames_decoded));
            }
            return Ok(PreviewDecodeForwardResult::frame(
                frame,
                selected_extent,
                retained_selected_frame,
                candidates.take_successor(selected_extent),
                frames_decoded,
            ));
        }

        loop {
            interrupt_state.set_checkpoint(PreviewDecodeCancellationCheckpoint::PacketRead);
            self.at_demux_origin = false;
            let source =
                self.packet_source.as_mut().ok_or_else(|| MondrianError::DecodeFailed {
                    asset_id: self.path.display().to_string(),
                    reason: "retired decoder has no packet source".to_owned(),
                })?;
            let packet = match source.read_next(&self.path, should_cancel)? {
                PreviewPacketRead::Packet(packet) => packet,
                PreviewPacketRead::End => break,
                PreviewPacketRead::DirectCanceled => {
                    return Ok(PreviewDecodeForwardResult::canceled(frames_decoded));
                }
                PreviewPacketRead::IsolatedCanceled => {
                    return Ok(PreviewDecodeForwardResult::isolated_demux_canceled(
                        frames_decoded,
                    ));
                }
            };
            interrupt_state.set_checkpoint(PreviewDecodeCancellationCheckpoint::Codec);
            if should_cancel() {
                return Ok(PreviewDecodeForwardResult::canceled(frames_decoded));
            }
            if packet.stream() != self.stream_index {
                continue;
            }
            self.seek_index.observe_packet(&packet);
            if policy.forward_decode_budget_exhausted(forward_decode_work_units(
                frames_decoded,
                video_packets_submitted,
            )) {
                break;
            }

            // Some demuxers mark byte-location index entries as keyframes
            // without inspecting the picture. Validate the actual first packet
            // before admitting the root. A real key packet can also present
            // after the target (HEVC CRA leading pictures need the prior GOP).
            // Every retreat is strictly earlier and spends the existing budget.
            let missing_key_root = awaiting_seek_root && !packet.is_key();
            let root_presents_after_target = !policy.keyframe_only
                && frames_decoded == 0
                && candidates.before().is_none()
                && packet.is_key()
                && packet.pts().is_some_and(|pts| pts > stream_target_pts);
            if missing_key_root || root_presents_after_target {
                let earlier = seek_resolution
                    .anchor_pts
                    .and_then(|anchor| anchor.checked_sub(1))
                    .and_then(|before| self.seek_index.keyframe_at_or_before(before));
                if let Some(earlier) = earlier {
                    video_packets_submitted = video_packets_submitted.saturating_add(1);
                    match self.seek_to_target(earlier, policy, false, should_cancel)? {
                        PreviewSeekToTarget::Complete(resolution) => *seek_resolution = resolution,
                        PreviewSeekToTarget::DirectCanceled(_) => {
                            return Ok(PreviewDecodeForwardResult::canceled(frames_decoded));
                        }
                        PreviewSeekToTarget::IsolatedCanceled(_) => {
                            return Ok(PreviewDecodeForwardResult::isolated_demux_canceled(
                                frames_decoded,
                            ));
                        }
                    }
                    awaiting_seek_root = true;
                    continue;
                } else if missing_key_root {
                    return Err(MondrianError::DecodeFailed {
                        asset_id: self.path.display().to_string(),
                        reason: format!(
                            "container seek anchor {:?} did not land on a key packet; no earlier decode root is known",
                            seek_resolution.anchor_pts
                        ),
                    });
                }
            }
            awaiting_seek_root = false;

            if non_reference_discard_until_pts.is_some_and(|switch_pts| {
                packet
                    .pts()
                    .or_else(|| packet.dts())
                    .is_none_or(|packet_pts| packet_pts >= switch_pts)
            }) {
                self.decoder.skip_frame(ffmpeg::codec::discard::Discard::Default);
                non_reference_discard_until_pts = None;
            }

            interrupt_state.set_execution_stage(PreviewDecodeExecutionStage::CodecSendInput);
            self.decoder.send_packet(&packet).map_err(|e| MondrianError::DecodeFailed {
                asset_id: self.path.display().to_string(),
                reason: e.to_string(),
            })?;
            video_packets_submitted = video_packets_submitted.saturating_add(1);

            while let DecodedVideoReceive::Frame(decoded) = receive_decoded_video_frame(
                &mut self.decoder,
                &interrupt_state,
                self.path.as_path(),
            )? {
                if should_cancel() {
                    return Ok(PreviewDecodeForwardResult::canceled(frames_decoded));
                }
                frames_decoded += 1;
                if let Some(frame_pts) = decoded.pts {
                    self.observe_decoded_candidate(
                        &mut candidates,
                        frame_pts,
                        &decoded.frame,
                        policy.access_mode,
                        playback_direction,
                    )?;
                }
            }

            self.duplicate_decoded_pts = candidates.duplicate_pts();
            candidates.validate_exact_ordering(self.path.as_path(), policy.access_mode)?;
            if let Some((selected_extent, frame, retained_selected_frame)) =
                choose_and_convert(self, &candidates)?
            {
                if should_cancel() {
                    return Ok(PreviewDecodeForwardResult::canceled(frames_decoded));
                }
                return Ok(PreviewDecodeForwardResult::frame(
                    frame,
                    selected_extent,
                    retained_selected_frame,
                    candidates.take_successor(selected_extent),
                    frames_decoded,
                ));
            }

            if policy.forward_decode_budget_exhausted(forward_decode_work_units(
                frames_decoded,
                video_packets_submitted,
            )) {
                break;
            }
        }

        if !self.reached_eof
            && !policy.forward_decode_budget_exhausted(forward_decode_work_units(
                frames_decoded,
                video_packets_submitted,
            ))
        {
            if should_cancel() {
                return Ok(PreviewDecodeForwardResult::canceled(frames_decoded));
            }
            interrupt_state.set_execution_stage(PreviewDecodeExecutionStage::CodecSendInput);
            self.decoder.send_eof().map_err(|e| MondrianError::DecodeFailed {
                asset_id: self.path.display().to_string(),
                reason: e.to_string(),
            })?;

            candidates.draining_software = self.hardware_decode_request
                == PreviewHardwareDecodeRequest::Auto
                && self.hardware_device_context.is_none()
                && !self.field_processor.requires_temporal_preroll()
                && policy.use_playback_ring;
            loop {
                let decoded = match receive_decoded_video_frame(
                    &mut self.decoder,
                    &interrupt_state,
                    self.path.as_path(),
                )? {
                    DecodedVideoReceive::Frame(frame) => frame,
                    DecodedVideoReceive::EndOfStream => break,
                    DecodedVideoReceive::NeedInput => {
                        return Err(MondrianError::DecodeFailed {
                            asset_id: self.path.display().to_string(),
                            reason: "preview decoder requested input after drain".to_owned(),
                        });
                    }
                };
                if should_cancel() {
                    return Ok(PreviewDecodeForwardResult::canceled(frames_decoded));
                }
                frames_decoded += 1;
                if let Some(frame_pts) = decoded.pts {
                    self.observe_decoded_candidate(
                        &mut candidates,
                        frame_pts,
                        &decoded.frame,
                        policy.access_mode,
                        playback_direction,
                    )?;
                }
            }

            for frame in self.field_processor.flush()? {
                self.observe_progressive_candidate(
                    &mut candidates,
                    &frame,
                    policy.access_mode,
                    playback_direction,
                )?;
            }

            self.reached_eof = true;
        }

        self.duplicate_decoded_pts = candidates.duplicate_pts();
        candidates.validate_exact_ordering(self.path.as_path(), policy.access_mode)?;
        candidates.confirm_terminal_duration(self.reached_eof, self.last_pts);
        if let Some((selected_extent, frame, retained_selected_frame)) =
            choose_and_convert(self, &candidates)?
        {
            if should_cancel() {
                return Ok(PreviewDecodeForwardResult::canceled(frames_decoded));
            }
            return Ok(PreviewDecodeForwardResult::frame(
                frame,
                selected_extent,
                retained_selected_frame,
                candidates.take_successor(selected_extent),
                frames_decoded,
            ));
        }

        if should_cancel() {
            return Ok(PreviewDecodeForwardResult::canceled(frames_decoded));
        }
        if self.reached_eof && policy.access_mode != PreviewDecodeAccessMode::ScrubCursor {
            let selected_extent = candidates.before().map(|candidate| candidate.extent);
            return Err(MondrianError::DecodeTemporalMismatch {
                asset_id: self.path.display().to_string(),
                access_mode: policy.access_mode.as_str().to_owned(),
                requested_pts: Some(target_pts),
                selected_pts: selected_extent.map(|extent| extent.start_pts),
                selected_duration_pts: selected_extent.and_then(|extent| extent.duration_pts),
            });
        }
        let forward_decode_work_units =
            forward_decode_work_units(frames_decoded, video_packets_submitted);
        if policy.forward_decode_budget_exhausted(forward_decode_work_units) {
            return Err(MondrianError::DecodeBudgetExhausted {
                asset_id: self.path.display().to_string(),
                access_mode: policy.access_mode.as_str().to_owned(),
                decoded_frames: forward_decode_work_units as u64,
                budget_frames: policy.forward_decode_budget_frames as u64,
                target_pts,
            });
        }

        Ok(PreviewDecodeForwardResult::empty(frames_decoded))
    }
}

pub(super) fn nearer_exact_seek_anchor(
    packet: &ffmpeg::Packet,
    known: i64,
    target: i64,
) -> Option<i64> {
    let presentation = packet.pts()?;
    let anchor = packet.dts().unwrap_or(presentation);
    (packet.is_key() && presentation <= target && anchor > known && anchor <= target)
        .then_some(anchor)
}

pub(super) fn exact_seek_non_reference_discard_until_pts(
    policy: PreviewDecodeAccessPolicy,
    target_pts: i64,
    frame_duration_pts: i64,
) -> Option<i64> {
    (policy.access_mode == PreviewDecodeAccessMode::RandomAccessStillFrame
        && !policy.keyframe_only
        && policy.seek_strategy == PreviewDecodeSeekStrategy::KeyframeBefore)
        .then(|| {
            target_pts.saturating_sub(
                frame_duration_pts
                    .max(1)
                    .saturating_mul(PREVIEW_EXACT_SEEK_FULL_DECODE_PREROLL_FRAMES),
            )
        })
}

pub(super) fn forward_decode_work_units(
    frames_decoded: usize,
    video_packets_submitted: usize,
) -> usize {
    frames_decoded.max(video_packets_submitted)
}

pub(super) fn decode_preview_frame_outcome(
    request: PreviewDecodeRequest<'_>,
    should_cancel: PreviewDecodeCancelProbe,
) -> Result<PreviewDecodeOutcome> {
    THREAD_PREVIEW_DECODE_CONTEXT.with(|context| {
        let mut context = context.borrow_mut();
        let execution_observer = context.execution_observer.clone();
        let resources = context.resources.clone();
        let decoder_thread_limit = context.decoder_thread_limit;
        let _execution = execution_observer.begin_request();
        decode_preview_frame_outcome_in_sessions(
            &mut context.sessions,
            &execution_observer,
            request,
            &resources,
            None,
            decoder_thread_limit,
            should_cancel,
        )
    })
}

fn decode_preview_frame_outcome_in_sessions(
    sessions: &mut PreviewDecodeSessions,
    execution_observer: &PreviewDecodeExecutionObserver,
    request: PreviewDecodeRequest<'_>,
    resources: &PreviewDecodeWorkerResources,
    demux_worker: Option<&PreviewDemuxWorkerConfig>,
    decoder_thread_limit: Option<usize>,
    should_cancel: PreviewDecodeCancelProbe,
) -> Result<PreviewDecodeOutcome> {
    let PreviewDecodeRequest {
        path,
        video_stream_index,
        source_sample,
        max_width,
        max_height,
        representation,
        access_mode,
        fingerprint,
        adaptive_hints,
        hardware_decode_request,
        hardware_decode_device_selector,
        source_color,
        field_processing,
        camera_raw,
        still_image,
    } = request;
    let started_at = Instant::now();
    if should_cancel() {
        return Ok(PreviewDecodeOutcome::Canceled(
            PreviewDecodeCancellation::cooperative(
                PreviewDecodeCancellationCheckpoint::BeforeInputOpen,
            ),
        ));
    }
    ensure_ffmpeg_initialized(path)?;
    // A caller-supplied complete revision authorized the request's probe,
    // color contract, and cache identity. Recheck it at the execution worker
    // before either the dedicated RAW Adapter or a reusable decoder Session
    // can execute under stale source semantics.
    let fingerprint = resolve_preview_execution_fingerprint(path, fingerprint)?;
    if let Some(camera_raw) = camera_raw {
        if representation.is_native_surface() || representation.is_compact_cpu_yuv() {
            return Err(MondrianError::DecodeFailed {
                asset_id: path.display().to_string(),
                reason: "camera RAW execution requires CPU scene-linear float output".to_owned(),
            });
        }
        if source_color.color_space() != Some(mondrian_core::ColorSpace::LinearRec709) {
            return Err(MondrianError::DecodeFailed {
                asset_id: path.display().to_string(),
                reason: format!(
                    "camera RAW execution requires LinearRec709 source identity, got {:?}",
                    source_color.color_space()
                ),
            });
        }
        match crate::camera_raw::decode_camera_raw_frame(
            path,
            video_stream_index,
            max_width,
            max_height,
            camera_raw,
            should_cancel.as_ref(),
        ) {
            Ok(frame) => {
                let frame = frame.with_access_mode(access_mode).with_elapsed(started_at.elapsed());
                return finalize_preview_decode_outcome(
                    path,
                    fingerprint,
                    PreviewDecodeOutcome::FloatFrame(frame),
                );
            }
            Err(_) if should_cancel() => {
                return Ok(PreviewDecodeOutcome::Canceled(
                    PreviewDecodeCancellation::cooperative(
                        PreviewDecodeCancellationCheckpoint::PacketRead,
                    ),
                ));
            }
            Err(error) => return Err(error),
        }
    }
    let backend = preview_decode_backend();
    let open_request = PreviewDecodeSessionOpenRequest {
        path,
        fingerprint,
        video_stream_index,
        max_width,
        max_height,
        representation,
        access_mode,
        backend,
        hardware_decode_request,
        hardware_decode_device_selector,
        source_color,
        field_processing,
        decoder_thread_limit,
    };
    let residency_config = resources.session_residency_config();
    let output_lease_wait_started_at = Instant::now();
    let selected_slot = loop {
        if still_image {
            if representation.is_native_surface() || representation.is_compact_cpu_yuv() {
                return Err(MondrianError::DecodeFailed {
                    asset_id: path.display().to_string(),
                    reason: "single-image source requires CPU RGBA residency".to_owned(),
                });
            }
            break PreviewDecodeSessionSlot::CpuStill;
        }
        let available = if access_mode == PreviewDecodeAccessMode::PlaybackCursor {
            sessions.available_playback_slot(
                residency_config.max_playback_sessions_per_worker(),
                |session| session.matches_decoder_contract(&open_request, demux_worker.is_some()),
            )
        } else {
            sessions.available_slot(
                access_mode,
                hardware_decode_request,
                residency_config.max_interactive_sessions_per_worker(),
                |session| session.matches_decoder_contract(&open_request, demux_worker.is_some()),
            )
        };
        if let Some(slot) = available {
            break slot;
        }
        execution_observer.publish_stage(PreviewDecodeExecutionStage::OutputLeaseWait);
        if should_cancel() {
            return Ok(PreviewDecodeOutcome::Canceled(
                PreviewDecodeCancellation::cooperative(
                    PreviewDecodeCancellationCheckpoint::OutputLease,
                ),
            ));
        }
        // Native-output release is driven by the UI-independent result pump,
        // Frame Store generation release, and renderer copy fence. Keep the
        // worker responsive to latest-wins cancellation while those owners run.
        std::thread::sleep(Duration::from_micros(250));
    };
    let output_lease_wait_us = duration_us(output_lease_wait_started_at.elapsed());
    let reuses_decoder = sessions.slot_mut(selected_slot).as_ref().is_some_and(|session| {
        session.matches_decoder_contract(&open_request, demux_worker.is_some())
    });
    let retained_source = if reuses_decoder {
        None
    } else {
        sessions.take_retired_source(&open_request, demux_worker.is_some())
    };
    let new_slot = usize::from(sessions.slot_mut(selected_slot).is_none());
    let idle_capacity = residency_config
        .source_capacity()
        .saturating_sub(sessions.resident_session_count().saturating_add(new_slot));
    sessions.trim_retired_sources(idle_capacity);
    let outcome: Result<PreviewDecodeOutcome> = {
        let slot = sessions.slot_mut(selected_slot);
        let mut session_open_us = 0;

        if should_cancel() {
            return Ok(PreviewDecodeOutcome::Canceled(
                PreviewDecodeCancellation::cooperative(
                    PreviewDecodeCancellationCheckpoint::BeforeInputOpen,
                ),
            ));
        }
        let had_session = slot.is_some();
        let current_match = slot
            .as_ref()
            .map(|session| session.matches_decoder_contract(&open_request, demux_worker.is_some()))
            .unwrap_or(false);
        let session_disposition = if current_match {
            PreviewDecodeSessionDisposition::Reused
        } else if had_session {
            PreviewDecodeSessionDisposition::Replaced
        } else {
            PreviewDecodeSessionDisposition::Opened
        };

        if !current_match {
            // A changed source or decode contract cannot reuse this decoder.
            // Release its DPB/surface pool before opening the replacement so
            // incompatible hardware pools never overlap.
            if slot.is_some() {
                execution_observer.publish_stage(PreviewDecodeExecutionStage::SessionRetire);
                *slot = None;
            }
            execution_observer.publish_stage(PreviewDecodeExecutionStage::SessionSetup);
            let open_started_at = Instant::now();
            let interrupt_state = Arc::new(PreviewDecodeInterruptState::with_execution_observer(
                execution_observer.clone(),
            ));
            let _interrupt_guard = interrupt_state.install(Arc::clone(&should_cancel));
            let opened = PreviewDecodeSession::open(
                open_request,
                resources,
                demux_worker,
                should_cancel.as_ref(),
                Arc::clone(&interrupt_state),
                retained_source,
            );
            *slot = match opened {
                Ok(mut session) => {
                    if !still_image
                        && access_mode == PreviewDecodeAccessMode::RandomAccessStillFrame
                        && let Ok(mut retirement) = resources.session_retirement.try_lock()
                        && let Some(tail) = retirement.take()
                    {
                        tail.offer_to(&mut session);
                    }
                    Some(session)
                }
                Err(PreviewPacketSourceOpenError::DirectCanceled) => {
                    let session_open_us = duration_us(open_started_at.elapsed());
                    return Ok(PreviewDecodeOutcome::Canceled(
                        interrupt_state
                            .cancellation(PreviewDecodeCancellationCheckpoint::InputOpen)
                            .with_session_attempt(session_disposition, session_open_us),
                    ));
                }
                Err(PreviewPacketSourceOpenError::IsolatedCanceled(checkpoint)) => {
                    let session_open_us = duration_us(open_started_at.elapsed());
                    return Ok(PreviewDecodeOutcome::Canceled(
                        PreviewDecodeCancellation::isolated_demux_termination(checkpoint)
                            .with_session_attempt(session_disposition, session_open_us),
                    ));
                }
                Err(PreviewPacketSourceOpenError::Failed(error)) => return Err(error),
            };
            session_open_us = duration_us(open_started_at.elapsed());
        }

        let Some(session) = slot.as_mut() else {
            return Err(MondrianError::DecodeFailed {
                asset_id: path.display().to_string(),
                reason: "preview decoder Session was unavailable after successful setup".to_owned(),
            });
        };
        session.rebind_output_contract(representation, max_width, max_height);
        let interrupt_state = Arc::clone(&session.interrupt_state);
        let _interrupt_guard = interrupt_state.install(Arc::clone(&should_cancel));
        let mut external_process_us = 0;
        let external_hardware_decode_plan = PreviewHardwareDecodePlan::resolve(
            hardware_decode_request,
            access_mode,
            PreviewDecodeBackend::ExternalFfmpegCpuRgba,
            session.codec_id,
            hardware_decode_device_selector,
        );

        // The optional external helper publishes only RGBA. It cannot satisfy
        // a compact-plane cache/session identity without changing its physical
        // residency contract, so that representation remains in-process.
        if !representation.is_compact_cpu_yuv()
            && preview_external_ffmpeg_cpu_rgba_enabled(access_mode)
        {
            interrupt_state.set_checkpoint(PreviewDecodeCancellationCheckpoint::ExternalProcess);
            if should_cancel() {
                return Ok(PreviewDecodeOutcome::Canceled(
                    interrupt_state
                        .cancellation(PreviewDecodeCancellationCheckpoint::ExternalProcess)
                        .with_session_attempt(session_disposition, session_open_us),
                ));
            }
            let external_started_at = Instant::now();
            if let Some(result) = try_decode_with_external_ffmpeg_cpu_rgba(
                path,
                video_stream_index,
                source_sample,
                session.stream_tb,
                session.target_width,
                session.target_height,
                source_color,
                session.decoder.format(),
                session.decoder.color_space(),
                session.decoder.color_range(),
                should_cancel.as_ref(),
            ) {
                external_process_us = duration_us(external_started_at.elapsed());
                match result {
                    Ok(Some(frame)) => {
                        if should_cancel() {
                            return Ok(PreviewDecodeOutcome::Canceled(
                                interrupt_state
                                    .cancellation(
                                        PreviewDecodeCancellationCheckpoint::ExternalProcess,
                                    )
                                    .with_session_attempt(session_disposition, session_open_us),
                            ));
                        }
                        let frame = frame
                            .with_access_mode(access_mode)
                            .with_seek_strategy(
                                PreviewDecodeAccessPolicy::for_access_mode(access_mode)
                                    .seek_strategy,
                            )
                            .with_session_disposition(session_disposition)
                            .with_stage_durations(PreviewDecodeStageDurations {
                                session_open_us,
                                output_lease_wait_us,
                                external_process_us,
                                ..PreviewDecodeStageDurations::default()
                            })
                            .with_hardware_decode_plan(&external_hardware_decode_plan)
                            .with_elapsed(started_at.elapsed());
                        if external_exact_frame_is_publishable(path, &frame)? {
                            return finalize_preview_decode_outcome(
                                path,
                                fingerprint,
                                PreviewDecodeOutcome::Frame(frame),
                            );
                        }
                        // Rawvideo stdout proves raster bytes only. Without a
                        // selected stream PTS and presentation extent it cannot
                        // satisfy deterministic Still semantics, so discard it
                        // and continue through the in-process exact decoder.
                        preview_trace(
                            "[preview] external ffmpeg still lacks exact temporal evidence; fallback in-process"
                                .to_owned(),
                        );
                    }
                    Ok(None) => {
                        return Ok(PreviewDecodeOutcome::Canceled(
                            interrupt_state
                                .cancellation(PreviewDecodeCancellationCheckpoint::ExternalProcess)
                                .with_session_attempt(session_disposition, session_open_us),
                        ));
                    }
                    Err(err) => {
                        admit_external_decode_recovery(err)?;
                    }
                }
            }
        }

        let mut outcome = match session.decode_at(
            source_sample,
            access_mode,
            adaptive_hints,
            should_cancel.as_ref(),
        ) {
            Ok(outcome) => outcome,
            Err(error) => {
                // A failed send/receive/materialization contract cannot leave
                // mutable demux, codec, DPB, or device state eligible for the
                // next request. Retire this device generation from new
                // acquisitions while existing Session Arcs remain valid.
                session.retire_hardware_device_context();
                execution_observer.publish_stage(PreviewDecodeExecutionStage::SessionRetire);
                *slot = None;
                return Err(error);
            }
        };
        let clock = PreviewDecodeSelectionClock::new(
            i64::from(session.stream_tb.numerator()),
            i64::from(session.stream_tb.denominator()),
            session.stream_start_pts,
            session.field_processor.selection_scale(),
        );
        let diagnostics = match &mut outcome {
            PreviewDecodeOutcome::Frame(frame) => Some(&mut frame.diagnostics),
            PreviewDecodeOutcome::FloatFrame(frame) => Some(&mut frame.diagnostics),
            PreviewDecodeOutcome::Unorm16Frame(frame) => Some(&mut frame.diagnostics),
            PreviewDecodeOutcome::CpuYuvFrame(frame) => Some(&mut frame.diagnostics),
            PreviewDecodeOutcome::NativeGpuFrame(frame) => Some(&mut frame.diagnostics),
            PreviewDecodeOutcome::Canceled(_) => None,
        };
        if let Some(diagnostics) = diagnostics {
            diagnostics.selection_clock = clock;
        }
        match outcome {
            PreviewDecodeOutcome::Frame(frame) => {
                let result_session_disposition = if frame.diagnostics.session_disposition
                    == PreviewDecodeSessionDisposition::BypassedCache
                {
                    PreviewDecodeSessionDisposition::BypassedCache
                } else {
                    session_disposition
                };
                Ok(PreviewDecodeOutcome::Frame(
                    frame
                        .with_access_mode(access_mode)
                        .with_seek_strategy(
                            PreviewDecodeAccessPolicy::for_access_mode(access_mode).seek_strategy,
                        )
                        .with_session_disposition(result_session_disposition)
                        .with_stage_durations(PreviewDecodeStageDurations {
                            session_open_us,
                            output_lease_wait_us,
                            external_process_us,
                            ..PreviewDecodeStageDurations::default()
                        })
                        .with_elapsed(started_at.elapsed()),
                ))
            }
            PreviewDecodeOutcome::FloatFrame(frame) => {
                let result_session_disposition = if frame.diagnostics.session_disposition
                    == PreviewDecodeSessionDisposition::BypassedCache
                {
                    PreviewDecodeSessionDisposition::BypassedCache
                } else {
                    session_disposition
                };
                Ok(PreviewDecodeOutcome::FloatFrame(
                    frame
                        .with_access_mode(access_mode)
                        .with_seek_strategy(
                            PreviewDecodeAccessPolicy::for_access_mode(access_mode).seek_strategy,
                        )
                        .with_session_disposition(result_session_disposition)
                        .with_stage_durations(PreviewDecodeStageDurations {
                            session_open_us,
                            output_lease_wait_us,
                            external_process_us,
                            ..PreviewDecodeStageDurations::default()
                        })
                        .with_elapsed(started_at.elapsed()),
                ))
            }
            PreviewDecodeOutcome::Unorm16Frame(frame) => {
                let result_session_disposition = if frame.diagnostics.session_disposition
                    == PreviewDecodeSessionDisposition::BypassedCache
                {
                    PreviewDecodeSessionDisposition::BypassedCache
                } else {
                    session_disposition
                };
                Ok(PreviewDecodeOutcome::Unorm16Frame(
                    frame
                        .with_access_mode(access_mode)
                        .with_seek_strategy(
                            PreviewDecodeAccessPolicy::for_access_mode(access_mode).seek_strategy,
                        )
                        .with_session_disposition(result_session_disposition)
                        .with_stage_durations(PreviewDecodeStageDurations {
                            session_open_us,
                            output_lease_wait_us,
                            external_process_us,
                            ..PreviewDecodeStageDurations::default()
                        })
                        .with_elapsed(started_at.elapsed()),
                ))
            }
            PreviewDecodeOutcome::CpuYuvFrame(frame) => {
                let result_session_disposition = if frame.diagnostics.session_disposition
                    == PreviewDecodeSessionDisposition::BypassedCache
                {
                    PreviewDecodeSessionDisposition::BypassedCache
                } else {
                    session_disposition
                };
                Ok(PreviewDecodeOutcome::CpuYuvFrame(
                    frame
                        .with_access_mode(access_mode)
                        .with_seek_strategy(
                            PreviewDecodeAccessPolicy::for_access_mode(access_mode).seek_strategy,
                        )
                        .with_session_disposition(result_session_disposition)
                        .with_stage_durations(PreviewDecodeStageDurations {
                            session_open_us,
                            output_lease_wait_us,
                            external_process_us,
                            ..PreviewDecodeStageDurations::default()
                        })
                        .with_elapsed(started_at.elapsed()),
                ))
            }
            PreviewDecodeOutcome::NativeGpuFrame(mut frame) => {
                frame.diagnostics = frame
                    .diagnostics
                    .with_access_mode(access_mode)
                    .with_access_policy(PreviewDecodeAccessPolicy::for_access_mode(access_mode))
                    .with_elapsed(started_at.elapsed());
                frame.diagnostics.session_disposition = session_disposition;
                frame.diagnostics.stage_durations.accumulate(PreviewDecodeStageDurations {
                    session_open_us,
                    output_lease_wait_us,
                    external_process_us,
                    ..PreviewDecodeStageDurations::default()
                });
                Ok(PreviewDecodeOutcome::NativeGpuFrame(frame))
            }
            PreviewDecodeOutcome::Canceled(cancellation) => {
                if cancellation_requires_session_retirement(cancellation) {
                    execution_observer.publish_stage(PreviewDecodeExecutionStage::SessionRetire);
                    *slot = None;
                } else {
                    session.recover_after_cancellation();
                }
                let cancellation = if cancellation.session_disposition
                    == PreviewDecodeSessionDisposition::Unspecified
                {
                    cancellation.with_session_attempt(session_disposition, session_open_us)
                } else {
                    cancellation
                };
                Ok(PreviewDecodeOutcome::Canceled(cancellation))
            }
        }
    };
    finalize_preview_decode_outcome(path, fingerprint, outcome?)
}

pub(super) fn external_exact_frame_is_publishable(path: &Path, frame: &RgbaFrame) -> Result<bool> {
    match validate_preview_temporal_contract(path, &frame.diagnostics) {
        Ok(()) => Ok(true),
        Err(MondrianError::DecodeTemporalMismatch { .. }) => Ok(false),
        Err(error) => Err(error),
    }
}

/// Bind a successful frame to the exact revision that authorized its decode,
/// then revalidate that revision after all demux, codec, conversion, and copy
/// work. This closes the replacement race between execution admission and
/// result publication.
///
/// The filesystem revalidation is intentionally skipped for reused-session
/// results: the request start already verified the revision after the output
/// lease wait and before any session admission, and a reused session decodes
/// from its own open file descriptor, so the residual swap window is empty.
/// Only long-lived session opens/replacements revalidate here.
pub(super) fn finalize_preview_decode_outcome(
    path: &Path,
    fingerprint: MediaFileFingerprint,
    outcome: PreviewDecodeOutcome,
) -> Result<PreviewDecodeOutcome> {
    let diagnostics = match &outcome {
        PreviewDecodeOutcome::Frame(frame) => Some(&frame.diagnostics),
        PreviewDecodeOutcome::FloatFrame(frame) => Some(&frame.diagnostics),
        PreviewDecodeOutcome::Unorm16Frame(frame) => Some(&frame.diagnostics),
        PreviewDecodeOutcome::CpuYuvFrame(frame) => Some(&frame.diagnostics),
        PreviewDecodeOutcome::NativeGpuFrame(frame) => Some(&frame.diagnostics),
        PreviewDecodeOutcome::Canceled(_) => None,
    };
    if let Some(diagnostics) = diagnostics {
        if matches!(
            diagnostics.session_disposition,
            PreviewDecodeSessionDisposition::Opened | PreviewDecodeSessionDisposition::Replaced
        ) {
            verify_preview_source_revision(path, fingerprint)?;
        }
        validate_preview_temporal_contract(path, diagnostics)?;
    }
    Ok(outcome)
}

fn validate_preview_temporal_contract(
    path: &Path,
    diagnostics: &PreviewDecodeDiagnostics,
) -> Result<()> {
    let selected_extent = DecodedTemporalExtent::from_diagnostics(*diagnostics);
    let covers_request = diagnostics
        .requested_pts
        .zip(selected_extent)
        .is_some_and(|(requested_pts, extent)| extent.covers(requested_pts));
    let has_selection_evidence = diagnostics.requested_pts.is_some() && selected_extent.is_some();
    let approximation_is_consistent = diagnostics.temporal_approximation != covers_request;
    let access_contract_satisfied = match diagnostics.access_mode {
        PreviewDecodeAccessMode::ScrubCursor => {
            has_selection_evidence && approximation_is_consistent
        }
        PreviewDecodeAccessMode::PlaybackCursor
        | PreviewDecodeAccessMode::RandomAccessStillFrame => {
            has_selection_evidence
                && covers_request
                && approximation_is_consistent
                && !diagnostics.temporal_approximation
        }
    };
    if access_contract_satisfied {
        return Ok(());
    }
    Err(MondrianError::DecodeTemporalMismatch {
        asset_id: path.display().to_string(),
        access_mode: diagnostics.access_mode.as_str().to_owned(),
        requested_pts: diagnostics.requested_pts,
        selected_pts: diagnostics.selected_pts,
        selected_duration_pts: diagnostics.selected_duration_pts,
    })
}

fn cancellation_requires_session_retirement(cancellation: PreviewDecodeCancellation) -> bool {
    cancellation.source == PreviewDecodeCancellationSource::IsolatedDemuxTermination
}

fn packet_source_execution_family_matches(
    source_is_isolated: bool,
    demux_worker_available: bool,
) -> bool {
    source_is_isolated == demux_worker_available
}

#[cfg(test)]
mod session_topology_tests {
    use super::*;

    #[test]
    #[ignore = "requires the 72-frame, 24 fps FFV1 Matroska fixture with millisecond timestamps"]
    fn native_ffv1_cancel_while_selecting_the_retained_tail() {
        let path = PathBuf::from(
            std::env::var_os("MONDRIAN_PREVIEW_DECODE_FIXTURE").expect("explicit FFV1 fixture"),
        );
        let mode = PreviewDecodeAccessMode::PlaybackCursor;
        for target in [2968, 2958] {
            let mut context = PreviewDecodeSessionContext::new();
            let first = PreviewDecodeRequest::new(
                &path,
                SourceSampleTarget::covering(mondrian_core::TimelineTime::new(285, 96).unwrap()),
                mode,
                PreviewSourceColorContract::automatic(
                    ColorSpace::Rec709,
                    DecodedVideoRange::Limited,
                ),
            )
            .with_max_size(Some(640), Some(640))
            .with_fingerprint(MediaFileFingerprint::capture(&path))
            .with_field_processing(PreviewSourceFieldProcessing::Progressive);
            context.decode_cancellable(first, || false).unwrap();
            let session = context.sessions.playback.iter_mut().flatten().next().unwrap();
            assert!(session.reached_eof);
            session.rebind_output_contract(session.representation, None, None);
            let direction = PreviewPlaybackDirection::Forward;
            let policy = PreviewDecodeAccessPolicy::for_access_mode(mode);
            let candidates = session.take_forward_candidates(target, policy, direction).unwrap();
            let interval = candidates.before().unwrap().extent;
            assert_eq!(interval.start_pts, 2958);
            assert!(interval.covers(target));
            let lease = PreviewDecodeSessionOutputLease::acquire(
                &session.family_native_outputs,
                &session.session_native_outputs,
            )
            .unwrap();
            let result = session
                .decode_forward_until(
                    candidates,
                    target,
                    policy,
                    direction,
                    &lease,
                    &mut PreviewSeekResolution::default(),
                    &|| true,
                )
                .unwrap();
            assert!(result.canceled);
        }
    }

    #[test]
    #[ignore = "requires the 24 fps FFV1 Matroska fixture with millisecond timestamps"]
    fn native_ffv1_exact_budget_is_not_a_terminal_frame_boundary() {
        let path = PathBuf::from(
            std::env::var_os("MONDRIAN_PREVIEW_DECODE_FIXTURE").expect("explicit FFV1 fixture"),
        );
        // Single-thread decode exposes one picture per packet. After the
        // initial picture, 50 ms is inside the second declared duration but
        // the one-packet budget cannot observe its successor or EOF.
        let mut context = PreviewDecodeSessionContext::observed_bootstrap()
            .0
            .with_decoder_thread_limit(1)
            .build();
        let mode = PreviewDecodeAccessMode::PlaybackCursor;
        let first = PreviewDecodeRequest::new(
            &path,
            SourceSampleTarget::covering(mondrian_core::TimelineTime::ZERO),
            mode,
            PreviewSourceColorContract::automatic(ColorSpace::Rec709, DecodedVideoRange::Limited),
        )
        .with_fingerprint(MediaFileFingerprint::capture(&path))
        .with_field_processing(PreviewSourceFieldProcessing::Progressive);
        context.decode_cancellable(first, || false).unwrap();
        let session = context.sessions.playback.iter_mut().flatten().next().unwrap();
        let direction = PreviewPlaybackDirection::Forward;
        let mut policy = PreviewDecodeAccessPolicy::for_access_mode(mode);
        policy.forward_decode_budget_frames = 1;
        let candidates = session.take_forward_candidates(50, policy, direction).unwrap();
        let lease = PreviewDecodeSessionOutputLease::acquire(
            &session.family_native_outputs,
            &session.session_native_outputs,
        )
        .unwrap();
        let result = session.decode_forward_until(
            candidates,
            50,
            policy,
            direction,
            &lease,
            &mut PreviewSeekResolution::default(),
            &|| false,
        );
        assert!(!session.reached_eof);
        match result {
            Err(MondrianError::DecodeBudgetExhausted { budget_frames: 1, .. }) => {}
            Err(error) => panic!("unexpected decode failure: {error}"),
            Ok(frame) => panic!("unproven duration accepted: {:?}", frame.selected_extent),
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requires actual VideoToolbox and the sixty-frame Main10 motion/B fixture"]
    fn direct_main10_session_preserves_seek_cancel_and_reopen_authority() {
        let path = PathBuf::from(
            std::env::var("MONDRIAN_HEVC_VT_TEST_MEDIA_PATH").expect("explicit Main10 fixture"),
        );
        assert_native_hevc_session_contract(
            &path,
            DecodedVideoSurfaceFormat::P010,
            ColorSpace::Rec2100Pq,
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requires actual VideoToolbox and six SDR/PQ/HLG HEVC 422/444 motion/B fixtures"]
    fn direct_hevc_range_extensions_sessions_preserve_seek_cancel_and_reopen_authority() {
        let fixtures = std::env::var_os("MONDRIAN_MACOS_HEVC_REXT_FIXTURES")
            .expect("explicit SDR/PQ/HLG fixtures for 422, then 444");
        let paths: Vec<_> = std::env::split_paths(&fixtures).collect();
        assert_eq!(paths.len(), 6);
        let colors = [
            ColorSpace::Rec709,
            ColorSpace::Rec2100Pq,
            ColorSpace::Rec2100Hlg,
        ];
        for (index, path) in paths.iter().enumerate() {
            let format = if index < 3 {
                DecodedVideoSurfaceFormat::P210
            } else {
                DecodedVideoSurfaceFormat::P410
            };
            assert_native_hevc_session_contract(path, format, colors[index % 3]);
        }
    }

    #[cfg(target_os = "macos")]
    fn assert_native_hevc_session_contract(
        path: &Path,
        expected_surface: DecodedVideoSurfaceFormat,
        source_color: ColorSpace,
    ) {
        let mut context = PreviewDecodeSessionContext::new();
        let request_for = |index| {
            let mut request = PreviewDecodeRequest::new(
                path,
                SourceSampleTarget::covering(mondrian_core::TimelineTime::new(index, 30).unwrap()),
                PreviewDecodeAccessMode::PlaybackCursor,
                PreviewSourceColorContract::automatic(source_color, DecodedVideoRange::Limited),
            )
            .with_field_processing(PreviewSourceFieldProcessing::Progressive)
            .with_fingerprint(MediaFileFingerprint::capture(path))
            .with_hardware_decode_request(PreviewHardwareDecodeRequest::RequireGpuResident);
            request.representation = PreviewDecodeRepresentation::NativeSurface;
            request
        };
        for index in [0, 1, 17, 59, 2, 29, 0] {
            let outcome = context.decode_cancellable(request_for(index), || false).unwrap();
            let PreviewDecodeOutcome::NativeGpuFrame(frame) = outcome else {
                panic!("ten-bit HEVC native demand must never fall back to CPU")
            };
            assert_eq!(
                frame.diagnostics.path,
                PreviewDecodePath::InProcessVideoToolboxNative
            );
            assert_eq!(frame.diagnostics.hardware_decode_observed, Some(true));
            assert_eq!(
                frame.diagnostics.selected_pts,
                frame.diagnostics.requested_pts
            );
            assert_eq!(frame.surface_format, expected_surface);
            assert_eq!(frame.diagnostics.decoded_video_sampling.bit_depth, 10);
            assert!(!frame.diagnostics.hardware_decode_cpu_transfer_observed);
            assert!(!frame.diagnostics.cpu_resident);
            assert!(frame.handle.cv_pixel_buffer().is_some());
            drop(frame);
            assert_eq!(context.resources.native_output_tracker().outstanding(), 0);
        }
        assert!(matches!(
            context.decode_cancellable(request_for(3), || true).unwrap(),
            PreviewDecodeOutcome::Canceled(_)
        ));
        let observer = context.execution_observer.clone();
        let canceled = context
            .decode_cancellable(request_for(5), move || {
                observer.snapshot().stage == PreviewDecodeExecutionStage::FrameMaterialization
            })
            .unwrap();
        assert!(matches!(canceled, PreviewDecodeOutcome::Canceled(_)));
        assert!(context
            .sessions
            .playback
            .iter()
            .flatten()
            .all(|session| session.last_pts.is_none()));
        let PreviewDecodeOutcome::NativeGpuFrame(frame) =
            context.decode_cancellable(request_for(5), || false).unwrap()
        else {
            panic!("ten-bit HEVC native retry")
        };
        assert!(frame.diagnostics.seek_performed);
        assert_eq!(frame.diagnostics.hardware_decode_observed, Some(true));
        drop(frame);
        context.clear();
        let PreviewDecodeOutcome::NativeGpuFrame(frame) =
            context.decode_cancellable(request_for(0), || false).unwrap()
        else {
            panic!("ten-bit HEVC native reopen")
        };
        assert_eq!(
            frame.diagnostics.session_disposition,
            PreviewDecodeSessionDisposition::Opened
        );
        drop(frame);
        context.clear();
        assert_eq!(context.resources.native_output_tracker().outstanding(), 0);
        eprintln!("{expected_surface:?} HEVC production session: seven seeks, before/mid cancellation, retry, reopen, zero output residual");
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requires real VideoToolbox and an explicit sixteen-frame ProRes 4444 fixture"]
    fn direct_prores_session_preserves_seek_cancel_and_reopen_authority() {
        let path = PathBuf::from(
            std::env::var("MONDRIAN_PRORES_VT_SESSION_MEDIA_PATH")
                .expect("explicit sixteen-frame 30 fps fixture is required"),
        );
        ensure_ffmpeg_initialized(&path).unwrap();
        let mut context = PreviewDecodeSessionContext::new();
        let request_for = |index| {
            let mut request = PreviewDecodeRequest::new(
                &path,
                SourceSampleTarget::covering(mondrian_core::TimelineTime::new(index, 30).unwrap()),
                PreviewDecodeAccessMode::PlaybackCursor,
                PreviewSourceColorContract::automatic(
                    ColorSpace::Rec709,
                    DecodedVideoRange::Limited,
                ),
            )
            .with_field_processing(PreviewSourceFieldProcessing::Progressive)
            .with_fingerprint(MediaFileFingerprint::capture(&path))
            .with_hardware_decode_request(PreviewHardwareDecodeRequest::RequireGpuResident);
            request.representation = PreviewDecodeRepresentation::NativeSurface;
            request
        };
        let mut backward_seeks = 0;
        let mut previous_index = 0;
        let mut forward_reuses = 0;
        for index in [0, 1, 15, 2, 0] {
            let outcome = context.decode_cancellable(request_for(index), || false).unwrap();
            let PreviewDecodeOutcome::NativeGpuFrame(frame) = outcome else {
                panic!("native request must never return a CPU fallback");
            };
            assert_eq!(
                frame.diagnostics.path,
                PreviewDecodePath::InProcessVideoToolboxNative
            );
            assert_eq!(
                frame.diagnostics.hw_accel_backend,
                HwAccelBackend::VideoToolbox
            );
            assert_eq!(frame.diagnostics.hardware_decode_observed, Some(true));
            assert_eq!(
                frame.diagnostics.selected_pts,
                frame.diagnostics.requested_pts
            );
            assert_eq!(frame.surface_format, DecodedVideoSurfaceFormat::Yuva444sp16);
            assert!(!frame.diagnostics.cpu_resident);
            assert!(!frame.diagnostics.hardware_decode_cpu_transfer_observed);
            assert!(frame.handle.cv_pixel_buffer().is_some());
            eprintln!(
                "native session frame={index} seek={} forward_reused={}",
                frame.diagnostics.seek_performed, frame.diagnostics.forward_reused
            );
            if index < previous_index && frame.diagnostics.seek_performed {
                backward_seeks += 1;
            }
            previous_index = index;
            forward_reuses += usize::from(frame.diagnostics.forward_reused);
            drop(frame);
            assert_eq!(context.resources.native_output_tracker().outstanding(), 0);
            if index == 15 {
                // Selecting the final frame can finish before demux EOF.
                // An out-of-extent request must actually drain to EOF and fail
                // exact selection, without substituting the final picture.
                let session = context.sessions.playback.iter_mut().flatten().next().unwrap();
                let beyond_end = session.decode_at(
                    SourceSampleTarget::covering(mondrian_core::TimelineTime::new(16, 30).unwrap()),
                    PreviewDecodeAccessMode::PlaybackCursor,
                    PreviewDecodeAdaptiveHints::default(),
                    &|| false,
                );
                assert!(beyond_end.is_err());
                assert!(session.reached_eof);
            }
        }
        assert!(backward_seeks > 0, "must exercise a real backward seek");
        assert!(forward_reuses > 0);
        assert!(matches!(
            context.decode_cancellable(request_for(3), || true).unwrap(),
            PreviewDecodeOutcome::Canceled(_)
        ));
        let observer = context.execution_observer.clone();
        let canceled = context
            .decode_cancellable(request_for(5), move || {
                observer.snapshot().stage == PreviewDecodeExecutionStage::FrameMaterialization
            })
            .unwrap();
        assert!(matches!(canceled, PreviewDecodeOutcome::Canceled(_)));
        assert!(context
            .sessions
            .playback
            .iter()
            .flatten()
            .all(|session| session.last_pts.is_none()));
        assert_eq!(context.resources.native_output_tracker().outstanding(), 0);
        let outcome = context.decode_cancellable(request_for(5), || false).unwrap();
        let PreviewDecodeOutcome::NativeGpuFrame(frame) = outcome else {
            panic!("native retry")
        };
        assert!(frame.diagnostics.seek_performed);
        assert_eq!(frame.diagnostics.hardware_decode_observed, Some(true));
        drop(frame);
        context.clear();
        assert_eq!(context.resources.native_output_tracker().outstanding(), 0);
        let outcome = context.decode_cancellable(request_for(0), || false).unwrap();
        let PreviewDecodeOutcome::NativeGpuFrame(frame) = outcome else {
            panic!("native reopen")
        };
        assert_eq!(
            frame.diagnostics.session_disposition,
            PreviewDecodeSessionDisposition::Opened
        );
        assert_eq!(frame.diagnostics.hardware_decode_observed, Some(true));
        drop(frame);
        context.clear();
        assert_eq!(context.resources.native_output_tracker().outstanding(), 0);
    }

    #[test]
    fn prores_default_threading_outputs_each_packet_without_future_frames() {
        let directory = tempfile::tempdir().expect("ProRes fixture directory");
        let path = directory.path().join("intra.mov");
        let output = crate::ffmpeg_command()
            .expect("admit fixture encoder")
            .args([
                "-nostdin",
                "-v",
                "error",
                "-n",
                "-filter_threads",
                "1",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=s=128x64:r=30",
                "-frames:v",
                "2",
                "-c:v",
                "prores_ks",
                "-profile:v",
                "4",
                "-pix_fmt",
                "yuv444p10le",
                "-threads",
                "1",
            ])
            .arg(&path)
            .output()
            .expect("encode ProRes fixture");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        ensure_ffmpeg_initialized(&path).expect("initialize FFmpeg");
        let mut input = ffmpeg::format::input(&path).expect("open fixture");
        let parameters = input.stream(0).expect("video stream").parameters();
        let kind = super::super::default_decoder_threading_kind(
            ffmpeg::codec::Id::PRORES,
            HwAccelBackend::None,
        );
        let mut decoder = preview_decode_context_from_parameters(
            parameters.clone(),
            ffmpeg::codec::threading::Config { kind: kind.to_ffmpeg(), count: 3 },
            input.stream(0).expect("video stream").time_base(),
            &path,
        )
        .expect("production context")
        .decoder()
        .video()
        .expect("production decoder");
        let mut reference = preview_decode_context_from_parameters(
            parameters,
            ffmpeg::codec::threading::Config {
                kind: ffmpeg::codec::threading::Type::None,
                count: 1,
            },
            input.stream(0).expect("video stream").time_base(),
            &path,
        )
        .expect("reference context")
        .decoder()
        .video()
        .expect("reference decoder");
        for _ in 0..2 {
            let mut packet = ffmpeg::Packet::empty();
            packet.read(&mut input).expect("one complete intra picture");
            decoder.send_packet(&packet).expect("submit production picture");
            reference.send_packet(&packet).expect("submit reference picture");
            let mut actual = ffmpeg::util::frame::video::Video::empty();
            let mut expected = ffmpeg::util::frame::video::Video::empty();
            decoder
                .receive_frame(&mut actual)
                .expect("an intra picture must not require future packets or EOF");
            reference.receive_frame(&mut expected).expect("reference picture");
            assert_eq!(actual.pts(), expected.pts());
            assert_eq!(actual.format(), expected.format());
            for plane in 0..3 {
                for row in 0..64 {
                    let a = row * actual.stride(plane);
                    let e = row * expected.stride(plane);
                    assert_eq!(
                        &actual.data(plane)[a..a + 256],
                        &expected.data(plane)[e..e + 256]
                    );
                }
            }
        }
    }

    fn empty_sessions() -> PreviewDecodeSessions {
        PreviewDecodeSessions {
            playback: Vec::new(),
            interactive: Vec::new(),
            cpu_still: None,
            retired_sources: Vec::new(),
        }
    }

    fn retained_candidate(start_pts: i64, duration_pts: i64) -> RetainedDecodedCandidate {
        RetainedDecodedCandidate {
            extent: DecodedTemporalExtent::from_duration(start_pts, duration_pts),
            frame: RetainedDecodedFrame(ffmpeg::util::frame::video::Video::empty()),
        }
    }

    #[test]
    fn isolated_demux_termination_retires_instead_of_flushing_the_session() {
        assert!(cancellation_requires_session_retirement(
            PreviewDecodeCancellation::isolated_demux_termination(
                PreviewDecodeCancellationCheckpoint::PacketRead,
            )
        ));
        assert!(!cancellation_requires_session_retirement(
            PreviewDecodeCancellation::cooperative(PreviewDecodeCancellationCheckpoint::Codec)
        ));
        assert!(!cancellation_requires_session_retirement(
            PreviewDecodeCancellation::ffmpeg_interrupt(
                PreviewDecodeCancellationCheckpoint::PacketRead,
            )
        ));
    }

    #[test]
    fn gpu_scrub_and_exact_share_the_first_locality_slot() {
        let mut sessions = empty_sessions();
        let request = PreviewHardwareDecodeRequest::PreferGpuResident;

        assert_eq!(
            sessions.available_slot(PreviewDecodeAccessMode::ScrubCursor, request, 4, |_| false),
            Some(PreviewDecodeSessionSlot::Interactive(0))
        );
        assert_eq!(
            sessions.available_slot(
                PreviewDecodeAccessMode::RandomAccessStillFrame,
                request,
                4,
                |_| false,
            ),
            Some(PreviewDecodeSessionSlot::Interactive(0))
        );
    }

    #[test]
    fn interactive_reuses_matching_idle_session_before_replacing_another_source() {
        const FIXTURE: &[u8] = include_bytes!("../../../../tests/fixtures/small/h264-bframes.mp4");
        let root = tempfile::tempdir().expect("tempdir");
        let first = root.path().join("first.mp4");
        let second = root.path().join("second.mp4");
        for path in [&first, &second] {
            std::fs::write(path, FIXTURE).expect("write fixture");
        }
        let mut context = PreviewDecodeSessionContext::new();
        let mut first_output = None;
        for index in 0..3 {
            let path = if index == 0 { &first } else { &second };
            let request = PreviewDecodeRequest::new(
                path,
                SourceSampleTarget::covering(TimelineTime::new(index + 2, 25).expect("time")),
                PreviewDecodeAccessMode::ScrubCursor,
                PreviewSourceColorContract::automatic(
                    ColorSpace::Rec709,
                    DecodedVideoRange::Limited,
                ),
            )
            .with_max_size(Some(64), Some(64));
            let outcome = context.decode_cancellable(request, || false).expect("decode");
            let PreviewDecodeOutcome::FloatFrame(frame) = outcome else {
                panic!("software fixture must produce a frame");
            };
            if index == 2 {
                assert_eq!(
                    frame.diagnostics.session_disposition,
                    PreviewDecodeSessionDisposition::Reused
                );
            }
            drop(frame);
            if index == 0 {
                // Exercise the production output counter, without claiming a
                // physical GPU lease: the first slot is occupied at B admission.
                let session = context.sessions.interactive[0].as_ref().expect("first session");
                first_output = Some(
                    PreviewDecodeSessionOutputLease::acquire(
                        context.resources.native_output_tracker(),
                        &session.session_native_outputs,
                    )
                    .expect("output lease"),
                );
            } else if index == 1 {
                assert_eq!(context.resident_session_count(), 2);
                drop(first_output.take());
            }
        }
        let matching_session = context.sessions.interactive[1].as_ref().expect("second session");
        assert_eq!(matching_session.path, second);
        let matching_output = PreviewDecodeSessionOutputLease::acquire(
            context.resources.native_output_tracker(),
            &matching_session.session_native_outputs,
        )
        .expect("matching output lease");
        assert_eq!(
            context.sessions.available_slot(
                PreviewDecodeAccessMode::ScrubCursor,
                PreviewHardwareDecodeRequest::Auto,
                8,
                |session| session.path == second,
            ),
            Some(PreviewDecodeSessionSlot::Interactive(0)),
            "a contract match must not bypass an outstanding native output"
        );
        drop(matching_output);
        context.clear();
        assert!(context.native_outputs_released());
    }

    #[test]
    fn scrub_reuses_released_matching_playback_session() {
        const FIXTURE: &[u8] = include_bytes!("../../../../tests/fixtures/small/h264-bframes.mp4");
        let root = tempfile::tempdir().expect("tempdir");
        let path = root.path().join("playback-to-scrub.mp4");
        std::fs::write(&path, FIXTURE).expect("write fixture");
        let mut context = PreviewDecodeSessionContext::new();
        let source_color =
            PreviewSourceColorContract::automatic(ColorSpace::Rec709, DecodedVideoRange::Limited);

        let playback = context
            .decode_cancellable(
                PreviewDecodeRequest::new(
                    &path,
                    SourceSampleTarget::covering(TimelineTime::new(2, 25).expect("time")),
                    PreviewDecodeAccessMode::PlaybackCursor,
                    source_color,
                )
                .with_max_size(Some(64), Some(64)),
                || false,
            )
            .expect("playback decode");
        drop(playback);
        assert_eq!(context.resident_session_count(), 1);
        let playback_session = context.sessions.playback[0].as_ref().expect("playback session");
        let outstanding_playback = PreviewDecodeSessionOutputLease::acquire(
            context.resources.native_output_tracker(),
            &playback_session.session_native_outputs,
        )
        .expect("output lease");
        assert_eq!(
            context.sessions.available_slot(
                PreviewDecodeAccessMode::ScrubCursor,
                PreviewHardwareDecodeRequest::Auto,
                8,
                |session| session.path == path,
            ),
            None,
            "an access-mode transition must wait for the matching decoder output"
        );
        drop(outstanding_playback);

        let scrub = context
            .decode_cancellable(
                PreviewDecodeRequest::new(
                    &path,
                    SourceSampleTarget::covering(TimelineTime::new(4, 25).expect("time")),
                    PreviewDecodeAccessMode::ScrubCursor,
                    source_color,
                )
                .with_max_size(Some(64), Some(64)),
                || false,
            )
            .expect("scrub decode");
        let PreviewDecodeOutcome::FloatFrame(frame) = scrub else {
            panic!("software fixture must produce a frame");
        };
        assert_eq!(
            frame.diagnostics.session_disposition,
            PreviewDecodeSessionDisposition::Reused
        );
        assert_eq!(
            context.resident_session_count(),
            1,
            "an access-mode transition must not open a second matching decoder"
        );
        drop(frame);

        let playback_again = context
            .decode_cancellable(
                PreviewDecodeRequest::new(
                    &path,
                    SourceSampleTarget::covering(TimelineTime::new(5, 25).expect("time")),
                    PreviewDecodeAccessMode::PlaybackCursor,
                    source_color,
                )
                .with_max_size(Some(64), Some(64)),
                || false,
            )
            .expect("second playback decode");
        let PreviewDecodeOutcome::FloatFrame(frame) = playback_again else {
            panic!("software fixture must produce a frame");
        };
        assert_eq!(
            frame.diagnostics.session_disposition,
            PreviewDecodeSessionDisposition::Reused
        );
        assert_eq!(context.resident_session_count(), 1);
    }

    #[test]
    fn interactive_slots_grow_to_the_resource_grant() {
        assert_eq!(
            select_interactive_session_slot([false, false].into_iter(), 2, 4),
            Some(PreviewDecodeSessionSlot::Interactive(2))
        );
        assert_eq!(
            select_interactive_session_slot([false, true].into_iter(), 2, 4),
            Some(PreviewDecodeSessionSlot::Interactive(1))
        );
        assert_eq!(
            select_interactive_session_slot([false; 4].into_iter(), 4, 4),
            None
        );
    }

    #[test]
    fn cpu_exact_keeps_a_physically_separate_slot() {
        let mut sessions = empty_sessions();
        let cpu_slot = sessions
            .available_slot(
                PreviewDecodeAccessMode::RandomAccessStillFrame,
                PreviewHardwareDecodeRequest::Auto,
                4,
                |_| false,
            )
            .expect("CPU still slot should be available");
        assert_eq!(cpu_slot, PreviewDecodeSessionSlot::CpuStill);
    }

    #[test]
    fn realtime_access_modes_keep_dedicated_bounded_slots() {
        let mut sessions = empty_sessions();
        assert_eq!(
            sessions.available_playback_slot(4, |_| false),
            Some(PreviewDecodeSessionSlot::Playback(0))
        );
        assert_eq!(
            sessions.available_playback_slot(4, |_| false),
            Some(PreviewDecodeSessionSlot::Playback(1))
        );
        assert_eq!(
            sessions.available_slot(
                PreviewDecodeAccessMode::ScrubCursor,
                PreviewHardwareDecodeRequest::PreferGpuResident,
                4,
                |_| false,
            ),
            Some(PreviewDecodeSessionSlot::Interactive(0))
        );
    }

    #[test]
    fn family_resource_units_are_conservatively_partitioned_per_worker() {
        let config = PreviewDecodeSessionResidencyConfig::from_family_resource_unit_budget(16, 2);
        assert_eq!(config.max_interactive_sessions_per_worker(), 8);
        assert_eq!(config.max_playback_sessions_per_worker(), 8);
        let minimum = PreviewDecodeSessionResidencyConfig::from_family_resource_unit_budget(1, 2);
        assert_eq!(minimum.max_interactive_sessions_per_worker(), 1);
        assert_eq!(minimum.max_playback_sessions_per_worker(), 1);
    }

    #[test]
    fn context_clear_retires_sessions_without_erasing_family_output_evidence() {
        const FIXTURE: &[u8] = include_bytes!("../../../../tests/fixtures/small/h264-bframes.mp4");
        let root = tempfile::tempdir().expect("tempdir");
        let path = root.path().join("context-clear-output-evidence.mp4");
        std::fs::write(&path, FIXTURE).expect("write synthetic H.264 fixture");
        let resources = PreviewDecodeWorkerResources::default();
        let mut context = PreviewDecodeSessionContext::with_worker_resources(resources.clone());
        let request = PreviewDecodeRequest::new(
            path.as_path(),
            SourceSampleTarget::covering(TimelineTime::ZERO),
            PreviewDecodeAccessMode::RandomAccessStillFrame,
            PreviewSourceColorContract::automatic(ColorSpace::Rec709, DecodedVideoRange::Limited),
        )
        .with_max_size(Some(64), Some(64));
        context
            .decode_cancellable(request, || false)
            .expect("fixture must create one decoder Session");
        assert_eq!(context.resident_session_count(), 1);

        let session_tracker = PreviewNativeOutputTracker::default();
        let output = PreviewDecodeSessionOutputLease::acquire(
            resources.native_output_tracker(),
            &session_tracker,
        )
        .expect("logical native output evidence");
        assert!(!context.native_outputs_released());

        context.clear();
        assert_eq!(context.resident_session_count(), 0);
        assert!(!context.native_outputs_released());

        drop(output);
        assert!(context.native_outputs_released());
    }

    #[test]
    fn packet_source_execution_family_tracks_worker_availability_only() {
        assert!(!packet_source_execution_family_matches(false, true));
        assert!(packet_source_execution_family_matches(true, true));
        assert!(packet_source_execution_family_matches(false, false));
        assert!(!packet_source_execution_family_matches(true, false));
    }

    #[test]
    fn temporal_lookahead_is_retained_only_beyond_the_selected_frame() {
        let selected = DecodedTemporalExtent::from_duration(100, 20);
        let mut candidates = RetainedDecodedCandidateWindow::new(100);
        candidates.seed(retained_candidate(100, 20));
        candidates.seed(retained_candidate(120, 20));
        let retained = candidates
            .take_successor(selected)
            .expect("decoded successor must survive the selection boundary");
        assert_eq!(retained.extent.start_pts, 120);
        assert!(candidates.after().is_none());

        let mut selected_after = RetainedDecodedCandidateWindow::new(100);
        selected_after.seed(retained_candidate(120, 20));
        assert!(selected_after
            .take_successor(DecodedTemporalExtent::from_duration(120, 20))
            .is_none());
    }

    #[test]
    fn only_the_drained_final_candidate_can_confirm_its_finite_duration() {
        let mut candidates = RetainedDecodedCandidateWindow::new(120);
        candidates.seed(retained_candidate(120, 40));
        let initial = candidates.before().unwrap().extent;
        candidates.confirm_terminal_duration(false, Some(120));
        assert_eq!(candidates.before().unwrap().extent, initial);
        candidates.confirm_terminal_duration(true, Some(160));
        assert_eq!(candidates.before().unwrap().extent, initial);
        candidates.confirm_terminal_duration(true, Some(120));
        let terminal = candidates.before().unwrap().extent;
        assert_eq!(
            terminal.source,
            PreviewTemporalExtentSource::TerminalDuration
        );
        assert_eq!(terminal.end_pts(), Some(160));
        assert!(terminal.covers(159));
        assert!(!terminal.covers(160));
    }

    #[test]
    fn drained_lookahead_keeps_the_nearest_boundary_without_an_extra_surface() {
        let mut candidates = RetainedDecodedCandidateWindow::new(100);
        candidates.seed(retained_candidate(120, 40));
        let frame = ffmpeg::util::frame::video::Video::empty();
        let mut last = Some(120);
        for pts in [160, 140, 180] {
            assert!(candidates
                .observe(pts, &frame, Path::new("lookahead.mkv"), &mut last)
                .unwrap()
                .is_none());
        }
        let next = candidates.after().unwrap().extent;
        assert_eq!(last, Some(180));
        assert_eq!(
            next,
            DecodedTemporalExtent::from_duration(120, 40).with_successor(140)
        );
        assert!(retained_selection_is_exact_and_confirmed(
            139,
            PreviewDecodeAccessMode::RandomAccessStillFrame,
            Some(next),
            None,
        ));
        assert!(select_decoded_temporal_candidate(
            140,
            PreviewDecodeAccessMode::RandomAccessStillFrame,
            Some(next),
            Some(DecodedTemporalExtent::point(180)),
        )
        .is_none());
    }

    #[test]
    fn candidate_window_keeps_extrema_under_non_monotonic_output() {
        let mut candidates = RetainedDecodedCandidateWindow::new(110);
        for candidate in [
            retained_candidate(130, 1),
            retained_candidate(80, 1),
            retained_candidate(120, 1),
            retained_candidate(100, 1),
            retained_candidate(90, 1),
            retained_candidate(140, 1),
        ] {
            candidates.insert(candidate, true);
        }

        assert_eq!(
            candidates.before().map(|value| value.extent.start_pts),
            Some(100)
        );
        assert_eq!(
            candidates.after().map(|value| value.extent.start_pts),
            Some(120)
        );
        assert_eq!(candidates.after().unwrap().extent.end_pts(), Some(130));

        let mut high_water = None;
        for pts in [130, 80, 120, 100, 140] {
            advance_decoded_pts_high_water(&mut high_water, pts);
        }
        assert_eq!(high_water, Some(140));
    }

    #[test]
    fn retained_neighbors_keep_exact_target_and_first_equal_seed() {
        let reverse = [
            retained_candidate(130, 1),
            retained_candidate(80, 1),
            retained_candidate(110, 10),
        ];
        let playback = [
            retained_candidate(120, 1),
            retained_candidate(100, 1),
            retained_candidate(110, 40),
            retained_candidate(140, 1),
        ];
        let window = RetainedDecodedCandidateWindow::new(110);
        let [before, after] = window.retained_neighbors(reverse.iter().chain(&playback));
        assert!(std::ptr::eq(before.unwrap(), &reverse[2]));
        assert!(std::ptr::eq(after.unwrap(), &playback[0]));
    }

    #[test]
    fn duplicate_pts_keep_first_for_scrub_but_fail_exact_closed() {
        let mut candidates = RetainedDecodedCandidateWindow::new(100);
        candidates.insert(retained_candidate(100, 10), true);
        candidates.insert(retained_candidate(100, 40), true);

        assert_eq!(
            candidates.before().map(|value| value.extent.duration_pts),
            Some(Some(10))
        );
        assert!(candidates
            .validate_exact_ordering(
                Path::new("duplicate-pts.mov"),
                PreviewDecodeAccessMode::RandomAccessStillFrame,
            )
            .is_err());
        candidates
            .validate_exact_ordering(
                Path::new("duplicate-pts.mov"),
                PreviewDecodeAccessMode::ScrubCursor,
            )
            .expect("scrub uses the deterministic first duplicate candidate");
    }
}

#[cfg(test)]
mod scrub_target_tests {
    use super::*;

    #[test]
    fn scrub_keeps_requested_sample_when_nearest_probe_keyframe_is_negative_preroll() {
        let policy =
            PreviewDecodeAccessPolicy::for_access_mode(PreviewDecodeAccessMode::ScrubCursor);
        let index = PreviewSeekIndex::from_probe_keyframes(vec![-41, 79]);
        assert_eq!(index.keyframe_at_or_before(7), Some(-41));
        assert_eq!(policy.decode_target_pts(7), 7);
    }
}

#[cfg(all(test, target_os = "macos"))]
mod native_storage_tests {
    use super::*;
    use std::ffi::c_void;

    #[link(name = "CoreVideo", kind = "framework")]
    unsafe extern "C" {
        fn CVPixelBufferCreate(
            allocator: *const c_void,
            width: usize,
            height: usize,
            format: u32,
            attributes: *const c_void,
            output: *mut *mut c_void,
        ) -> i32;
        fn CVPixelBufferGetDataSize(buffer: *const c_void) -> usize;
        fn CVPixelBufferRelease(buffer: *const c_void);
    }

    struct PixelBuffer(*mut c_void);

    impl Drop for PixelBuffer {
        fn drop(&mut self) {
            // SAFETY: This guard owns the successful Create reference.
            unsafe { CVPixelBufferRelease(self.0) };
        }
    }

    #[test]
    fn retained_corevideo_frame_charges_actual_high_bit_allocation() {
        let mut pointer = std::ptr::null_mut();
        // SAFETY: Valid output pointer and public 16-bit packed 4444 format.
        let status = unsafe {
            CVPixelBufferCreate(
                std::ptr::null(),
                64,
                48,
                u32::from_be_bytes(*b"y416"),
                std::ptr::null(),
                &mut pointer,
            )
        };
        assert_eq!(status, 0);
        assert!(!pointer.is_null());
        let owner = PixelBuffer(pointer);
        // SAFETY: Owner retains the live pixel buffer throughout the test.
        let actual = unsafe { CVPixelBufferGetDataSize(owner.0) };
        assert!(actual >= 64 * 48 * 8);
        let mut frame = ffmpeg::util::frame::video::Video::empty();
        frame.set_format(ffmpeg::util::format::pixel::Pixel::VIDEOTOOLBOX);
        frame.set_width(64);
        frame.set_height(48);
        // SAFETY: The test's owner outlives this borrowed native-frame fixture.
        // No AVBuffer is installed, so AVFrame destruction does not release it.
        unsafe {
            (*frame.as_mut_ptr()).data[3] = owner.0.cast();
        }
        let retained = RetainedDecodedFrame(frame);
        assert_eq!(retained.reserved_bytes(), actual);
        drop(retained);
        drop(owner);
    }
}
