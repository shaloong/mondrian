//! Preview Adapter over the persistent Timeline render-cache service.
//!
//! The domain service owns filesystem, compression, verification, publication,
//! queueing, and disk pressure. This shallow Adapter retains only one ready
//! working frame for immediate GPU/CPU promotion plus a bounded negative set
//! that prevents a UI poll loop from resubmitting known misses.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Instant;

use mondrian_core::WorkingColorSpace;
use mondrian_render_cache::{
    TimelineRenderCacheClearTicket, TimelineRenderCacheConfig, TimelineRenderCacheDiagnostics,
    TimelineRenderCacheFrame, TimelineRenderCacheIdentity, TimelineRenderCacheLookup,
    TimelineRenderCacheResult, TimelineRenderCacheService, TimelineRenderCacheShutdownEvidence,
    TimelineRenderCacheSubmission, TimelineRenderCacheUsage,
};
use mondrian_renderer::CpuColorFrame;

use super::preview_work_notification::PreviewWorkNotifier;
use super::preview_worker_lifecycle::PreviewOwnedWorkerShutdown;

const NEGATIVE_IDENTITY_CAPACITY: usize = 256;
pub(super) const DEFAULT_QUEUE_CAPACITY: usize = 4;

/// State of explicitly requested disk maintenance, independent of frame delivery.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) enum PreviewCacheClearState {
    #[default]
    Idle,
    Pending,
    Completed(TimelineRenderCacheUsage),
    Failed(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PreviewCacheRuntimeStatus {
    pub(crate) active_config: Option<TimelineRenderCacheConfig>,
    pub(crate) diagnostics: TimelineRenderCacheDiagnostics,
    pub(crate) start_failure: Option<String>,
    pub(crate) clear: PreviewCacheClearState,
}

pub(crate) struct PreviewTimelineRenderCache {
    service: Option<TimelineRenderCacheService>,
    required: bool,
    start_failure: Option<String>,
    clear_ticket: Option<TimelineRenderCacheClearTicket>,
    clear_state: PreviewCacheClearState,
    ready: Option<(TimelineRenderCacheIdentity, CpuColorFrame)>,
    negative: VecDeque<TimelineRenderCacheIdentity>,
    #[cfg(any(test, feature = "validation"))]
    startup_config: Option<Result<TimelineRenderCacheConfig, String>>,
}

impl PreviewTimelineRenderCache {
    /// Inert product adapter; test-disabled policy is not an unstarted worker.
    pub(crate) fn prepare() -> Self {
        Self::prepare_required(!cfg!(test))
    }

    fn prepare_required(required: bool) -> Self {
        Self {
            service: None,
            required,
            start_failure: None,
            clear_ticket: None,
            clear_state: PreviewCacheClearState::Idle,
            ready: None,
            negative: VecDeque::new(),
            #[cfg(any(test, feature = "validation"))]
            startup_config: None,
        }
    }

    /// Install a real service before logging or returning to Runtime construction.
    pub(crate) fn start_in_place(&mut self, work_notifier: PreviewWorkNotifier) {
        #[cfg(any(test, feature = "validation"))]
        let config = self.startup_config.take();
        #[cfg(not(any(test, feature = "validation")))]
        let config = None;
        #[cfg(not(test))]
        let config = config.or_else(|| {
            Some(super::preview_cache_policy::load().map_err(|error| error.to_string()))
        });
        if let Some(config) = config {
            self.start_with_config(config, work_notifier);
        }
    }

    /// Required native cache configuration for production-linked construction tests.
    #[cfg(any(test, feature = "validation"))]
    pub(crate) fn prepare_with_config_for_test(
        config: Result<TimelineRenderCacheConfig, String>,
    ) -> Self {
        let mut cache = Self::prepare_required(true);
        cache.startup_config = Some(config);
        cache
    }

    fn start_with_config(
        &mut self,
        config: Result<TimelineRenderCacheConfig, String>,
        work_notifier: PreviewWorkNotifier,
    ) {
        assert!(self.required && self.service.is_none() && self.start_failure.is_none());
        let notifier = Arc::new(move || {
            work_notifier.result_became_pollable();
        });
        match config.and_then(|config| {
            TimelineRenderCacheService::start_with_notifier(config, notifier)
                .map_err(|error| error.to_string())
        }) {
            Ok(service) => self.service = Some(service),
            Err(error) => {
                self.start_failure = Some(error);
                tracing::warn!(error = ?self.start_failure, "Timeline render cache is unavailable");
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn with_service(service: TimelineRenderCacheService) -> Self {
        let mut cache = Self::prepare_required(true);
        cache.service = Some(service);
        cache
    }

    #[cfg(test)]
    pub(crate) fn clear_memory_state_for_test(&mut self) {
        self.ready = None;
        self.negative.clear();
    }

    pub(crate) fn request_lookup(
        &self,
        identity: TimelineRenderCacheIdentity,
        color_space: WorkingColorSpace,
    ) -> TimelineRenderCacheSubmission {
        if self.ready.as_ref().is_some_and(|(ready, _)| *ready == identity)
            || self.negative.contains(&identity)
        {
            return TimelineRenderCacheSubmission::AlreadyPending;
        }
        self.service
            .as_ref()
            .map_or(TimelineRenderCacheSubmission::Disconnected, |service| {
                service.lookup(identity, color_space)
            })
    }

    pub(crate) fn ready_frame(
        &self,
        identity: TimelineRenderCacheIdentity,
    ) -> Option<CpuColorFrame> {
        self.ready
            .as_ref()
            .filter(|(ready, _)| *ready == identity)
            .map(|(_, frame)| frame.clone())
    }

    pub(crate) fn publish(&mut self, frame: TimelineRenderCacheFrame) {
        let identity = frame.identity();
        self.remove_negative(identity);
        if let Some(service) = &self.service {
            let _ = service.publish(frame);
        }
    }

    pub(crate) fn request_clear(&mut self) {
        if self.clear_ticket.is_some() {
            return;
        }
        let submission = self
            .service
            .as_ref()
            .ok_or(TimelineRenderCacheSubmission::Disconnected)
            .and_then(TimelineRenderCacheService::request_clear);
        match submission {
            Ok(ticket) => {
                self.clear_ticket = Some(ticket);
                self.clear_state = PreviewCacheClearState::Pending;
            }
            Err(error) => {
                self.clear_state = PreviewCacheClearState::Failed(format!("{error:?}"));
            }
        }
    }

    pub(crate) fn status(&self) -> PreviewCacheRuntimeStatus {
        PreviewCacheRuntimeStatus {
            active_config: self.service.as_ref().map(|service| service.config().clone()),
            diagnostics: self.diagnostics(),
            start_failure: self.start_failure.clone(),
            clear: self.clear_state.clone(),
        }
    }

    /// Pump a bounded number of terminals. Returns whether a verified hit
    /// became available and presentation should retry.
    pub(crate) fn pump(&mut self) -> bool {
        if self.service.is_none() {
            return false;
        }
        let mut ready_changed = false;
        for _ in 0..DEFAULT_QUEUE_CAPACITY.saturating_add(1) {
            let result = self.service.as_ref().and_then(TimelineRenderCacheService::try_poll);
            let Some(result) = result else {
                break;
            };
            match result {
                TimelineRenderCacheResult::Lookup { identity, result } => match result {
                    TimelineRenderCacheLookup::Hit(frame) => {
                        self.remove_negative(identity);
                        self.ready = Some((identity, CpuColorFrame::working(frame.into_frame())));
                        ready_changed = true;
                    }
                    TimelineRenderCacheLookup::Miss => self.remember_negative(identity),
                    TimelineRenderCacheLookup::CorruptRemoved { detail } => {
                        tracing::warn!(%identity, %detail, "removed invalid Timeline render-cache artifact");
                        self.remember_negative(identity);
                    }
                },
                TimelineRenderCacheResult::Published { identity, .. } => {
                    self.remove_negative(identity);
                }
                TimelineRenderCacheResult::Failed { identity, detail } => {
                    tracing::debug!(%identity, %detail, "optional Timeline render-cache work failed");
                    self.remember_negative(identity);
                }
            }
        }
        if let Some(result) =
            self.clear_ticket.as_ref().and_then(TimelineRenderCacheClearTicket::try_poll)
        {
            self.clear_ticket = None;
            // Old disk identities cannot suppress new publications or lookups.
            // The currently presented Viewer frame owns its own backing.
            self.ready = None;
            self.negative.clear();
            self.clear_state = match result {
                Ok(usage) => PreviewCacheClearState::Completed(usage),
                Err(error) => PreviewCacheClearState::Failed(error),
            };
        }
        ready_changed
    }

    pub(crate) fn diagnostics(&self) -> TimelineRenderCacheDiagnostics {
        self.service
            .as_ref()
            .map_or_else(TimelineRenderCacheDiagnostics::default, |service| {
                service.diagnostics()
            })
    }

    pub(crate) fn start_failure(&self) -> Option<&str> {
        self.start_failure.as_deref()
    }

    /// Whether construction returned a native worker still owned by this adapter.
    pub(crate) fn worker_started(&self) -> bool {
        self.service.is_some()
    }

    /// Whether the product policy requires attempting a native cache worker.
    pub(crate) fn required(&self) -> bool {
        self.required
    }

    pub(crate) fn shutdown_and_wait(&mut self) -> PreviewTimelineRenderCacheShutdownEvidence {
        let Some(service) = self.service.take() else {
            return self.no_worker_shutdown_evidence();
        };
        let evidence = service.shutdown_and_wait();
        self.shutdown_evidence(evidence)
    }

    fn worker_outcome(evidence: TimelineRenderCacheShutdownEvidence) -> PreviewOwnedWorkerShutdown {
        if evidence.current_thread_skipped {
            PreviewOwnedWorkerShutdown::CurrentThreadSkipped
        } else if evidence.timed_out || evidence.detached {
            PreviewOwnedWorkerShutdown::TimedOutDetached
        } else if evidence.worker_panicked {
            PreviewOwnedWorkerShutdown::Panicked
        } else if evidence.worker_started && evidence.worker_terminated {
            PreviewOwnedWorkerShutdown::Terminated
        } else {
            PreviewOwnedWorkerShutdown::NotStarted
        }
    }

    pub(crate) fn begin_shutdown(&mut self) {
        if let Some(service) = self.service.as_mut() {
            service.begin_shutdown();
        }
    }

    pub(crate) fn shutdown_until(
        &mut self,
        deadline: Instant,
    ) -> PreviewTimelineRenderCacheShutdownEvidence {
        let Some(service) = self.service.take() else {
            return self.no_worker_shutdown_evidence();
        };
        let evidence = service.shutdown_until(deadline);
        self.shutdown_evidence(evidence)
    }

    fn shutdown_evidence(
        &self,
        worker: TimelineRenderCacheShutdownEvidence,
    ) -> PreviewTimelineRenderCacheShutdownEvidence {
        PreviewTimelineRenderCacheShutdownEvidence {
            schema_version: 1,
            required: self.required,
            start_failed: self.start_failure.is_some(),
            worker: Some(worker),
            aggregate_outcome: Self::worker_outcome(worker),
        }
    }

    fn no_worker_shutdown_evidence(&self) -> PreviewTimelineRenderCacheShutdownEvidence {
        PreviewTimelineRenderCacheShutdownEvidence {
            schema_version: 1,
            required: self.required,
            start_failed: self.start_failure.is_some(),
            worker: None,
            aggregate_outcome: PreviewOwnedWorkerShutdown::NotStarted,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_start_failure_for_test(detail: impl Into<String>) -> Self {
        let mut cache = Self::prepare_required(true);
        cache.start_failure = Some(detail.into());
        cache
    }

    fn remember_negative(&mut self, identity: TimelineRenderCacheIdentity) {
        self.remove_negative(identity);
        self.negative.push_back(identity);
        while self.negative.len() > NEGATIVE_IDENTITY_CAPACITY {
            self.negative.pop_front();
        }
    }

    fn remove_negative(&mut self, identity: TimelineRenderCacheIdentity) {
        self.negative.retain(|candidate| *candidate != identity);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct PreviewTimelineRenderCacheShutdownEvidence {
    pub(crate) schema_version: u32,
    pub(crate) required: bool,
    pub(crate) start_failed: bool,
    pub(crate) worker: Option<TimelineRenderCacheShutdownEvidence>,
    pub(crate) aggregate_outcome: PreviewOwnedWorkerShutdown,
}

impl PreviewTimelineRenderCacheShutdownEvidence {
    pub(crate) const fn all_resources_released(self) -> bool {
        self.schema_version == 1
            && !self.start_failed
            && match (self.required, self.worker, self.aggregate_outcome) {
                (true, Some(worker), PreviewOwnedWorkerShutdown::Terminated) => {
                    worker.worker_started && worker.all_workers_terminated()
                }
                (false, None, PreviewOwnedWorkerShutdown::NotStarted) => true,
                _ => false,
            }
    }
}

impl Default for PreviewTimelineRenderCacheShutdownEvidence {
    fn default() -> Self {
        Self {
            schema_version: 0,
            required: true,
            start_failed: true,
            worker: None,
            aggregate_outcome: PreviewOwnedWorkerShutdown::NotStarted,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_core::{WorkingColorSpace, WorkingRgbaF32Frame};
    use mondrian_render_cache::TimelineRenderCacheFormat;
    use std::time::{Duration, Instant};

    #[test]
    fn cache_timeout_retains_started_worker_in_preview_aggregate() {
        let cache = PreviewTimelineRenderCache::prepare_required(true);
        let receipt = cache.shutdown_evidence(TimelineRenderCacheShutdownEvidence {
            worker_started: true,
            worker_terminated: false,
            worker_panicked: false,
            current_thread_skipped: false,
            timed_out: true,
            detached: true,
        });
        assert_eq!(
            receipt.aggregate_outcome,
            PreviewOwnedWorkerShutdown::TimedOutDetached
        );
        assert!(!receipt.all_resources_released());
    }

    #[test]
    fn required_unstarted_cache_is_not_test_disabled_or_failed() {
        let mut required = PreviewTimelineRenderCache::prepare_required(true);
        let receipt = required.shutdown_and_wait();
        assert!(receipt.required);
        assert!(!receipt.start_failed);
        assert!(receipt.worker.is_none());
        assert!(!receipt.all_resources_released());
        let mut disabled = PreviewTimelineRenderCache::prepare_required(false);
        assert!(disabled.shutdown_and_wait().all_resources_released());
    }

    #[test]
    fn cache_in_place_start_retains_worker_through_later_construction_unwind() {
        let temp = tempfile::tempdir().expect("cache root");
        let config =
            TimelineRenderCacheConfig::new(temp.path().to_path_buf(), 1_048_576, 1_048_576, 2)
                .expect("config");
        let mut cache = PreviewTimelineRenderCache::prepare_required(true);
        let failure = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            cache.start_with_config(Ok(config), PreviewWorkNotifier::default());
            assert!(cache.service.is_some());
            panic!("later Runtime constructor failed");
        }));
        assert!(failure.is_err());
        let receipt = cache.shutdown_until(Instant::now() + Duration::from_secs(5));
        assert!(receipt.all_resources_released());
        assert!(receipt.worker.expect("actual cache worker").worker_terminated);
    }

    fn wait_until(mut condition: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !condition() {
            assert!(Instant::now() < deadline, "render-cache Adapter timed out");
            std::thread::yield_now();
        }
    }

    #[test]
    fn verified_hit_is_promoted_as_one_bounded_working_frame() {
        let temp = tempfile::tempdir().expect("tempdir");
        let service = TimelineRenderCacheService::start(
            TimelineRenderCacheConfig::new(temp.path().to_path_buf(), 1_048_576, 1_048_576, 2)
                .expect("config"),
        )
        .expect("service");
        let mut adapter = PreviewTimelineRenderCache::with_service(service);
        let materialization =
            mondrian_renderer::ResolvedVisualNodeMaterializationIdentity::from_canonical_bytes(
                b"preview-render-cache-adapter-test",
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
        .expect("frame");
        adapter.publish(frame);
        wait_until(|| {
            adapter.pump();
            adapter.diagnostics().publications == 1
        });
        assert_eq!(
            adapter.request_lookup(identity, WorkingColorSpace::LinearRec709),
            TimelineRenderCacheSubmission::Scheduled
        );
        wait_until(|| adapter.pump());
        let ready = adapter.ready_frame(identity).expect("verified working hit");
        assert_eq!(ready.rgba_f32().data[0], [0.25, 0.5, 1.0, 1.0]);
        let resident = adapter.status();
        assert_eq!(resident.diagnostics.resident_entries, 1);
        adapter.request_clear();
        assert_eq!(adapter.status().clear, PreviewCacheClearState::Pending);
        adapter.request_clear(); // one outstanding maintenance ticket
        wait_until(|| {
            adapter.pump();
            !matches!(adapter.status().clear, PreviewCacheClearState::Pending)
        });
        let status = adapter.status();
        assert_eq!(
            status.clear,
            PreviewCacheClearState::Completed(TimelineRenderCacheUsage {
                entries: resident.diagnostics.resident_entries,
                bytes: resident.diagnostics.resident_bytes,
            })
        );
        assert_eq!(status.diagnostics.resident_entries, 0);
        assert!(adapter.ready_frame(identity).is_none());
        // The frame already handed to presentation remains independently owned.
        assert_eq!(ready.rgba_f32().data[0], [0.25, 0.5, 1.0, 1.0]);
        assert_eq!(
            adapter.request_lookup(identity, WorkingColorSpace::LinearRec709),
            TimelineRenderCacheSubmission::Scheduled
        );
        wait_until(|| {
            adapter.pump();
            adapter.diagnostics().misses > resident.diagnostics.misses
        });
        assert!(adapter.ready_frame(identity).is_none());
        assert!(adapter.shutdown_and_wait().all_resources_released());
    }

    #[test]
    fn shutdown_retains_exact_required_cache_worker_evidence() {
        let temp = tempfile::tempdir().expect("tempdir");
        let service = TimelineRenderCacheService::start(
            TimelineRenderCacheConfig::new(temp.path().to_path_buf(), 1_048_576, 1_048_576, 2)
                .expect("config"),
        )
        .expect("service");
        let mut adapter = PreviewTimelineRenderCache::with_service(service);

        let evidence = adapter.shutdown_until(Instant::now() + Duration::from_secs(1));

        assert!(evidence.required);
        assert!(!evidence.start_failed);
        assert!(evidence.worker.expect("exact cache worker evidence").all_workers_terminated());
        assert_eq!(
            evidence.aggregate_outcome,
            PreviewOwnedWorkerShutdown::Terminated
        );
        assert!(evidence.all_resources_released());
    }

    #[test]
    fn required_cache_start_failure_cannot_be_reported_as_never_started_cleanly() {
        let mut adapter =
            PreviewTimelineRenderCache::with_start_failure_for_test("intentional start failure");

        let evidence = adapter.shutdown_until(Instant::now() + Duration::from_secs(1));

        assert!(evidence.required);
        assert!(evidence.start_failed);
        assert!(evidence.worker.is_none());
        assert_eq!(
            evidence.aggregate_outcome,
            PreviewOwnedWorkerShutdown::NotStarted
        );
        assert!(!evidence.all_resources_released());
    }
}
