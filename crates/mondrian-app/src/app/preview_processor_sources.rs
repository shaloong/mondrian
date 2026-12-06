//! Invocation-bound source requests to the original Preview media producer.
//!
//! A live CPU operation waits with its original Control. Runtime owns admission
//! and Frame Store leases; producer completion never restarts plugin DSP.

use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc,
};
use std::time::{Duration, Instant};

use mondrian_effects::{
    EffectProcessorControl, EffectTemporalExecutionError, PreparedTemporalFrameSet,
};
use mondrian_renderer::{
    CpuColorFrame, PreparedTimelineClipInputPlan, TimelineTemporalDemandBatch,
    TimelineTemporalSource,
};

use super::preview_access_mode::{
    MediaPreviewKey, MediaPreviewRequestIntent, PreviewMediaWorkPolicy,
};
use super::preview_media_frame::MediaPreviewFrame;
use super::preview_processor_feedback::PreviewProcessorFeedbackScope;
use super::preview_timeline_execution::PreviewTimelineMediaFrame;
use super::preview_unavailability::{PreviewOutputStage, PreviewUnavailability};
use super::preview_viewer_plan::{ResolvedPreviewElement, ResolvedPreviewTransitionInput};

const SOURCE_WAIT_POLL: Duration = Duration::from_millis(1);
const MAX_SOURCE_REQUEST_FRAMES: usize = 256;

#[derive(Debug, Clone)]
struct MediaBinding {
    plan: Arc<PreparedTimelineClipInputPlan>,
    key: MediaPreviewKey,
}

/// A job retains only the exact source keys admitted with its resolved inputs.
/// The existing media producer and Store remain responsible for pixels.
#[derive(Debug, Clone)]
pub(crate) struct PreviewProcessorSourceWork {
    policy: PreviewMediaWorkPolicy,
    bindings: Vec<MediaBinding>,
}

impl PreviewProcessorSourceWork {
    /// Original media-work deadline; downstream scopes may only shorten it.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.policy.deadline
    }

    /// Only an original Current playback request can own a terminal delivery.
    pub(crate) fn current_demand_identity(&self) -> Option<mondrian_playback::FrameDemandIdentity> {
        matches!(
            self.policy.intent,
            super::preview_access_mode::MediaPreviewRequestIntent::Current(_)
        )
        .then_some(self.policy.demand_identity)
        .flatten()
    }

    pub(crate) fn from_bindings(
        policy: PreviewMediaWorkPolicy,
        bindings: impl IntoIterator<Item = (Arc<PreparedTimelineClipInputPlan>, MediaPreviewKey)>,
    ) -> Self {
        let mut selected: Vec<MediaBinding> = Vec::new();
        for (plan, key) in bindings {
            if !selected.iter().any(|binding| binding.plan.matches_semantics(&plan)) {
                selected.push(MediaBinding { plan, key });
            }
        }
        Self { policy, bindings: selected }
    }

    pub(crate) fn from_elements(
        policy: PreviewMediaWorkPolicy,
        elements: &[ResolvedPreviewElement],
    ) -> Self {
        let mut bindings = Vec::new();
        let mut media =
            |frame: &MediaPreviewFrame,
             route: Option<&mondrian_renderer::PreparedTimelinePreviewEffectRoute>| {
                if let Some(plan) = route.and_then(|route| route.processor_input_plan())
                    && let Some(key) = frame.source_key()
                {
                    bindings.push(MediaBinding { plan: Arc::clone(plan), key: key.clone() });
                }
            };
        // Bind exact resolved placements, retaining their already-admitted keys.
        {
            let mut transition = |input: &ResolvedPreviewTransitionInput| {
                if let ResolvedPreviewTransitionInput::Media {
                    frame, prepared_effect_route, ..
                } = input
                {
                    media(frame, prepared_effect_route.as_deref());
                }
            };
            for element in elements {
                let element = element.without_auxiliary();
                if let ResolvedPreviewElement::CrossDissolve { left, right, .. } = element {
                    transition(left);
                    transition(right);
                }
            }
        }
        for element in elements {
            let element = element.without_auxiliary();
            if let ResolvedPreviewElement::Media { frame, prepared_effect_route, .. } = element {
                media(frame, prepared_effect_route.as_deref());
            }
        }
        Self { policy, bindings }
    }
}

type SourceReply = Result<Vec<MediaPreviewFrame>, PreviewUnavailability>;

