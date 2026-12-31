//! Bounded background generation for Preview Basic Title sources.
//!
//! The worker owns the font session and raster cache. Timeline execution sees
//! only exhaustive Ready/Pending/Unavailable outcomes, so font discovery,
//! shaping, and pixel allocation never run on the Window thread.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Instant;

use mondrian_core::{EvaluatedBasicTitle, Resolution, WorkingColorSpace};
use mondrian_renderer::{
    basic_title_raster_request_identity, BasicTitleRasterError, BasicTitleRasterFrame,
    BasicTitleRasterMetadata, BasicTitleRasterRequestIdentity, BasicTitleRasterizer,
};

use super::preview_runtime::PreviewOwnedWorkerShutdown;
use super::preview_work_notification::PreviewWorkNotifier;

const TITLE_JOB_QUEUE_CAPACITY: usize = 2;
const TITLE_RESULT_CACHE_ENTRIES: usize = 64;
const TITLE_RESULT_CACHE_BYTES: usize = 128 * 1024 * 1024;
const TITLE_MAX_RESULTS_PER_POLL: usize = 8;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PreviewTitleRasterRequest {
    pub(crate) title: EvaluatedBasicTitle,
    pub(crate) author_resolution: Resolution,
    pub(crate) sample_aspect_ratio: mondrian_core::SampleAspectRatio,
    pub(crate) title_safe_margin: f32,
    pub(crate) sampled_resolution: Resolution,
    pub(crate) working_color_space: WorkingColorSpace,
}

impl PreviewTitleRasterRequest {
    pub(crate) fn identity(&self) -> BasicTitleRasterRequestIdentity {
        basic_title_raster_request_identity(
            &self.title,
            self.author_resolution,
            self.title_safe_margin,
            self.sampled_resolution,
            self.working_color_space,
            self.sample_aspect_ratio,
        )
    }
}

#[derive(Debug, Clone)]
pub(crate) enum PreviewTitleRasterOutcome {
    Ready(BasicTitleRasterFrame),
    Pending,
    Unavailable(PreviewTitleRasterFailure),
}

/// Geometry replies lend no working-pixel backing or Viewer authority.
#[derive(Debug, Clone)]
pub(crate) enum PreviewTitleMetadataOutcome {
    Ready(BasicTitleRasterMetadata),
    Pending,
    Unavailable(PreviewTitleRasterFailure),
}

#[derive(Debug, Clone)]
pub(crate) enum PreviewTitleRasterFailure {
    Raster(BasicTitleRasterError),
    Worker(String),
}

impl std::fmt::Display for PreviewTitleRasterFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Raster(error) => error.fmt(formatter),
            Self::Worker(detail) => formatter.write_str(detail),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct PreviewTitleTaskPoll {
    /// A retained title identity became Ready or Failed.
    ///
    /// The Runtime must combine this with current candidate-pending authority;
    /// a late cache fill is not by itself permission to repaint the Window.
    pub(crate) candidate_progress: bool,
    pub(crate) needs_follow_up_poll: bool,
}

impl PreviewTitleTaskPoll {
    /// Convert cache progress into a retry edge only while a Viewer candidate
    /// is actually waiting on asynchronous inputs.
    pub(crate) const fn candidate_retry_required(self, candidate_pending: bool) -> bool {
        self.candidate_progress && candidate_pending
    }
}

enum PreviewTitleCacheState {
    Pending,
    Ready(BasicTitleRasterFrame),
    Metadata(BasicTitleRasterMetadata),
    Failed(PreviewTitleRasterFailure),
}

struct PreviewTitleCacheEntry {
    state: PreviewTitleCacheState,
}

/// Presentation-only observation of the worker's real font namespace.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) enum TitleFontCatalogState {
    #[default]
    Unrequested,
    Loading,
    Ready(Arc<[String]>),
    Unavailable(String),
}

enum PreviewTitleTaskResult {
    FontCatalog(Arc<[String]>),
    Pixels {
        identity: BasicTitleRasterRequestIdentity,
        result: Result<BasicTitleRasterFrame, BasicTitleRasterError>,
    },
    Metadata {
        identity: BasicTitleRasterRequestIdentity,
        result: Result<BasicTitleRasterMetadata, BasicTitleRasterError>,
    },
}

