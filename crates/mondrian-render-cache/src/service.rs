use crate::store::{
    StoreLookupDisposition, TimelineRenderCacheStore, TimelineRenderCacheStoreError,
    TimelineRenderCacheUsage,
};
use crate::{TimelineRenderCacheFrame, TimelineRenderCacheIdentity};
use mondrian_core::WorkingColorSpace;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Bounded physical policy for one Timeline render-cache service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimelineRenderCacheConfig {
    /// Absolute owner-selected cache root. The service adds a versioned child namespace.
    pub root: PathBuf,
    /// Maximum compressed bytes retained on disk.
    pub max_disk_bytes: u64,
    /// Caller-available space to leave untouched during atomic publication.
    pub min_free_bytes: u64,
    /// Maximum compressed or decoded bytes accepted for one artifact.
    pub max_artifact_bytes: u64,
    /// Maximum queued lookups/publications behind the active operation.
    pub queue_capacity: usize,
}

impl TimelineRenderCacheConfig {
    /// Validate and freeze one service policy.
    pub fn new(
        root: PathBuf,
        max_disk_bytes: u64,
        max_artifact_bytes: u64,
        queue_capacity: usize,
    ) -> Result<Self, TimelineRenderCacheConfigError> {
        if !root.is_absolute() {
            return Err(TimelineRenderCacheConfigError::RelativeRoot(root));
        }
        if max_disk_bytes == 0 {
            return Err(TimelineRenderCacheConfigError::ZeroDiskBudget);
        }
        if max_artifact_bytes == 0 || max_artifact_bytes > max_disk_bytes {
            return Err(TimelineRenderCacheConfigError::ArtifactBudget {
                artifact: max_artifact_bytes,
                disk: max_disk_bytes,
            });
        }
        if queue_capacity == 0 {
            return Err(TimelineRenderCacheConfigError::ZeroQueueCapacity);
        }
        Ok(Self {
            root,
            max_disk_bytes,
            min_free_bytes: 0,
            max_artifact_bytes,
            queue_capacity,
        })
    }
}

/// Invalid physical cache policy.
#[derive(Debug, thiserror::Error)]
pub enum TimelineRenderCacheConfigError {
    /// Cache roots are frozen before worker admission.
    #[error("Timeline render-cache root must be absolute: {0}")]
    RelativeRoot(PathBuf),
    /// A zero-byte store cannot publish any artifact.
    #[error("Timeline render-cache disk budget must be non-zero")]
    ZeroDiskBudget,
    /// Per-artifact bound must be non-zero and no larger than the store.
    #[error("Timeline render-cache artifact budget {artifact} is invalid for disk budget {disk}")]
    ArtifactBudget { artifact: u64, disk: u64 },
    /// A zero-capacity command queue cannot admit work.
    #[error("Timeline render-cache queue capacity must be non-zero")]
    ZeroQueueCapacity,
}

/// Non-blocking command admission outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimelineRenderCacheSubmission {
    /// Work entered the independently bounded cache queue.
    Scheduled,
    /// Equivalent work is queued or executing already.
    AlreadyPending,
    /// The cache queue has no optional capacity; ordinary rendering should continue.
    Busy,
    /// Worker startup or connectivity was lost; ordinary rendering should continue.
    Disconnected,
}

/// Terminal lookup outcome for one exact content identity.
pub enum TimelineRenderCacheLookup {
    /// Verified working-linear artifact.
    Hit(TimelineRenderCacheFrame),
    /// No artifact exists.
    Miss,
    /// An invalid artifact was removed without invalidating unrelated identities.
    CorruptRemoved { detail: String },
}

/// Pollable terminal result from the background service.
pub enum TimelineRenderCacheResult {
    /// Lookup completed without blocking the caller thread.
    Lookup {
        /// Exact requested content identity.
        identity: TimelineRenderCacheIdentity,
        /// Verified/missing/corrupt disposition.
        result: TimelineRenderCacheLookup,
    },
    /// A complete artifact was durably published, then local pressure eviction ran.
    Published {
        /// Exact published content identity.
        identity: TimelineRenderCacheIdentity,
        /// Compressed artifact size.
        artifact_bytes: u64,
    },
    /// Cache work failed; the production renderer remains authoritative.
    Failed {
        /// Identity whose optional cache work failed.
        identity: TimelineRenderCacheIdentity,
        /// Stable diagnostic detail.
        detail: String,
    },
}