/// Move-only reply capability for one bounded dependency batch. Partial Ready
/// inputs live only for this invocation and retain their original Store leases.
pub(crate) struct PreviewProcessorSourceRequest {
    scope: PreviewProcessorFeedbackScope,
    policy: PreviewMediaWorkPolicy,
    keys: Vec<MediaPreviewKey>,
    ready: Vec<Option<MediaPreviewFrame>>,
    reply: mpsc::SyncSender<SourceReply>,
    active: Arc<AtomicBool>,
    retry_admission: bool,
}

impl std::fmt::Debug for PreviewProcessorSourceRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreviewProcessorSourceRequest")
            .field("scope", &self.scope)
            .field("sources", &self.keys.len())
            .field("active", &self.is_active())
            .finish()
    }
}

impl PreviewProcessorSourceRequest {
    pub(crate) fn scope(&self) -> PreviewProcessorFeedbackScope {
        self.scope
    }
    pub(crate) fn needs_admission_retry(&self) -> bool {
        self.retry_admission
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
            && self.policy.deadline.is_none_or(|deadline| Instant::now() < deadline)
    }

    /// Poll through Runtime's ordinary admission path. Acquired frames are kept
    /// across pending/admission retries, and no completion authority is created.
    pub(crate) fn poll(
        &mut self,
        mut fetch: impl FnMut(&MediaPreviewKey, PreviewMediaWorkPolicy) -> PreviewTimelineMediaFrame,
    ) -> bool {
        if !self.is_active() {
            return true;
        }
        self.retry_admission = false;
        for (key, slot) in self.keys.iter().zip(&mut self.ready) {
            if slot.is_some() {
                continue;
            }
            match fetch(key, self.policy) {
                PreviewTimelineMediaFrame::Ready(frame) => {
                    if frame.presentation_quality()
                        != mondrian_playback::FramePresentationQuality::Ready
                        || frame.source_key() != Some(key)
                    {
                        let _ = self.reply.try_send(Err(PreviewUnavailability::blocked(
                            PreviewOutputStage::MediaDecode,
                            "frozen source dependency requires an exact Ready media sample",
                        )));
                        return true;
                    }
                    *slot = Some(frame);
                }
                PreviewTimelineMediaFrame::Pending { wait } => {
                    self.retry_admission |= wait == super::preview_timeline_execution::PreviewTimelineMediaWait::RetryAdmission;
                }
                PreviewTimelineMediaFrame::Unavailable { reason } => {
                    let _ = self.reply.try_send(Err(reason));
                    return true;
                }
            }
        }
        if self.ready.iter().all(Option::is_some) {
            let frames = self
                .ready
                .iter_mut()
                .map(|slot| slot.take().expect("complete source batch"))
                .collect();
            let _ = self.reply.try_send(Ok(frames));
            true
        } else {
            false
        }
    }
}

struct SourceWaitOwner(Arc<AtomicBool>);
impl Drop for SourceWaitOwner {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

pub(crate) struct PreviewProcessorSourceClient<'a> {
    scope: PreviewProcessorFeedbackScope,
    work: &'a PreviewProcessorSourceWork,
    publish: &'a mut dyn FnMut(
        PreviewProcessorSourceRequest,
    )
        -> Result<(), mpsc::TrySendError<PreviewProcessorSourceRequest>>,
}