enum PreviewTitleJob {
    Raster {
        request: Box<PreviewTitleRasterRequest>,
        with_pixels: bool,
    },
    FontCatalog,
}

pub(crate) struct PreviewTitleTask {
    jobs: Option<mpsc::SyncSender<PreviewTitleJob>>,
    worker_jobs: Option<mpsc::Receiver<PreviewTitleJob>>,
    results: mpsc::Receiver<PreviewTitleTaskResult>,
    result_sender: Option<mpsc::Sender<PreviewTitleTaskResult>>,
    work_notifier: PreviewWorkNotifier,
    worker: Option<JoinHandle<()>>,
    stop: Arc<AtomicBool>,
    worker_start_failure: Option<String>,
    font_catalog: TitleFontCatalogState,
    cache: HashMap<BasicTitleRasterRequestIdentity, PreviewTitleCacheEntry>,
    completed_order: VecDeque<BasicTitleRasterRequestIdentity>,
    completed_bytes: usize,
    cache_byte_budget: usize,
}

#[cfg(test)]
impl std::fmt::Debug for PreviewTitleTask {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let pending = self
            .cache
            .values()
            .filter(|entry| matches!(entry.state, PreviewTitleCacheState::Pending))
            .count();
        formatter
            .debug_struct("PreviewTitleTask")
            .field("worker_started", &self.worker.is_some())
            .field(
                "worker_finished",
                &self.worker.as_ref().map(JoinHandle::is_finished),
            )
            .field("worker_start_failure", &self.worker_start_failure)
            .field("stopped", &self.stop.load(Ordering::Acquire))
            .field("pending", &pending)
            .field("completed", &self.completed_order.len())
            .field("completed_bytes", &self.completed_bytes)
            .finish_non_exhaustive()
    }
}

impl Default for PreviewTitleTask {
    fn default() -> Self {
        Self::with_notifier(PreviewWorkNotifier::default())
    }
}

impl PreviewTitleTask {
    /// Create a title task publishing into the Runtime's shared work watch.
    pub(crate) fn with_notifier(work_notifier: PreviewWorkNotifier) -> Self {
        let (job_sender, job_receiver) = mpsc::sync_channel(TITLE_JOB_QUEUE_CAPACITY);
        let (result_sender, result_receiver) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        Self {
            jobs: Some(job_sender),
            worker_jobs: Some(job_receiver),
            results: result_receiver,
            result_sender: Some(result_sender),
            work_notifier,
            worker: None,
            stop,
            worker_start_failure: None,
            font_catalog: TitleFontCatalogState::Unrequested,
            cache: HashMap::new(),
            completed_order: VecDeque::new(),
            completed_bytes: 0,
            cache_byte_budget: TITLE_RESULT_CACHE_BYTES,
        }
    }

    /// Admit one lazy catalog job on the existing raster owner. A full queue
    /// remains retryable when its next completion wakes the host.
    pub(crate) fn request_font_catalog(&mut self) {
        if !matches!(self.font_catalog, TitleFontCatalogState::Unrequested) {
            return;
        }
        if let Err(error) = self.ensure_worker() {
            self.font_catalog = TitleFontCatalogState::Unavailable(error);
            return;
        }
        let Some(jobs) = self.jobs.as_ref() else {
            self.font_catalog =
                TitleFontCatalogState::Unavailable("Basic Title worker unavailable".to_owned());
            return;
        };
        match jobs.try_send(PreviewTitleJob::FontCatalog) {
            Ok(()) => self.font_catalog = TitleFontCatalogState::Loading,
            Err(mpsc::TrySendError::Full(_)) => {}
            Err(mpsc::TrySendError::Disconnected(_)) => {
                self.font_catalog =
                    TitleFontCatalogState::Unavailable("Basic Title worker unavailable".to_owned());
            }
        }
    }

    pub(crate) fn font_catalog(&self) -> &TitleFontCatalogState {
        &self.font_catalog
    }