/// Point-in-time service and physical residency evidence.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct TimelineRenderCacheDiagnostics {
    /// Lookup commands admitted.
    pub lookup_submissions: u64,
    /// Publication commands admitted.
    pub publication_submissions: u64,
    /// Commands rejected by queue pressure.
    pub busy_rejections: u64,
    /// Verified artifact hits.
    pub hits: u64,
    /// Artifact misses.
    pub misses: u64,
    /// Corrupt artifacts removed locally.
    pub corruptions: u64,
    /// Durable artifact publications.
    pub publications: u64,
    /// Optional cache operation failures.
    pub failures: u64,
    /// Entries evicted under disk pressure.
    pub evicted_entries: u64,
    /// Bytes evicted under disk pressure.
    pub evicted_bytes: u64,
    /// Current indexed artifact count.
    pub resident_entries: u64,
    /// Current indexed compressed bytes.
    pub resident_bytes: u64,
    /// Terminal results dropped because the result queue was not polled.
    pub dropped_results: u64,
}

#[derive(Default)]
struct SharedDiagnostics {
    lookup_submissions: AtomicU64,
    publication_submissions: AtomicU64,
    busy_rejections: AtomicU64,
    hits: AtomicU64,
    misses: AtomicU64,
    corruptions: AtomicU64,
    publications: AtomicU64,
    failures: AtomicU64,
    evicted_entries: AtomicU64,
    evicted_bytes: AtomicU64,
    resident_entries: AtomicU64,
    resident_bytes: AtomicU64,
    dropped_results: AtomicU64,
}

impl SharedDiagnostics {
    fn snapshot(&self) -> TimelineRenderCacheDiagnostics {
        TimelineRenderCacheDiagnostics {
            lookup_submissions: self.lookup_submissions.load(Ordering::Relaxed),
            publication_submissions: self.publication_submissions.load(Ordering::Relaxed),
            busy_rejections: self.busy_rejections.load(Ordering::Relaxed),
            hits: self.hits.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
            corruptions: self.corruptions.load(Ordering::Relaxed),
            publications: self.publications.load(Ordering::Relaxed),
            failures: self.failures.load(Ordering::Relaxed),
            evicted_entries: self.evicted_entries.load(Ordering::Relaxed),
            evicted_bytes: self.evicted_bytes.load(Ordering::Relaxed),
            resident_entries: self.resident_entries.load(Ordering::Relaxed),
            resident_bytes: self.resident_bytes.load(Ordering::Relaxed),
            dropped_results: self.dropped_results.load(Ordering::Relaxed),
        }
    }
}

enum CacheCommand {
    Lookup {
        identity: TimelineRenderCacheIdentity,
        color_space: WorkingColorSpace,
    },
    Publish(TimelineRenderCacheFrame),
    Clear(mpsc::SyncSender<Result<TimelineRenderCacheUsage, String>>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum PendingKind {
    Lookup,
    Publish,
}

type PendingSet = Arc<Mutex<HashSet<(TimelineRenderCacheIdentity, PendingKind)>>>;

/// Independently bounded background owner for persistent Timeline render-cache I/O.
pub struct TimelineRenderCacheService {
    config: TimelineRenderCacheConfig,
    commands: Option<mpsc::SyncSender<CacheCommand>>,
    results: Option<mpsc::Receiver<TimelineRenderCacheResult>>,
    pending: PendingSet,
    diagnostics: Arc<SharedDiagnostics>,
    worker: Option<JoinHandle<()>>,
}

/// Non-blocking completion of one explicitly requested cache clear.
pub struct TimelineRenderCacheClearTicket {
    completion: mpsc::Receiver<Result<TimelineRenderCacheUsage, String>>,
}

impl TimelineRenderCacheClearTicket {
    /// Pending returns None, including while earlier cache commands drain.
    pub fn try_poll(&self) -> Option<Result<TimelineRenderCacheUsage, String>> {
        match self.completion.try_recv() {
            Ok(result) => Some(result),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                Some(Err("cache maintenance worker disconnected".to_owned()))
            }
        }
    }
}

/// Synchronous terminal evidence for the cache service's sole worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TimelineRenderCacheShutdownEvidence {
    /// Whether this service instance owned a worker when shutdown began.
    pub worker_started: bool,
    /// Whether the worker was synchronously joined by the caller.
    pub worker_terminated: bool,
    /// Whether joining observed a worker panic.
    pub worker_panicked: bool,
    /// Whether joining was impossible because shutdown ran on the worker itself.
    pub current_thread_skipped: bool,
    /// Whether the absolute shutdown deadline elapsed before worker return was observed.
    pub timed_out: bool,
    /// Whether the worker handle was detached without terminal join evidence.
    pub detached: bool,
}