impl<'a> PreviewProcessorSourceClient<'a> {
    pub(crate) fn new(
        scope: PreviewProcessorFeedbackScope,
        work: &'a PreviewProcessorSourceWork,
        publish: &'a mut dyn FnMut(
            PreviewProcessorSourceRequest,
        )
            -> Result<(), mpsc::TrySendError<PreviewProcessorSourceRequest>>,
    ) -> Self {
        Self { scope, work, publish }
    }

    pub(crate) fn resolve(
        &mut self,
        plan: &PreparedTimelineClipInputPlan,
        batch: &TimelineTemporalDemandBatch,
        current: Option<&CpuColorFrame>,
        space: mondrian_core::WorkingColorSpace,
        admit: &mut dyn FnMut(usize) -> Result<(), EffectTemporalExecutionError>,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<PreparedTemporalFrameSet, EffectTemporalExecutionError> {
        let unavailable = |reason: String| -> EffectTemporalExecutionError {
            mondrian_effects::EffectExecutionError::InputUnavailable { reason }.into()
        };
        control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
        plan.validate_source_demands(batch)?;
        let current_source =
            plan.current_source().map_err(|error| unavailable(error.to_string()))?;
        let mut keys = Vec::new();
        for demand in batch.source_demands() {
            if matches!(demand.source, TimelineTemporalSource::SolidColor { .. })
                || (demand.source == current_source && current.is_some())
            {
                continue;
            }
            let TimelineTemporalSource::Media { asset_id, source_sample, .. } = demand.source
            else {
                return Err(unavailable(
                    "historical nested source is not yet admitted".into(),
                ));
            };
            let binding = self
                .work
                .bindings
                .iter()
                .find(|binding| binding.plan.matches_semantics(plan))
                .ok_or_else(|| {
                    unavailable("Clip has no original frozen media source key".into())
                })?;
            let mut raw_configuration = demand.source.clone();
            if let TimelineTemporalSource::Media { source_sample: at_current, .. } = &current_source
                && let TimelineTemporalSource::Media { source_sample, .. } = &mut raw_configuration
            {
                *source_sample = *at_current;
            }
            if raw_configuration != current_source {
                return Err(unavailable(
                    "historical raw-source interpretation differs from the original input".into(),
                ));
            }
            if binding.key.asset_id != asset_id {
                return Err(unavailable(
                    "source key belongs to another Clip asset".into(),
                ));
            }
            let mut key = binding.key.clone();
            key.decode = key
                .decode
                .at_source_sample(source_sample)
                .map_err(|error| unavailable(error.to_string()))?;
            if !keys.contains(&key) {
                if keys.len() == MAX_SOURCE_REQUEST_FRAMES {
                    return Err(unavailable(
                        "plugin source dependency batch exceeds the host frame limit".into(),
                    ));
                }
                keys.push(key);
            }
        }
        if keys.is_empty() {
            return plan.prepare_available_sources(batch, current, space, admit, control);
        }
        let frames = self.request_frozen_frames(
            &keys,
            batch.execution_request().cancellation().deadline(),
            false,
            control,
        )?;
        // The prepared source's existing OnceLock owns its already-budgeted
        // working allocation. This uncached color scope avoids reborrowing the
        // compositor's active color Session; plugin DSP stays in its one bank.
        let mut color = mondrian_renderer::RenderCpuColorExecutionSession::new(0);
        plan.prepare_sources(
            batch,
            space,
            &mut |demand, control| {
                control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
                if demand.source == current_source
                    && let Some(frame) = current
                {
                    return Ok(frame.clone());
                }
                let TimelineTemporalSource::Media { source_sample, .. } = demand.source else {
                    return Err(unavailable("unsupported source materialization".into()));
                };
                let index =
                    keys.iter().position(|key| key.source_sample() == source_sample).ok_or_else(
                        || unavailable("source reply does not cover the original demand".into()),
                    )?;
                let frame = frames[index]
                    .working_frame_with_session(&mut color)
                    .map_err(|error| unavailable(error.to_string()))?;
                control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
                Ok(frame.frame)
            },
            admit,
            control,
        )
    }

    /// Ask Runtime for one already-bound source wave within the original job.
    /// The returned frames own their leases until the caller releases the wave.
    /// Reference roots may release current attribution between calls.
    pub(crate) fn request_frozen_frames(
        &mut self,
        keys: &[MediaPreviewKey],
        deadline: Option<Instant>,
        release_current_after_use: bool,
        control: &mut EffectProcessorControl<'_>,
    ) -> Result<Vec<MediaPreviewFrame>, EffectTemporalExecutionError> {
        let unavailable = |reason: String| -> EffectTemporalExecutionError {
            mondrian_effects::EffectExecutionError::InputUnavailable { reason }.into()
        };
        control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        if keys.len() > MAX_SOURCE_REQUEST_FRAMES {
            return Err(unavailable(
                "source dependency batch exceeds the host frame limit".into(),
            ));
        }
        let (reply, receiver) = mpsc::sync_channel(1);
        let active = Arc::new(AtomicBool::new(true));
        let _owner = SourceWaitOwner(active.clone());
        let mut policy = self.work.policy;
        if release_current_after_use
            && let MediaPreviewRequestIntent::Current(demand) = policy.intent
        {
            policy.intent = MediaPreviewRequestIntent::CurrentReference(demand);
        }
        if let Some(deadline) = deadline {
            policy.deadline = Some(policy.deadline.map_or(deadline, |own| own.min(deadline)));
        }
        let mut request = PreviewProcessorSourceRequest {
            scope: self.scope,
            policy,
            ready: vec![None; keys.len()],
            keys: keys.to_vec(),
            reply,
            active,
            retry_admission: false,
        };
        loop {
            control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
            match (self.publish)(request) {
                Ok(()) => break,
                Err(mpsc::TrySendError::Full(back)) => {
                    request = back;
                    std::thread::park_timeout(SOURCE_WAIT_POLL);
                }
                Err(mpsc::TrySendError::Disconnected(_)) => {
                    control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
                    return Err(unavailable("source request transport disconnected".into()));
                }
            }
        }
        loop {
            control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
            match receiver.recv_timeout(SOURCE_WAIT_POLL) {
                Ok(Ok(frames)) => return Ok(frames),
                Ok(Err(reason)) => return Err(unavailable(reason.detail().to_owned())),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    control.check().map_err(|_| EffectTemporalExecutionError::Canceled)?;
                    return Err(unavailable("source request owner retired".into()));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::preview_frame_store::{
        MediaWorkReservationAdmission, PreviewFrameStoreAdapter, PreviewFrameStoreAdapterConfig,
    };

    fn test_frame() -> MediaPreviewFrame {
        MediaPreviewFrame::from_working(
            CpuColorFrame::working(mondrian_core::WorkingRgbaF32Frame {
                width: 1,
                height: 1,
                sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
                data: vec![[0.25, 0.5, 2.0, 1.0]],
                alpha: mondrian_core::ColorFrameAlpha::StraightCoverage,
                color_space: mondrian_core::WorkingColorSpace::LinearRec709,
            }),
            mondrian_core::Resolution { width: 1, height: 1 },
            crate::app::preview_execution::PreviewSemanticIdentityBuilder::new(
                b"source-partial-ready",
            )
            .finish_identity(),
            mondrian_playback::FramePresentationQuality::Ready,
            crate::app::preview_execution::PreviewDecodeExecutionSummary::from_path(
                mondrian_media::PreviewDecodeExecutionPath::SoftwareCpu,
            ),
        )
    }

    fn test_keys(file: &tempfile::NamedTempFile) -> [MediaPreviewKey; 2] {
        std::fs::write(file.path(), b"source identity").unwrap();
        let path = file.path().canonicalize().unwrap();
        let key = MediaPreviewKey::test_cpu(
            path.clone(),
            mondrian_media::MediaFileFingerprint::capture(&path),
            mondrian_core::TimelineTime::ZERO,
            mondrian_core::Resolution { width: 1, height: 1 },
            mondrian_media::PreviewSourceColorContract::automatic(
                mondrian_core::ColorSpace::Rec709,
                mondrian_media::DecodedVideoRange::Full,
            ),
        );
        let mut next = key.clone();
        next.decode = key
            .decode
            .at_source_sample(mondrian_core::SourceSampleTarget::covering(
                mondrian_core::TimelineTime::new(1, 1).unwrap(),
            ))
            .unwrap();
        [key, next]
    }

    fn test_policy() -> PreviewMediaWorkPolicy {
        PreviewMediaWorkPolicy {
            intent: super::super::preview_access_mode::MediaPreviewRequestIntent::Prefetch,
            access_mode: mondrian_media::PreviewDecodeAccessMode::RandomAccessStillFrame,
            deadline: None,
            demand_identity: None,
            direction: mondrian_media::PreviewPlaybackDirection::Forward,
        }
    }

    #[test]
    fn processor_source_partial_ready_retains_one_store_lease_and_releases_on_cancellation() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let [key, next] = test_keys(&file);
        let frame = test_frame();
        let bytes = frame.reserved_cpu_bytes();
        let mut store = PreviewFrameStoreAdapter::default();
        let MediaWorkReservationAdmission::Reserved(lease) = store
            .reserve_media_work(
                &key,
                mondrian_playback::MediaWorkReservationIntent::Prefetch,
                bytes,
                0,
            )
            .unwrap()
        else {
            panic!("original physical Store reservation")
        };
        assert!(store.insert_media_frame(key.clone(), frame, lease).is_admitted());
        let epoch = mondrian_playback::PlaybackEngine::default().snapshot().epoch;
        let active = Arc::new(AtomicBool::new(true));
        let owner = SourceWaitOwner(active.clone());
        let (reply, receiver) = mpsc::sync_channel(1);
        let mut request = PreviewProcessorSourceRequest {
            scope: PreviewProcessorFeedbackScope { key: None, generation: 1, epoch },
            policy: test_policy(),
            keys: vec![key.clone(), next],
            ready: vec![None, None],
            reply,
            active,
            retry_admission: false,
        };
        let mut first_fetches = 0;
        assert!(!request.poll(|requested, _| {
                if requested == &key {
                    first_fetches += 1;
                    PreviewTimelineMediaFrame::Ready(store.media_frame(&key).unwrap())
                } else {
                    PreviewTimelineMediaFrame::Pending {
                        wait: super::super::preview_timeline_execution::PreviewTimelineMediaWait::Producer,
                    }
                }
            }));
        store.clear_media_frames();
        assert_eq!(store.diagnostics().media_aggregate_reserved_bytes, bytes);
        assert!(!request.needs_admission_retry());
        assert!(!request.poll(|requested, _| {
                assert_ne!(requested, &key, "Ready dependency must not be reacquired");
                PreviewTimelineMediaFrame::Pending {
                    wait: super::super::preview_timeline_execution::PreviewTimelineMediaWait::RetryAdmission,
                }
            }));
        assert!(request.needs_admission_retry());
        assert_eq!(first_fetches, 1);
        drop(owner);
        assert!(request.poll(|_, _| panic!("canceled request must not admit more work")));
        drop(request);
        assert!(receiver.try_recv().is_err());
        assert_eq!(store.diagnostics().media_aggregate_reserved_bytes, 0);
    }

    #[test]
    fn processor_source_frozen_waves_retire_before_the_next_reference() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let keys = test_keys(&file);
        let store = std::cell::RefCell::new(PreviewFrameStoreAdapter::new(
            PreviewFrameStoreAdapterConfig {
                current_media_working_set_entry_limit: 1,
                ..Default::default()
            },
        ));
        let bytes = test_frame().reserved_cpu_bytes();
        let epoch = mondrian_playback::PlaybackEngine::default().snapshot().epoch;
        let demand = mondrian_playback::MediaWorkDemandId::for_preview_generation(epoch, 1, 0);
        let work = PreviewProcessorSourceWork::from_bindings(
            PreviewMediaWorkPolicy {
                intent: MediaPreviewRequestIntent::Current(demand),
                ..test_policy()
            },
            [],
        );
        let mut publish = |mut request: PreviewProcessorSourceRequest| {
            let mut store = store.borrow_mut();
            assert_eq!(request.keys.len(), 1);
            assert_eq!(
                request.policy.intent,
                MediaPreviewRequestIntent::CurrentReference(demand)
            );
            let key = request.keys[0].clone();
            let MediaWorkReservationAdmission::Reserved(lease) = store
                .reserve_media_work(&key, request.policy.intent.media_work_intent(), bytes, 0)
                .unwrap()
            else {
                panic!("reference reserves one exact frame")
            };
            assert!(store.insert_media_frame(key.clone(), test_frame(), lease).is_admitted());
            assert!(request.poll(|requested, _| {
                PreviewTimelineMediaFrame::Ready(
                    store.protected_media_frame(requested, demand).unwrap().unwrap(),
                )
            }));
            Ok(())
        };
        let scope = PreviewProcessorFeedbackScope { key: None, generation: 1, epoch };
        let mut client = PreviewProcessorSourceClient::new(scope, &work, &mut publish);
        let mut control = EffectProcessorControl::uncancelled();
        for key in &keys {
            let frames = client
                .request_frozen_frames(std::slice::from_ref(key), None, true, &mut control)
                .unwrap();
            assert_eq!(frames.len(), 1);
            assert_eq!(frames[0].source_key(), Some(key));
            drop(frames);
        }
        assert_eq!(
            store.borrow().diagnostics().media_aggregate_reserved_bytes,
            2 * bytes
        );
        assert_eq!(
            store.borrow().diagnostics().media_current_working_set_entry_high_water,
            1
        );
        assert!(store.borrow_mut().media_frame(&keys[0]).is_some());
        let mut publish_wrong_sample = |mut request: PreviewProcessorSourceRequest| {
            assert!(request.poll(|_, _| PreviewTimelineMediaFrame::Ready(
                test_frame().with_source_key(keys[0].clone())
            )));
            Ok(())
        };
        let mut client = PreviewProcessorSourceClient::new(scope, &work, &mut publish_wrong_sample);
        let rejected = client.request_frozen_frames(&keys[1..], None, true, &mut control);
        assert!(
            rejected.is_err(),
            "another sample must not enter the reference wave"
        );
    }
}