    /// Apply the product-owned retained-result budget online.
    pub(crate) fn set_cache_byte_budget(&mut self, cache_byte_budget: usize) {
        let cache_byte_budget = cache_byte_budget.max(1);
        if self.cache_byte_budget == cache_byte_budget {
            return;
        }
        self.cache_byte_budget = cache_byte_budget;
        self.trim_completed_cache();
    }

    pub(crate) fn resolve(
        &mut self,
        request: PreviewTitleRasterRequest,
    ) -> PreviewTitleRasterOutcome {
        self.poll_finished();
        self.resolve_polled(std::borrow::Cow::Owned(request))
    }

    /// Resolve after Runtime has observed completion/retry authority. A
    /// background source lookup must not privately consume those notifications.
    /// Borrowed requests clone their payload only when a new job is enqueued.
    pub(crate) fn resolve_polled(
        &mut self,
        request: std::borrow::Cow<'_, PreviewTitleRasterRequest>,
    ) -> PreviewTitleRasterOutcome {
        let identity = request.identity();
        if let Some(entry) = self.cache.get(&identity) {
            match &entry.state {
                PreviewTitleCacheState::Pending => return PreviewTitleRasterOutcome::Pending,
                PreviewTitleCacheState::Ready(frame) => {
                    return PreviewTitleRasterOutcome::Ready(frame.clone());
                }
                PreviewTitleCacheState::Failed(error) => {
                    return PreviewTitleRasterOutcome::Unavailable(error.clone());
                }
                // Upgrade this same cache identity on the same worker. Geometry
                // is not a surrogate frame and never satisfies a pixel request.
                PreviewTitleCacheState::Metadata(_) => {}
            }
        }
        match self.enqueue(request, true) {
            Ok(()) => PreviewTitleRasterOutcome::Pending,
            Err(error) => PreviewTitleRasterOutcome::Unavailable(error),
        }
    }

    /// Runtime observes completion before background consumers query this cache.
    /// A cached raster supplies geometry by value, without cloning its pixel Arc.
    pub(crate) fn resolve_metadata_polled(
        &mut self,
        request: std::borrow::Cow<'_, PreviewTitleRasterRequest>,
    ) -> PreviewTitleMetadataOutcome {
        if let Some(entry) = self.cache.get(&request.identity()) {
            return match &entry.state {
                PreviewTitleCacheState::Pending => PreviewTitleMetadataOutcome::Pending,
                PreviewTitleCacheState::Ready(frame) => {
                    PreviewTitleMetadataOutcome::Ready(frame.metadata())
                }
                PreviewTitleCacheState::Metadata(metadata) => {
                    PreviewTitleMetadataOutcome::Ready(*metadata)
                }
                PreviewTitleCacheState::Failed(error) => {
                    PreviewTitleMetadataOutcome::Unavailable(error.clone())
                }
            };
        }
        match self.enqueue(request, false) {
            Ok(()) => PreviewTitleMetadataOutcome::Pending,
            Err(error) => PreviewTitleMetadataOutcome::Unavailable(error),
        }
    }

    fn enqueue(
        &mut self,
        request: std::borrow::Cow<'_, PreviewTitleRasterRequest>,
        with_pixels: bool,
    ) -> Result<(), PreviewTitleRasterFailure> {
        let identity = request.identity();
        self.ensure_worker().map_err(PreviewTitleRasterFailure::Worker)?;
        let Some(jobs) = self.jobs.as_ref() else {
            return Err(PreviewTitleRasterFailure::Worker(
                "Basic Title worker is unavailable".to_owned(),
            ));
        };
        match jobs.try_send(PreviewTitleJob::Raster {
            request: Box::new(request.into_owned()),
            with_pixels,
        }) {
            Ok(()) => {
                self.completed_order.retain(|cached| *cached != identity);
                self.cache.insert(
                    identity,
                    PreviewTitleCacheEntry { state: PreviewTitleCacheState::Pending },
                );
                Ok(())
            }
            Err(mpsc::TrySendError::Full(_)) => Ok(()),
            Err(mpsc::TrySendError::Disconnected(_)) => Err(PreviewTitleRasterFailure::Worker(
                "Basic Title worker queue disconnected".to_owned(),
            )),
        }
    }