impl TimelineRenderCacheShutdownEvidence {
    /// Whether every started worker returned without panic or detachment.
    pub const fn all_workers_terminated(self) -> bool {
        !self.worker_started
            || (self.worker_terminated
                && !self.worker_panicked
                && !self.current_thread_skipped
                && !self.timed_out
                && !self.detached)
    }
}

impl TimelineRenderCacheService {
    /// Start one cache worker. Filesystem scanning and all artifact work occur on it.
    pub fn start(config: TimelineRenderCacheConfig) -> Result<Self, std::io::Error> {
        Self::start_with_notifier(config, Arc::new(|| {}))
    }

    /// Start one cache worker with a lightweight result-availability callback.
    ///
    /// The callback carries no payload or authority; it may only wake the
    /// consumer that subsequently polls [`Self::try_poll`].
    pub fn start_with_notifier(
        config: TimelineRenderCacheConfig,
        notifier: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Self, std::io::Error> {
        let capacity = config.queue_capacity;
        let active_config = config.clone();
        let (command_tx, command_rx) = mpsc::sync_channel(capacity);
        // The command bound covers work waiting behind the worker. One more
        // command can be executing concurrently, so every admitted operation
        // needs a terminal-result slot even when the consumer has not polled
        // between completions.
        let result_capacity = capacity.saturating_add(1);
        let (result_tx, result_rx) = mpsc::sync_channel(result_capacity);
        let pending = Arc::new(Mutex::new(HashSet::new()));
        let diagnostics = Arc::new(SharedDiagnostics::default());
        let worker_pending = Arc::clone(&pending);
        let worker_diagnostics = Arc::clone(&diagnostics);
        let worker = thread::Builder::new()
            .name("mondrian-timeline-render-cache".to_owned())
            .spawn(move || {
                cache_worker(
                    config,
                    command_rx,
                    result_tx,
                    worker_pending,
                    worker_diagnostics,
                    notifier,
                );
            })?;
        Ok(Self {
            config: active_config,
            commands: Some(command_tx),
            results: Some(result_rx),
            pending,
            diagnostics,
            worker: Some(worker),
        })
    }

    /// Request an asynchronous verified lookup.
    pub fn lookup(
        &self,
        identity: TimelineRenderCacheIdentity,
        color_space: WorkingColorSpace,
    ) -> TimelineRenderCacheSubmission {
        self.submit(
            identity,
            PendingKind::Lookup,
            CacheCommand::Lookup { identity, color_space },
        )
    }

    /// Request asynchronous compression and durable publication.
    pub fn publish(&self, frame: TimelineRenderCacheFrame) -> TimelineRenderCacheSubmission {
        let identity = frame.identity();
        self.submit(identity, PendingKind::Publish, CacheCommand::Publish(frame))
    }

    /// The immutable policy currently owned by this worker.
    pub fn config(&self) -> &TimelineRenderCacheConfig {
        &self.config
    }

    /// Queue explicit maintenance through the same bounded filesystem owner.
    /// The terminal is independent of optional Preview results and cannot be
    /// evicted by their queue pressure.
    pub fn request_clear(
        &self,
    ) -> Result<TimelineRenderCacheClearTicket, TimelineRenderCacheSubmission> {
        let commands = self.commands.as_ref().ok_or(TimelineRenderCacheSubmission::Disconnected)?;
        let (send, completion) = mpsc::sync_channel(1);
        match commands.try_send(CacheCommand::Clear(send)) {
            Ok(()) => Ok(TimelineRenderCacheClearTicket { completion }),
            Err(mpsc::TrySendError::Full(_)) => {
                self.diagnostics.busy_rejections.fetch_add(1, Ordering::Relaxed);
                Err(TimelineRenderCacheSubmission::Busy)
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {
                Err(TimelineRenderCacheSubmission::Disconnected)
            }
        }
    }

    /// Poll one terminal without waiting.
    pub fn try_poll(&self) -> Option<TimelineRenderCacheResult> {
        self.results.as_ref()?.try_recv().ok()
    }

    /// Snapshot bounded cache health and residency.
    pub fn diagnostics(&self) -> TimelineRenderCacheDiagnostics {
        self.diagnostics.snapshot()
    }

    /// Close command admission and disconnect result delivery without waiting.
    ///
    /// Calling this more than once is harmless. The worker observes shutdown
    /// after its current filesystem operation returns and the command channel
    /// is drained or disconnected.
    pub fn begin_shutdown(&mut self) {
        self.commands.take();
        self.results.take();
    }

    /// Close admission and synchronously reclaim the cache worker.
    pub fn shutdown_and_wait(mut self) -> TimelineRenderCacheShutdownEvidence {
        self.stop_worker()
    }

    /// Close admission and reclaim the cache worker only until `deadline`.
    ///
    /// The worker is joined only after [`JoinHandle::is_finished`] proves the
    /// join cannot block. A worker still active at the absolute deadline is
    /// detached and reported fail-closed in the returned evidence.
    pub fn shutdown_until(mut self, deadline: Instant) -> TimelineRenderCacheShutdownEvidence {
        self.begin_shutdown();
        self.stop_worker_until(deadline)
    }

    fn stop_worker(&mut self) -> TimelineRenderCacheShutdownEvidence {
        self.begin_shutdown();
        let Some(worker) = self.worker.take() else {
            return no_worker_shutdown_evidence();
        };
        if worker.thread().id() == thread::current().id() {
            drop(worker);
            return TimelineRenderCacheShutdownEvidence {
                worker_started: true,
                worker_terminated: false,
                worker_panicked: false,
                current_thread_skipped: true,
                timed_out: false,
                detached: true,
            };
        }
        let worker_panicked = worker.join().is_err();
        TimelineRenderCacheShutdownEvidence {
            worker_started: true,
            worker_terminated: true,
            worker_panicked,
            current_thread_skipped: false,
            timed_out: false,
            detached: false,
        }
    }

    fn stop_worker_until(&mut self, deadline: Instant) -> TimelineRenderCacheShutdownEvidence {
        let Some(worker) = self.worker.take() else {
            return no_worker_shutdown_evidence();
        };
        if worker.thread().id() == thread::current().id() {
            drop(worker);
            return TimelineRenderCacheShutdownEvidence {
                worker_started: true,
                worker_terminated: false,
                worker_panicked: false,
                current_thread_skipped: true,
                timed_out: false,
                detached: true,
            };
        }

        loop {
            if worker.is_finished() {
                let worker_panicked = worker.join().is_err();
                return TimelineRenderCacheShutdownEvidence {
                    worker_started: true,
                    worker_terminated: true,
                    worker_panicked,
                    current_thread_skipped: false,
                    timed_out: false,
                    detached: false,
                };
            }
            let now = Instant::now();
            if now >= deadline {
                drop(worker);
                return TimelineRenderCacheShutdownEvidence {
                    worker_started: true,
                    worker_terminated: false,
                    worker_panicked: false,
                    current_thread_skipped: false,
                    timed_out: true,
                    detached: true,
                };
            }
            thread::sleep((deadline - now).min(Duration::from_millis(1)));
        }
    }

    fn submit(
        &self,
        identity: TimelineRenderCacheIdentity,
        kind: PendingKind,
        command: CacheCommand,
    ) -> TimelineRenderCacheSubmission {
        let mut pending = lock_pending(&self.pending);
        if !pending.insert((identity, kind)) {
            return TimelineRenderCacheSubmission::AlreadyPending;
        }
        let Some(commands) = self.commands.as_ref() else {
            pending.remove(&(identity, kind));
            return TimelineRenderCacheSubmission::Disconnected;
        };
        match commands.try_send(command) {
            Ok(()) => {
                match kind {
                    PendingKind::Lookup => {
                        self.diagnostics.lookup_submissions.fetch_add(1, Ordering::Relaxed);
                    }
                    PendingKind::Publish => {
                        self.diagnostics.publication_submissions.fetch_add(1, Ordering::Relaxed);
                    }
                }
                TimelineRenderCacheSubmission::Scheduled
            }
            Err(mpsc::TrySendError::Full(_)) => {
                pending.remove(&(identity, kind));
                self.diagnostics.busy_rejections.fetch_add(1, Ordering::Relaxed);
                TimelineRenderCacheSubmission::Busy
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {
                pending.remove(&(identity, kind));
                TimelineRenderCacheSubmission::Disconnected
            }
        }
    }
}

const fn no_worker_shutdown_evidence() -> TimelineRenderCacheShutdownEvidence {
    TimelineRenderCacheShutdownEvidence {
        worker_started: false,
        worker_terminated: true,
        worker_panicked: false,
        current_thread_skipped: false,
        timed_out: false,
        detached: false,
    }
}

impl Drop for TimelineRenderCacheService {
    fn drop(&mut self) {
        self.begin_shutdown();
        let evidence = self.stop_worker_until(Instant::now());
        if evidence.worker_panicked {
            tracing::warn!("Timeline render-cache worker panicked during shutdown");
        }
        if evidence.current_thread_skipped {
            tracing::warn!("Timeline render-cache shutdown detached its current worker thread");
        }
        if evidence.timed_out || evidence.detached {
            tracing::warn!("Timeline render-cache worker detached during ordinary shutdown");
        }
    }
}

fn cache_worker(
    config: TimelineRenderCacheConfig,
    commands: mpsc::Receiver<CacheCommand>,
    results: mpsc::SyncSender<TimelineRenderCacheResult>,
    pending: PendingSet,
    diagnostics: Arc<SharedDiagnostics>,
    notifier: Arc<dyn Fn() + Send + Sync>,
) {
    let mut store = TimelineRenderCacheStore::open(
        &config.root,
        config.max_disk_bytes,
        config.max_artifact_bytes,
    );
    if let Ok(store) = &mut store {
        store.min_free_bytes = config.min_free_bytes;
        update_residency(&diagnostics, store);
    }
    while let Ok(command) = commands.recv() {
        let (identity, kind, result) = match command {
            CacheCommand::Lookup { identity, color_space } => {
                let result = execute_lookup(&mut store, identity, color_space, &diagnostics);
                (identity, PendingKind::Lookup, result)
            }
            CacheCommand::Publish(frame) => {
                let identity = frame.identity();
                let result = execute_publication(&mut store, &frame, &diagnostics);
                (identity, PendingKind::Publish, result)
            }
            CacheCommand::Clear(completion) => {
                let result = match &mut store {
                    Ok(store) => {
                        let result =
                            store.clear_owned_artifacts().map_err(|error| error.to_string());
                        update_residency(&diagnostics, store);
                        result
                    }
                    Err(error) => Err(error.to_string()),
                };
                if result.is_err() {
                    diagnostics.failures.fetch_add(1, Ordering::Relaxed);
                }
                let _ = completion.try_send(result);
                notifier();
                continue;
            }
        };
        lock_pending(&pending).remove(&(identity, kind));
        if results.try_send(result).is_err() {
            diagnostics.dropped_results.fetch_add(1, Ordering::Relaxed);
        } else {
            notifier();
        }
    }
}

fn execute_lookup(
    store: &mut Result<TimelineRenderCacheStore, TimelineRenderCacheStoreError>,
    identity: TimelineRenderCacheIdentity,
    color_space: WorkingColorSpace,
    diagnostics: &SharedDiagnostics,
) -> TimelineRenderCacheResult {
    let Some(store) = store.as_mut().ok() else {
        diagnostics.failures.fetch_add(1, Ordering::Relaxed);
        return TimelineRenderCacheResult::Failed { identity, detail: store_error_detail(store) };
    };
    match store.lookup(identity, color_space) {
        Ok(lookup) => {
            update_residency(diagnostics, store);
            let result = match lookup.disposition {
                StoreLookupDisposition::Hit => {
                    diagnostics.hits.fetch_add(1, Ordering::Relaxed);
                    match lookup.frame {
                        Some(frame) => TimelineRenderCacheLookup::Hit(frame),
                        None => {
                            diagnostics.failures.fetch_add(1, Ordering::Relaxed);
                            return TimelineRenderCacheResult::Failed {
                                identity,
                                detail: "cache Store reported Hit without a frame".to_owned(),
                            };
                        }
                    }
                }
                StoreLookupDisposition::Miss => {
                    diagnostics.misses.fetch_add(1, Ordering::Relaxed);
                    TimelineRenderCacheLookup::Miss
                }
                StoreLookupDisposition::CorruptRemoved => {
                    diagnostics.corruptions.fetch_add(1, Ordering::Relaxed);
                    TimelineRenderCacheLookup::CorruptRemoved {
                        detail: lookup
                            .detail
                            .unwrap_or_else(|| "invalid cache artifact".to_owned()),
                    }
                }
            };
            TimelineRenderCacheResult::Lookup { identity, result }
        }
        Err(error) => {
            diagnostics.failures.fetch_add(1, Ordering::Relaxed);
            TimelineRenderCacheResult::Failed { identity, detail: error.to_string() }
        }
    }
}

fn execute_publication(
    store: &mut Result<TimelineRenderCacheStore, TimelineRenderCacheStoreError>,
    frame: &TimelineRenderCacheFrame,
    diagnostics: &SharedDiagnostics,
) -> TimelineRenderCacheResult {
    let identity = frame.identity();
    let Some(store) = store.as_mut().ok() else {
        diagnostics.failures.fetch_add(1, Ordering::Relaxed);
        return TimelineRenderCacheResult::Failed { identity, detail: store_error_detail(store) };
    };
    let result = store.publish(frame);
    // Even a failed publication can have evicted entries while making room.
    update_residency(diagnostics, store);
    match result {
        Ok(publication) => {
            diagnostics.publications.fetch_add(1, Ordering::Relaxed);
            TimelineRenderCacheResult::Published {
                identity,
                artifact_bytes: publication.artifact_bytes,
            }
        }
        Err(error) => {
            diagnostics.failures.fetch_add(1, Ordering::Relaxed);
            TimelineRenderCacheResult::Failed { identity, detail: error.to_string() }
        }
    }
}

fn store_error_detail(
    store: &Result<TimelineRenderCacheStore, TimelineRenderCacheStoreError>,
) -> String {
    store
        .as_ref()
        .err()
        .map(ToString::to_string)
        .unwrap_or_else(|| "Timeline render-cache Store is unavailable".to_owned())
}

fn update_residency(diagnostics: &SharedDiagnostics, store: &TimelineRenderCacheStore) {
    diagnostics.evicted_entries.store(store.evicted_entries, Ordering::Relaxed);
    diagnostics.evicted_bytes.store(store.evicted_bytes, Ordering::Relaxed);
    diagnostics.resident_entries.store(store.resident_entries(), Ordering::Relaxed);
    diagnostics.resident_bytes.store(store.resident_bytes(), Ordering::Relaxed);
}

fn lock_pending(
    pending: &PendingSet,
) -> MutexGuard<'_, HashSet<(TimelineRenderCacheIdentity, PendingKind)>> {
    pending.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_core::WorkingRgbaF32Frame;
    use std::time::{Duration, Instant};

    fn service(root: PathBuf) -> TimelineRenderCacheService {
        TimelineRenderCacheService::start(
            TimelineRenderCacheConfig::new(root, 1_048_576, 1_048_576, 2).expect("config"),
        )
        .expect("service")
    }

    fn frame() -> TimelineRenderCacheFrame {
        TimelineRenderCacheFrame::new(
            TimelineRenderCacheIdentity::from_digest([9; 32]),
            WorkingRgbaF32Frame {
                sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
                alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
                width: 16,
                height: 16,
                data: vec![[0.25, 0.5, 1.0, 1.0]; 256],
                color_space: WorkingColorSpace::LinearRec709,
            },
        )
        .expect("frame")
    }

    fn wait_result(service: &TimelineRenderCacheService) -> TimelineRenderCacheResult {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(result) = service.try_poll() {
                return result;
            }
            assert!(Instant::now() < deadline, "cache result timed out");
            std::thread::yield_now();
        }
    }

    #[test]
    fn worker_publishes_then_returns_verified_hit() {
        let temp = tempfile::tempdir().expect("tempdir");
        let service = service(temp.path().to_path_buf());
        let frame = frame();
        assert_eq!(
            service.publish(frame.clone()),
            TimelineRenderCacheSubmission::Scheduled
        );
        assert!(matches!(
            wait_result(&service),
            TimelineRenderCacheResult::Published { .. }
        ));
        assert_eq!(
            service.lookup(frame.identity(), WorkingColorSpace::LinearRec709),
            TimelineRenderCacheSubmission::Scheduled
        );
        let result = wait_result(&service);
        assert!(matches!(
            result,
            TimelineRenderCacheResult::Lookup { result: TimelineRenderCacheLookup::Hit(_), .. }
        ));
        let diagnostics = service.diagnostics();
        assert_eq!(diagnostics.publications, 1);
        assert_eq!(diagnostics.hits, 1);
        assert_eq!(diagnostics.resident_entries, 1);
    }

    #[test]
    fn clear_is_serialized_with_the_live_namespace_and_preserves_foreign_files() {
        let temp = tempfile::tempdir().expect("tempdir");
        let foreign = temp.path().join("user-file.txt");
        std::fs::write(&foreign, b"retained").unwrap();
        let service = service(temp.path().to_path_buf());
        let frame = frame();
        assert_eq!(
            service.publish(frame.clone()),
            TimelineRenderCacheSubmission::Scheduled
        );
        assert!(matches!(
            wait_result(&service),
            TimelineRenderCacheResult::Published { .. }
        ));
        let resident = service.diagnostics();
        assert_eq!(resident.resident_entries, 1);
        let ticket = service.request_clear().expect("live clear queued");
        let deadline = Instant::now() + Duration::from_secs(5);
        let cleared = loop {
            if let Some(result) = ticket.try_poll() {
                break result.expect("clear completion");
            }
            assert!(Instant::now() < deadline, "clear timed out");
            std::thread::yield_now();
        };
        assert_eq!(cleared.entries, resident.resident_entries);
        assert_eq!(cleared.bytes, resident.resident_bytes);
        assert_eq!(service.diagnostics().resident_entries, 0);
        assert_eq!(service.diagnostics().resident_bytes, 0);
        assert_eq!(std::fs::read(&foreign).unwrap(), b"retained");
        assert_eq!(
            service.lookup(frame.identity(), WorkingColorSpace::LinearRec709),
            TimelineRenderCacheSubmission::Scheduled
        );
        assert!(matches!(
            wait_result(&service),
            TimelineRenderCacheResult::Lookup { result: TimelineRenderCacheLookup::Miss, .. }
        ));
        assert_eq!(
            service.publish(frame),
            TimelineRenderCacheSubmission::Scheduled
        );
        assert!(matches!(
            wait_result(&service),
            TimelineRenderCacheResult::Published { .. }
        ));
        assert!(service.shutdown_and_wait().all_workers_terminated());
    }

    #[test]
    fn duplicate_identity_is_deduplicated_while_pending() {
        let temp = tempfile::tempdir().expect("tempdir");
        let service = service(temp.path().to_path_buf());
        let frame = frame();
        assert_eq!(
            service.publish(frame.clone()),
            TimelineRenderCacheSubmission::Scheduled
        );
        assert_eq!(
            service.publish(frame),
            TimelineRenderCacheSubmission::AlreadyPending
        );
        let _ = wait_result(&service);
    }

    #[test]
    fn result_queue_holds_active_operation_plus_all_queued_operations() {
        let temp = tempfile::tempdir().expect("tempdir");
        let service = service(temp.path().to_path_buf());
        let identities = [
            TimelineRenderCacheIdentity::from_digest([1; 32]),
            TimelineRenderCacheIdentity::from_digest([2; 32]),
            TimelineRenderCacheIdentity::from_digest([3; 32]),
        ];

        for identity in identities {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                match service.lookup(identity, WorkingColorSpace::LinearRec709) {
                    TimelineRenderCacheSubmission::Scheduled => break,
                    TimelineRenderCacheSubmission::Busy => {
                        assert!(Instant::now() < deadline, "cache admission timed out");
                        std::thread::yield_now();
                    }
                    outcome => panic!("unexpected cache admission outcome: {outcome:?}"),
                }
            }
        }

        let deadline = Instant::now() + Duration::from_secs(5);
        while service.diagnostics().misses < identities.len() as u64 {
            assert!(Instant::now() < deadline, "cache completion timed out");
            std::thread::yield_now();
        }
        assert_eq!(service.diagnostics().dropped_results, 0);
        for _ in identities {
            assert!(matches!(
                wait_result(&service),
                TimelineRenderCacheResult::Lookup { result: TimelineRenderCacheLookup::Miss, .. }
            ));
        }
    }