    pub(crate) fn poll_finished(&mut self) -> PreviewTitleTaskPoll {
        let mut poll = PreviewTitleTaskPoll::default();
        let mut worker_disconnected = false;
        let mut drained = 0usize;
        for _ in 0..TITLE_MAX_RESULTS_PER_POLL {
            let result = match self.results.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    worker_disconnected = true;
                    break;
                }
            };
            drained = drained.saturating_add(1);
            let (identity, result) = match result {
                PreviewTitleTaskResult::FontCatalog(families) => {
                    self.font_catalog = TitleFontCatalogState::Ready(families);
                    continue;
                }
                PreviewTitleTaskResult::Pixels { identity, result } => {
                    (identity, result.map(PreviewTitleCacheState::Ready))
                }
                PreviewTitleTaskResult::Metadata { identity, result } => {
                    (identity, result.map(PreviewTitleCacheState::Metadata))
                }
            };
            let Some(entry) = self.cache.get_mut(&identity) else {
                continue;
            };
            entry.state = match result {
                Ok(state) => {
                    if let PreviewTitleCacheState::Ready(frame) = &state {
                        self.completed_bytes =
                            self.completed_bytes.saturating_add(frame.retained_bytes());
                    }
                    state
                }
                Err(error) => {
                    PreviewTitleCacheState::Failed(PreviewTitleRasterFailure::Raster(error))
                }
            };
            self.completed_order.retain(|cached| *cached != identity);
            self.completed_order.push_back(identity);
            poll.candidate_progress = true;
        }
        if worker_disconnected {
            if matches!(self.font_catalog, TitleFontCatalogState::Loading) {
                self.font_catalog = TitleFontCatalogState::Unavailable(
                    "Basic Title worker terminated before publishing the font catalog".to_owned(),
                );
            }
            let pending = self
                .cache
                .iter()
                .filter_map(|(identity, entry)| {
                    matches!(entry.state, PreviewTitleCacheState::Pending).then_some(*identity)
                })
                .collect::<Vec<_>>();
            for identity in pending {
                let Some(entry) = self.cache.get_mut(&identity) else {
                    continue;
                };
                entry.state = PreviewTitleCacheState::Failed(PreviewTitleRasterFailure::Worker(
                    "Basic Title worker terminated before publishing a result".to_owned(),
                ));
                self.completed_order.retain(|cached| *cached != identity);
                self.completed_order.push_back(identity);
                poll.candidate_progress = true;
            }
        }
        self.trim_completed_cache();
        // Pending means a worker owns asynchronous work and will publish a
        // work-watch edge. Only exhausting this bounded drain is evidence that
        // another result may already be immediately readable.
        poll.needs_follow_up_poll = drained == TITLE_MAX_RESULTS_PER_POLL;
        poll
    }

    fn ensure_worker(&mut self) -> Result<(), String> {
        if let Some(error) = &self.worker_start_failure {
            return Err(error.clone());
        }
        if self.worker.is_some() {
            return Ok(());
        }
        let jobs = self.worker_jobs.take().ok_or_else(|| {
            "Basic Title worker receiver is unavailable before startup".to_owned()
        })?;
        let results = self
            .result_sender
            .take()
            .ok_or_else(|| "Basic Title worker result channel is unavailable".to_owned())?;
        let stop = Arc::clone(&self.stop);
        let work_notifier = self.work_notifier.clone();
        match thread::Builder::new()
            .name("mondrian-preview-title".to_owned())
            .spawn(move || preview_title_worker(jobs, results, work_notifier, stop))
        {
            Ok(worker) => {
                self.worker = Some(worker);
                Ok(())
            }
            Err(error) => {
                let detail = format!("failed to start Basic Title worker: {error}");
                self.worker_start_failure = Some(detail.clone());
                Err(detail)
            }
        }
    }

    fn trim_completed_cache(&mut self) {
        while self.completed_order.len() > TITLE_RESULT_CACHE_ENTRIES
            || (self.completed_bytes > self.cache_byte_budget && self.completed_order.len() > 1)
        {
            let Some(identity) = self.completed_order.pop_front() else {
                break;
            };
            if self
                .cache
                .get(&identity)
                .is_some_and(|entry| !matches!(entry.state, PreviewTitleCacheState::Pending))
                && let Some(entry) = self.cache.remove(&identity)
                && let PreviewTitleCacheState::Ready(frame) = entry.state
            {
                self.completed_bytes = self.completed_bytes.saturating_sub(frame.retained_bytes());
            }
        }
    }

    pub(crate) fn shutdown_and_wait(&mut self) -> PreviewOwnedWorkerShutdown {
        self.stop_worker()
    }

    pub(crate) fn shutdown_until(&mut self, deadline: Instant) -> PreviewOwnedWorkerShutdown {
        self.stop_worker_until(deadline)
    }

    pub(crate) fn begin_shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.jobs.take();
        self.worker_jobs.take();
        self.result_sender.take();
    }

    fn stop_worker(&mut self) -> PreviewOwnedWorkerShutdown {
        self.begin_shutdown();
        self.worker.take().map_or(
            PreviewOwnedWorkerShutdown::NotStarted,
            PreviewOwnedWorkerShutdown::join,
        )
    }

    fn stop_worker_until(&mut self, deadline: Instant) -> PreviewOwnedWorkerShutdown {
        self.begin_shutdown();
        self.worker.take().map_or(PreviewOwnedWorkerShutdown::NotStarted, |worker| {
            PreviewOwnedWorkerShutdown::join_until(worker, deadline)
        })
    }
}