    #[test]
    fn synchronous_shutdown_returns_worker_terminal_evidence() {
        let temp = tempfile::tempdir().expect("tempdir");
        let evidence = service(temp.path().to_path_buf()).shutdown_and_wait();

        assert!(evidence.worker_started);
        assert!(evidence.worker_terminated);
        assert!(!evidence.worker_panicked);
        assert!(!evidence.current_thread_skipped);
        assert!(!evidence.timed_out);
        assert!(!evidence.detached);
        assert!(evidence.all_workers_terminated());
    }

    #[test]
    fn bounded_shutdown_closes_admission_and_returns_clean_terminal_evidence() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut service = service(temp.path().to_path_buf());

        service.begin_shutdown();
        assert_eq!(
            service.lookup(
                TimelineRenderCacheIdentity::from_digest([7; 32]),
                WorkingColorSpace::LinearRec709,
            ),
            TimelineRenderCacheSubmission::Disconnected
        );
        let evidence = service.shutdown_until(Instant::now() + Duration::from_secs(1));

        assert!(evidence.worker_started);
        assert!(evidence.worker_terminated);
        assert!(!evidence.worker_panicked);
        assert!(!evidence.current_thread_skipped);
        assert!(!evidence.timed_out);
        assert!(!evidence.detached);
        assert!(evidence.all_workers_terminated());
    }

    #[test]
    fn bounded_shutdown_times_out_and_detaches_a_blocked_worker() {
        let (command_tx, command_rx) = mpsc::sync_channel(1);
        let (_result_tx, result_rx) = mpsc::sync_channel(1);
        let (entered_tx, entered_rx) = mpsc::sync_channel(0);
        let (release_tx, release_rx) = mpsc::sync_channel(0);
        let (finished_tx, finished_rx) = mpsc::sync_channel(0);
        let worker = thread::Builder::new()
            .name("mondrian-render-cache-blocked-shutdown-test".to_owned())
            .spawn(move || {
                entered_tx.send(()).expect("report worker entry");
                release_rx.recv().expect("release blocked worker");
                let admission_closed =
                    matches!(command_rx.try_recv(), Err(mpsc::TryRecvError::Disconnected));
                finished_tx.send(admission_closed).expect("report worker finish");
            })
            .expect("blocked worker");
        entered_rx.recv().expect("worker entered");
        let root = tempfile::tempdir().expect("tempdir");
        let service = TimelineRenderCacheService {
            config: TimelineRenderCacheConfig::new(root.path().to_owned(), 1_048_576, 1_048_576, 2)
                .expect("config"),
            commands: Some(command_tx),
            results: Some(result_rx),
            pending: Arc::new(Mutex::new(HashSet::new())),
            diagnostics: Arc::new(SharedDiagnostics::default()),
            worker: Some(worker),
        };

        let deadline = Instant::now() + Duration::from_millis(5);
        let evidence = service.shutdown_until(deadline);

        assert!(evidence.worker_started);
        assert!(!evidence.worker_terminated);
        assert!(!evidence.worker_panicked);
        assert!(!evidence.current_thread_skipped);
        assert!(evidence.timed_out);
        assert!(evidence.detached);
        assert!(!evidence.all_workers_terminated());

        release_tx.send(()).expect("release detached worker");
        assert!(
            finished_rx
                .recv_timeout(Duration::from_secs(1))
                .expect("detached worker finished after release"),
            "shutdown must close command admission before waiting"
        );
    }
}