impl Drop for PreviewTitleTask {
    fn drop(&mut self) {
        match self.stop_worker_until(Instant::now()) {
            PreviewOwnedWorkerShutdown::Panicked
            | PreviewOwnedWorkerShutdown::PanickedPayloadAbandoned => {
                tracing::warn!("Basic Title Preview worker panicked during shutdown");
            }
            PreviewOwnedWorkerShutdown::CurrentThreadSkipped => {
                tracing::warn!("Basic Title Preview shutdown detached its current worker");
            }
            PreviewOwnedWorkerShutdown::TimedOutDetached => {
                tracing::warn!("Basic Title Preview Drop detached its active worker");
            }
            PreviewOwnedWorkerShutdown::NotStarted | PreviewOwnedWorkerShutdown::Terminated => {}
        }
    }
}

fn preview_title_worker(
    jobs: mpsc::Receiver<PreviewTitleJob>,
    results: mpsc::Sender<PreviewTitleTaskResult>,
    work_notifier: PreviewWorkNotifier,
    stop: Arc<AtomicBool>,
) {
    let _exit_notification = work_notifier.worker_exit_notification();
    // The task's result cache already owns the exact same frames. A second
    // rasterizer cache would duplicate up to 128 MiB without adding reuse.
    let mut rasterizer = BasicTitleRasterizer::with_cache_budget(1, 0);
    while let Ok(job) = jobs.recv() {
        if stop.load(Ordering::Acquire) {
            break;
        }
        let (request, with_pixels) = match job {
            PreviewTitleJob::Raster { request, with_pixels } => (request, with_pixels),
            PreviewTitleJob::FontCatalog => {
                let catalog = rasterizer.available_font_families().into();
                if stop.load(Ordering::Acquire)
                    || !publish_title_result(
                        &results,
                        &work_notifier,
                        PreviewTitleTaskResult::FontCatalog(catalog),
                    )
                {
                    break;
                }
                continue;
            }
        };
        let identity = request.identity();
        let result = if with_pixels {
            PreviewTitleTaskResult::Pixels {
                identity,
                result: rasterizer.rasterize(
                    &request.title,
                    request.author_resolution,
                    request.title_safe_margin,
                    request.sampled_resolution,
                    request.working_color_space,
                    request.sample_aspect_ratio,
                ),
            }
        } else {
            PreviewTitleTaskResult::Metadata {
                identity,
                result: rasterizer.metadata_with_admission(
                    &request.title,
                    request.author_resolution,
                    request.title_safe_margin,
                    request.sampled_resolution,
                    request.working_color_space,
                    request.sample_aspect_ratio,
                    |bytes| {
                        if bytes == 0 {
                            Ok(())
                        } else {
                            Err(BasicTitleRasterError::InvalidImageDomain {
                                reason: "metadata production requested working pixels",
                            })
                        }
                    },
                ),
            }
        };
        if stop.load(Ordering::Acquire) {
            break;
        }
        if !publish_title_result(&results, &work_notifier, result) {
            break;
        }
    }
}

fn publish_title_result(
    results: &mpsc::Sender<PreviewTitleTaskResult>,
    work_notifier: &PreviewWorkNotifier,
    result: PreviewTitleTaskResult,
) -> bool {
    if results.send(result).is_err() {
        return false;
    }
    work_notifier.result_became_pollable();
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::preview_timeline_execution::PreviewTimelineTitleRequest;

    fn request() -> PreviewTitleRasterRequest {
        request_with_text("Mondrian")
    }

    fn request_with_text(text: &str) -> PreviewTitleRasterRequest {
        PreviewTitleRasterRequest {
            sample_aspect_ratio: mondrian_core::SampleAspectRatio::SQUARE,
            title: mondrian_core::BasicTitle::new(
                text,
                mondrian_core::default_basic_title_font_family(),
            )
            .expect("title")
            .evaluate(mondrian_core::TimelineTime::ZERO)
            .expect("evaluated title"),
            author_resolution: Resolution::FHD,
            title_safe_margin: 0.20,
            sampled_resolution: Resolution::HD,
            working_color_space: WorkingColorSpace::LinearRec709,
        }
    }

    #[test]
    fn font_catalog_is_retained_on_the_same_raster_worker_without_frame_authority() {
        let mut task = PreviewTitleTask::default();
        task.request_font_catalog();
        assert_eq!(task.font_catalog(), &TitleFontCatalogState::Loading);
        let deadline = Instant::now() + std::time::Duration::from_secs(30);
        let catalog = loop {
            let poll = task.poll_finished();
            assert!(!poll.candidate_progress);
            if let TitleFontCatalogState::Ready(families) = task.font_catalog() {
                break Arc::clone(families);
            }
            assert!(
                Instant::now() < deadline,
                "font catalog did not complete: {:?}",
                task.font_catalog()
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert!(!catalog.is_empty());
        assert!(catalog.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(catalog
            .iter()
            .any(|family| family == mondrian_core::default_basic_title_font_family()));
        task.request_font_catalog();
        let TitleFontCatalogState::Ready(next) = task.font_catalog() else {
            panic!("ready catalog must be retained");
        };
        assert!(Arc::ptr_eq(&catalog, next));
        assert_eq!(
            task.shutdown_and_wait(),
            PreviewOwnedWorkerShutdown::Terminated
        );
    }

    #[test]
    fn metadata_upgrades_to_pixels_on_original_title_worker() {
        let mut task = PreviewTitleTask::default();
        let mut request = request_with_text("Source geometry");
        request.author_resolution = Resolution { width: 317, height: 179 };
        request.sampled_resolution = request.author_resolution;
        request.title.font_size = 36.;
        request.title.fill = mondrian_core::Color { r: 1.5, g: -0.2, b: 0.5, a: 0.7 };
        let deadline = Instant::now() + std::time::Duration::from_secs(10);
        let metadata = loop {
            task.poll_finished();
            match task.resolve_metadata_polled(std::borrow::Cow::Borrowed(&request)) {
                PreviewTitleMetadataOutcome::Ready(metadata) => break metadata,
                PreviewTitleMetadataOutcome::Pending => {}
                PreviewTitleMetadataOutcome::Unavailable(error) => panic!("{error:?}"),
            }
            assert!(Instant::now() < deadline, "title geometry did not complete");
            std::thread::sleep(std::time::Duration::from_millis(1));
        };
        assert!(metadata.matches_request(request.identity()));
        assert_eq!(task.cache.len(), 1);
        assert_eq!(task.completed_bytes, 0, "geometry retains no working RGBA");
        let worker = task.worker.as_ref().expect("original title worker").thread().id();
        let deadline = Instant::now() + std::time::Duration::from_secs(10);
        let frame = loop {
            task.poll_finished();
            match task.resolve_polled(std::borrow::Cow::Borrowed(&request)) {
                PreviewTitleRasterOutcome::Ready(frame) => break frame,
                PreviewTitleRasterOutcome::Pending => {}
                PreviewTitleRasterOutcome::Unavailable(error) => panic!("{error:?}"),
            }
            assert!(Instant::now() < deadline, "title pixels did not complete");
            std::thread::sleep(std::time::Duration::from_millis(1));
        };
        assert_eq!(frame.metadata(), metadata);
        assert_eq!(task.worker.as_ref().unwrap().thread().id(), worker);
        assert_eq!(task.cache.len(), 1);
        assert_eq!(task.completed_bytes, frame.retained_bytes());
        assert!(matches!(
            task.resolve_metadata_polled(std::borrow::Cow::Borrowed(&request)),
            PreviewTitleMetadataOutcome::Ready(cached) if cached == metadata
        ));
        assert_eq!(task.completed_bytes, frame.retained_bytes());
        assert_eq!(
            task.shutdown_and_wait(),
            PreviewOwnedWorkerShutdown::Terminated
        );
    }

    #[test]
    fn metadata_lookup_preserves_runtime_completion_authority() {
        let mut task = PreviewTitleTask::default();
        let request = request();
        let identity = request.identity();
        task.cache.insert(
            identity,
            PreviewTitleCacheEntry { state: PreviewTitleCacheState::Pending },
        );
        task.result_sender
            .as_ref()
            .unwrap()
            .send(PreviewTitleTaskResult::Metadata {
                identity,
                result: Err(BasicTitleRasterError::InvalidImageDomain { reason: "test refusal" }),
            })
            .unwrap();
        assert!(matches!(
            task.resolve_metadata_polled(std::borrow::Cow::Borrowed(&request)),
            PreviewTitleMetadataOutcome::Pending
        ));
        let poll = task.poll_finished();
        assert!(poll.candidate_retry_required(true));
        assert!(!poll.candidate_retry_required(false));
        assert!(matches!(
            task.resolve_metadata_polled(std::borrow::Cow::Borrowed(&request)),
            PreviewTitleMetadataOutcome::Unavailable(PreviewTitleRasterFailure::Raster(_))
        ));
    }

    #[test]
    fn pending_title_without_a_result_does_not_request_busy_polling() {
        let mut task = PreviewTitleTask::default();
        let identity = request().identity();
        task.cache.insert(
            identity,
            PreviewTitleCacheEntry { state: PreviewTitleCacheState::Pending },
        );

        assert_eq!(task.poll_finished(), PreviewTitleTaskPoll::default());
    }

    #[test]
    fn background_lookup_preserves_runtime_completion_and_candidate_retry() {
        let mut task = PreviewTitleTask::default();
        let request = request();
        let identity = request.identity();
        task.cache.insert(
            identity,
            PreviewTitleCacheEntry { state: PreviewTitleCacheState::Pending },
        );
        task.result_sender
            .as_ref()
            .unwrap()
            .send(PreviewTitleTaskResult::Pixels {
                identity,
                result: Err(BasicTitleRasterError::InvalidCanvas {
                    author_width: 0,
                    author_height: 0,
                    sampled_width: 0,
                    sampled_height: 0,
                }),
            })
            .unwrap();
        assert!(
            matches!(
                task.resolve_polled(std::borrow::Cow::Borrowed(&request)),
                PreviewTitleRasterOutcome::Pending
            ),
            "background lookup may not consume Runtime's completion"
        );
        let poll = task.poll_finished();
        assert!(poll.candidate_retry_required(true));
        assert!(!poll.candidate_retry_required(false));
        assert!(matches!(
            task.resolve_polled(std::borrow::Cow::Borrowed(&request)),
            PreviewTitleRasterOutcome::Unavailable(_)
        ));
    }

    #[test]
    fn bounded_title_result_burst_requests_follow_up_without_a_new_revision() {
        let work_notifier = PreviewWorkNotifier::default();
        let work_watch = work_notifier.watch();
        let mut task = PreviewTitleTask::with_notifier(work_notifier);
        for index in 0..=TITLE_MAX_RESULTS_PER_POLL {
            let request = request_with_text(&format!("Title {index}"));
            let identity = request.identity();
            task.cache.insert(
                identity,
                PreviewTitleCacheEntry { state: PreviewTitleCacheState::Pending },
            );
            task.result_sender
                .as_ref()
                .expect("test result sender")
                .send(PreviewTitleTaskResult::Pixels {
                    identity,
                    result: Err(BasicTitleRasterError::InvalidCanvas {
                        author_width: 0,
                        author_height: 0,
                        sampled_width: 0,
                        sampled_height: 0,
                    }),
                })
                .expect("inject title result");
            task.work_notifier.result_became_pollable();
        }
        let published_revision = work_watch.revision();

        let first = task.poll_finished();
        assert!(first.candidate_progress);
        assert!(first.needs_follow_up_poll);
        assert_eq!(work_watch.revision(), published_revision);

        let second = task.poll_finished();
        assert!(second.candidate_progress);
        assert!(!second.needs_follow_up_poll);
        assert_eq!(work_watch.revision(), published_revision);
    }

    #[test]
    fn disconnected_worker_converts_pending_requests_to_terminal_failure() {
        let mut task = PreviewTitleTask::default();
        let request = request();
        let identity = request.identity();
        task.cache.insert(
            identity,
            PreviewTitleCacheEntry { state: PreviewTitleCacheState::Pending },
        );
        task.result_sender.take();

        let poll = task.poll_finished();

        assert!(poll.candidate_progress);
        assert!(!poll.needs_follow_up_poll);
        assert!(matches!(
            task.resolve(request),
            PreviewTitleRasterOutcome::Unavailable(PreviewTitleRasterFailure::Worker(_))
        ));
    }

    #[test]
    fn late_cache_fill_retries_only_a_candidate_that_is_still_pending() {
        let progress = PreviewTitleTaskPoll {
            candidate_progress: true,
            needs_follow_up_poll: false,
        };

        assert!(!progress.candidate_retry_required(false));
        assert!(progress.candidate_retry_required(true));
    }

    #[test]
    fn timeline_and_background_title_requests_share_one_complete_identity() {
        let mut request = request();
        let original = request.identity();
        request.title.vector_transform =
            mondrian_core::VectorMotionParameters { rotation: 30., ..Default::default() }
                .project(request.author_resolution, request.sample_aspect_ratio)
                .unwrap();
        assert_ne!(request.identity(), original);
        let timeline_request = PreviewTimelineTitleRequest {
            sample_aspect_ratio: mondrian_core::SampleAspectRatio::SQUARE,
            title: request.title.clone(),
            author_resolution: request.author_resolution,
            title_safe_margin: request.title_safe_margin,
            target_resolution: request.sampled_resolution,
            working_color_space: request.working_color_space,
        };

        assert_eq!(timeline_request.identity(), request.identity());
    }

    #[test]
    fn title_result_advances_shared_work_watch_after_publication() {
        let work_notifier = PreviewWorkNotifier::default();
        let work_watch = work_notifier.watch();
        let before = work_watch.revision();
        let (result_sender, results) = mpsc::channel();
        let identity = request().identity();
        assert!(publish_title_result(
            &result_sender,
            &work_notifier,
            PreviewTitleTaskResult::Pixels {
                identity,
                result: Err(BasicTitleRasterError::InvalidCanvas {
                    author_width: 0,
                    author_height: 0,
                    sampled_width: 0,
                    sampled_height: 0,
                }),
            },
        ));
        assert_eq!(
            match results.try_recv().expect("published title result") {
                PreviewTitleTaskResult::Pixels { identity, .. }
                | PreviewTitleTaskResult::Metadata { identity, .. } => identity,
                PreviewTitleTaskResult::FontCatalog(_) =>
                    panic!("expected the published raster result"),
            },
            identity
        );
        assert_ne!(work_watch.revision(), before);
    }

    #[test]
    fn product_cache_budget_is_applied_online_and_idempotently() {
        let mut task = PreviewTitleTask::default();
        task.set_cache_byte_budget(8 * 1024 * 1024);
        assert_eq!(task.cache_byte_budget, 8 * 1024 * 1024);

        task.set_cache_byte_budget(8 * 1024 * 1024);
        assert_eq!(task.cache_byte_budget, 8 * 1024 * 1024);
    }
}
