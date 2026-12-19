mod stale_retirement;
mod terminal_batch;

use super::*;
use mondrian_core::{
    NativeAudioAuthorBoundaryFacts, NativeAudioAuthorCallback, NativeAudioAuthorProposal,
    NativeAudioEditorControlIntent as Intent, NativeAudioEditorControlOutcome as Outcome,
    NativeAudioEditorControlSubmission as Submission, NativeAudioEditorTarget as Target,
    NativeAudioParameterCallbackPhase,
};
use std::sync::atomic::AtomicUsize;

// Actual Media/Core installation and queue contracts with an explicit
// portable adapter. No native HWND, SDK or author Session claim.
struct Renderer {
    installed: Arc<NativeInstallationProbe>,
    target: Mutex<Option<Target>>,
    attachment: Mutex<Option<Target>>,
    pending: AtomicBool,
    observation_polls: Option<Mutex<Vec<Option<Target>>>>,
    state_entry: AtomicBool,
    enters: AtomicUsize,
    processed: Mutex<Vec<AudioPcmRenderRequest>>,
    refused: Mutex<Vec<AudioPcmRenderRequest>>,
    installs: AtomicUsize,
    acks: AtomicUsize,
    closes: AtomicUsize,
    apply_entered: AtomicBool,
    apply_release: AtomicBool,
    gated: bool,
    policy_queries: AtomicUsize,
    policy_gated: AtomicBool,
    output_shutdown_started: Arc<AtomicBool>,
    dropped_on: Arc<Mutex<Option<(thread::ThreadId, bool)>>>,
    request_drops: Arc<Mutex<Vec<thread::ThreadId>>>,
    request_drop_panics: AtomicBool,
}
impl Drop for Renderer {
    fn drop(&mut self) {
        *self.dropped_on.lock() = Some((
            thread::current().id(),
            !self.output_shutdown_started.load(Ordering::Acquire),
        ));
    }
}
impl Renderer {
    fn new(gated: bool) -> Arc<Self> {
        Arc::new(Self {
            installed: NativeInstallationProbe::new(false, false),
            target: Mutex::new(None),
            attachment: Mutex::new(None),
            pending: AtomicBool::new(false),
            observation_polls: None,
            state_entry: AtomicBool::new(false),
            enters: AtomicUsize::new(0),
            processed: Mutex::new(Vec::new()),
            refused: Mutex::new(Vec::new()),
            installs: AtomicUsize::new(0),
            acks: AtomicUsize::new(0),
            closes: AtomicUsize::new(0),
            apply_entered: AtomicBool::new(false),
            apply_release: AtomicBool::new(false),
            gated,
            policy_queries: AtomicUsize::new(0),
            policy_gated: AtomicBool::new(false),
            output_shutdown_started: Arc::new(AtomicBool::new(false)),
            dropped_on: Arc::new(Mutex::new(None)),
            request_drops: Arc::new(Mutex::new(Vec::new())),
            request_drop_panics: AtomicBool::new(false),
        })
    }
    fn address(&self) -> Target {
        let root_plan = mondrian_core::AudioPreparedPlanId::new();
        let root_session = mondrian_core::AudioRenderSessionId::new();
        let target = Target {
            root_plan,
            root_session,
            local_plan: root_plan,
            local_session: root_session,
            instance: mondrian_core::AudioProcessorInstanceId::new(),
            owner: mondrian_core::NativeAudioEditorOccurrenceOwner::Output(
                mondrian_core::ProgramOutputId::new(),
            ),
            insertion: mondrian_core::NativeAudioEditorInsertion::PreFader,
            continuity_epoch: None,
            binding: mondrian_core::AudioProcessorBindingId::new(),
            installed_generation: self
                .installed
                .verifier()
                .current_claim()
                .expect("actual current slot")
                .generation(),
        };
        *self.target.lock() = Some(target);
        *self.attachment.lock() = Some(target);
        target
    }
    fn request(
        self: &Arc<Self>,
        target: Target,
        revision: u64,
        retry: bool,
    ) -> Box<dyn AudioPcmNativeAuthorHandoff> {
        let proposal = NativeAudioAuthorProposal::project(
            target,
            mondrian_core::SequenceId::new(),
            revision,
            NativeAudioAuthorBoundaryFacts {
                completion: mondrian_core::NativeAudioAuthorCompletion::Nonterminal,
                open_parameter_edits: 1,
                group_depth: 0,
            },
            vec![NativeAudioAuthorCallback::Parameter {
                parameter: mondrian_core::ParameterId::new_static("native.gain"),
                phase: NativeAudioParameterCallbackPhase::Value,
                value_bits: Some(0.75f64.to_bits()),
            }],
            None,
        )
        .expect("bounded portable completion facts");
        Box::new(Request {
            renderer: Arc::clone(self),
            erased: self.clone(),
            proposal,
            target,
            retry,
        })
    }
}
impl AudioPcmRenderer for Renderer {
    fn bind_native_child_settlement(
        &self,
        registrar: &mondrian_core::NativeChildSettlementRegistrar,
    ) -> Result<(), mondrian_core::NativeChildSettlementError> {
        self.installed.bind_native_child_settlement(registrar)
    }
    fn owner_installation_verifier(&self) -> Option<AudioOwnerInstallationVerifier> {
        self.installed.owner_installation_verifier()
    }
    fn bind_owner_installation(
        &self,
        verifier: AudioOwnerInstallationVerifier,
    ) -> Result<bool, AudioOwnerInstallationError> {
        self.installed.bind_owner_installation(verifier)
    }
    fn install_native_owner_bindings(
        &self,
        claim: &AudioOwnerInstallationClaim,
        cancellation: &ExecutionCancellationToken,
    ) -> mondrian_core::Result<AudioPcmNativeOwnerBindingStatus> {
        self.installed.install_native_owner_bindings(claim, cancellation)
    }
    fn native_observations_supported(&self) -> bool {
        self.observation_polls.is_some()
    }
    fn poll_native_observations(
        &self,
        priority: Option<&Target>,
        _cancellation: &ExecutionCancellationToken,
    ) -> mondrian_core::Result<Option<mondrian_core::NativeAudioObservationBatch>> {
        self.observation_polls
            .as_ref()
            .expect("test enabled observation polling")
            .lock()
            .push(priority.copied());
        Ok(None)
    }
    fn render(
        &self,
        request: AudioPcmRenderRequest,
        _: &ExecutionCancellationToken,
    ) -> mondrian_core::Result<AudioPcmRenderOutcome> {
        if self.pending.load(Ordering::Acquire) {
            self.refused.lock().push(request);
            return Ok(AudioPcmRenderOutcome::DeferredForNativeAuthor {
                target: Box::new(self.target.lock().expect("actual fixture address")),
                entry_pending: matches!(request.continuity, AudioPcmContinuity::Enter(_)),
            });
        }
        if matches!(request.continuity, AudioPcmContinuity::Enter(_)) {
            self.enters.fetch_add(1, Ordering::AcqRel);
        }
        let mut processed = self.processed.lock();
        if let Some(previous) = processed.last()
            && !(self.state_entry.load(Ordering::Acquire)
                && matches!(request.continuity, AudioPcmContinuity::Enter(_)))
        {
            assert_eq!(request.start_sample,previous.start_sample+i64::try_from(previous.frame_count).expect("bounded frames"),
                        "after held root windows the existing Session must continue the first unrendered coordinate");
            assert!(
                matches!(request.continuity, AudioPcmContinuity::Continue(_)),
                "author handoff cannot re-enter continuity"
            );
        }
        processed.push(request);
        Ok(AudioPcmRenderOutcome::Rendered(AudioBuffer::silent(
            request.sample_rate,
            request.channel_layout,
            request.frame_count,
        )))
    }
    fn control_native_editor(
        &self,
        intent: Intent,
        cancellation: &ExecutionCancellationToken,
    ) -> mondrian_core::Result<Outcome> {
        if cancellation.is_canceled() {
            return Ok(Outcome::Refused(
                mondrian_core::NativeAudioEditorControlRefusal::Cancelled,
            ));
        }
        let current = self.target.lock().expect("current same-object target");
        if let Intent::Open { target, .. } = &intent
            && *target == current
        {
            *self.attachment.lock() = Some(*target);
            return Ok(Outcome::Opened { target: *target, width: 320, height: 160 });
        }
        if let Intent::Close { target } = intent
            && *self.attachment.lock() == Some(target)
        {
            self.installed
                .verifier()
                .current_claim()
                .expect("actual current installed claim");
            self.closes.fetch_add(1, Ordering::AcqRel);
            *self.attachment.lock() = None;
            return Ok(Outcome::Closed { target: current });
        }
        Ok(Outcome::Refused(
            mondrian_core::NativeAudioEditorControlRefusal::OwnerChanged,
        ))
    }
}
struct Request {
    renderer: Arc<Renderer>,
    erased: Arc<dyn AudioPcmRenderer>,
    proposal: NativeAudioAuthorProposal,
    target: Target,
    retry: bool,
}
impl Drop for Request {
    fn drop(&mut self) {
        self.renderer.request_drops.lock().push(thread::current().id());
        assert!(
            !self.renderer.request_drop_panics.load(Ordering::Acquire),
            "controlled completion foreign owner Drop panic"
        );
    }
}
impl AudioPcmNativeAuthorHandoff for Request {
    fn continuity_policy(
        &self,
        _: &ExecutionCancellationToken,
    ) -> Result<AudioPcmNativeAuthorHandoffContinuity, AudioPcmNativeAuthorHandoffRefusal> {
        self.renderer.policy_queries.fetch_add(1, Ordering::AcqRel);
        if self.renderer.policy_gated.load(Ordering::Acquire) {
            let deadline = Instant::now() + Duration::from_secs(2);
            while !self.renderer.apply_release.load(Ordering::Acquire) && Instant::now() < deadline
            {
                thread::yield_now();
            }
        }
        Ok(if self.renderer.state_entry.load(Ordering::Acquire) {
            AudioPcmNativeAuthorHandoffContinuity::StateEntryRequired
        } else {
            AudioPcmNativeAuthorHandoffContinuity::Preserved
        })
    }
    fn renderer(&self) -> &Arc<dyn AudioPcmRenderer> {
        &self.erased
    }
    fn proposal(&self) -> &NativeAudioAuthorProposal {
        &self.proposal
    }
    fn expected_target(&self) -> Target {
        self.target
    }
    fn intent(&self) -> AudioPcmNativeAuthorHandoffIntent {
        if self.retry {
            AudioPcmNativeAuthorHandoffIntent::Acknowledge
        } else {
            AudioPcmNativeAuthorHandoffIntent::Install
        }
    }
    fn acknowledge(
        &self,
        cancellation: &ExecutionCancellationToken,
    ) -> AudioPcmNativeAuthorHandoffOutcome {
        if cancellation.is_canceled() {
            return AudioPcmNativeAuthorHandoffOutcome::Refused(
                AudioPcmNativeAuthorHandoffRefusal::Cancelled,
            );
        }
        self.renderer.acks.fetch_add(1, Ordering::AcqRel);
        self.renderer.pending.store(false, Ordering::Release);
        AudioPcmNativeAuthorHandoffOutcome::Acknowledged {
            claim: self.renderer.installed.verifier().current_claim().expect("actual current slot"),
            target: Box::new(self.renderer.target.lock().expect("current installed target")),
            continuity: if self.renderer.state_entry.load(Ordering::Acquire) {
                AudioPcmNativeAuthorHandoffContinuity::StateEntryRequired
            } else {
                AudioPcmNativeAuthorHandoffContinuity::Preserved
            },
        }
    }
    fn apply(
        &self,
        destination: AudioOwnerInstallationVerifier,
        authorization: &mut mondrian_core::AudioOwnerRuntimeInstallationAuthorization,
        cancellation: &ExecutionCancellationToken,
    ) -> AudioPcmNativeAuthorHandoffOutcome {
        self.renderer.apply_entered.store(true, Ordering::Release);
        let deadline = Instant::now() + Duration::from_secs(2);
        while self.renderer.gated
            && !self.renderer.apply_release.load(Ordering::Acquire)
            && !cancellation.is_canceled()
            && Instant::now() < deadline
        {
            thread::yield_now();
        }
        if cancellation.is_canceled() {
            return AudioPcmNativeAuthorHandoffOutcome::Refused(
                AudioPcmNativeAuthorHandoffRefusal::Cancelled,
            );
        }
        let mut verifier = self.renderer.installed.verifier.lock();
        let mut target = self.renderer.target.lock();
        let mut next = target.expect("same actual target");
        next.root_plan = mondrian_core::AudioPreparedPlanId::new();
        next.local_plan = next.root_plan;
        if self.renderer.state_entry.load(Ordering::Acquire) {
            next.root_session = mondrian_core::AudioRenderSessionId::new();
            next.local_session = next.root_session;
            next.continuity_epoch = None;
        }
        next.binding = mondrian_core::AudioProcessorBindingId::new();
        let commit = authorization
            .begin_commit(&destination)
            .expect("actual private-source authorization");
        let claim = commit.commit();
        next.installed_generation = claim.generation();
        let retired = verifier.replace(destination);
        *target = Some(next);
        drop(verifier);
        drop(target);
        drop(retired);
        self.renderer.installs.fetch_add(1, Ordering::AcqRel);
        self.acknowledge(cancellation)
    }
}
fn wait(
    playback: &mut AudioPlayback,
    predicate: impl Fn(&[AudioPlaybackEvent]) -> bool,
) -> Vec<AudioPlaybackEvent> {
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut events = Vec::new();
    while Instant::now() < deadline {
        events.extend(
            playback
                .poll(AudioPlaybackMode::Consume, sample_position(0))
                .expect("actual queue poll")
                .events,
        );
        if predicate(&events) {
            return events;
        }
        thread::yield_now();
    }
    panic!("actual native author queue boundary did not complete");
}
fn setup(
    gated: bool,
) -> (
    AudioPlayback,
    Arc<Mutex<FakeOutputState>>,
    Arc<Renderer>,
    Target,
) {
    let (mut playback, output) = playback_with_buffered_frames(0);
    let renderer = Renderer::new(gated);
    playback
        .prepare(
            sample_position(0),
            renderer.clone(),
            AudioPcmContinuityModel::GenerationState,
        )
        .expect("actual retained renderer");
    settle_native_installation(&mut playback);
    let target = renderer.address();
    poll_until_settled(&mut playback, sample_position(0));
    assert_eq!(renderer.enters.load(Ordering::Acquire), 1);
    (playback, output, renderer, target)
}

// Actual Media producer/retirement threads and Core installation with
// the portable adapter above; no SDK/plugin or native voice qualification.
fn completion_owner_shutdown(closed_receiver: bool, panic_on_drop: bool) {
    let renderer = Renderer::new(false);
    renderer.request_drop_panics.store(panic_on_drop, Ordering::Release);
    let (output, _) = fake_output_with_control(FakeOutputControl {
        shutdown_started: Some(Arc::clone(&renderer.output_shutdown_started)),
        ..Default::default()
    });
    let mut playback =
        AudioPlayback::with_output(test_config(), output).expect("actual Media workers");
    playback
        .prepare(
            sample_position(0),
            renderer.clone(),
            AudioPcmContinuityModel::GenerationState,
        )
        .expect("actual retained renderer");
    settle_native_installation(&mut playback);
    let target = renderer.address();
    poll_until_settled(&mut playback, sample_position(0));
    let retirement_thread = playback
        .render_retirement_workers
        .first()
        .expect("original retirement worker")
        .handle
        .thread()
        .id();
    let caller_thread = thread::current().id();
    let dropped_on = Arc::clone(&renderer.dropped_on);
    let request_drops = Arc::clone(&renderer.request_drops);
    let weak = Arc::downgrade(&renderer);
    if closed_receiver {
        let (sender, receiver) = mpsc::channel();
        drop(sender);
        // Close the actual producer's receiver. No extra sender is
        // retained, so the existing send path must handle SendError.
        drop(std::mem::replace(&mut playback.completion_rx, receiver));
    }
    renderer.state_entry.store(true, Ordering::Release);
    renderer.pending.store(true, Ordering::Release);
    let published_before = playback.render_queue.completion_publications.load(Ordering::Acquire);
    assert!(playback
        .request_native_author_handoff(renderer.request(target, 19, false))
        .expect("actual request admission"));
    let deadline = Instant::now() + Duration::from_secs(2);
    while renderer.policy_queries.load(Ordering::Acquire) == 0 && Instant::now() < deadline {
        thread::yield_now();
    }
    assert_eq!(
        renderer.policy_queries.load(Ordering::Acquire),
        1,
        "actual producer reached the state-entry policy"
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    if closed_receiver {
        while !playback.render_worker.as_ref().expect("actual producer").is_finished()
            && Instant::now() < deadline
        {
            thread::yield_now();
        }
        assert!(
            playback.render_worker.as_ref().expect("actual producer").is_finished(),
            "SendError must finish the producer before shutdown stops publication"
        );
        assert_eq!(
            playback.render_queue.completion_publications.load(Ordering::Acquire),
            published_before
        );
    } else {
        while playback.render_queue.completion_publications.load(Ordering::Acquire)
            == published_before
            && Instant::now() < deadline
        {
            thread::yield_now();
        }
        assert_eq!(
            playback.render_queue.completion_publications.load(Ordering::Acquire),
            published_before + 1,
            "actual completion published while receiver remains unconsumed"
        );
    }
    // Join only after actual send success/SendError is established.
    // Neither branch polls or removes a queued completion.
    playback.stop_render_worker();
    assert_eq!(renderer.installs.load(Ordering::Acquire), 0);
    assert_eq!(renderer.acks.load(Ordering::Acquire), 0);
    assert!(!renderer.output_shutdown_started.load(Ordering::Acquire));
    if !closed_receiver {
        assert!(
            request_drops.lock().is_empty(),
            "unconsumed Work is still held"
        );
        assert!(playback.native_author_handoff_in_flight.is_some());
    }
    drop(renderer);
    let evidence = playback.shutdown_and_wait();
    if panic_on_drop {
        assert_eq!(evidence.foreign_owner_panics, 1, "{evidence:?}");
        assert_eq!(evidence.foreign_owner_abandonments, 0);
        assert!(!evidence.shutdown_resource_facts_complete_at_deadline);
        assert!(evidence.shutdown_owner_lifetime_unresolved_at_deadline);
        assert!(!evidence.all_workers_terminated());
    } else {
        assert!(evidence.all_workers_terminated(), "{evidence:?}");
    }
    assert!(
        weak.upgrade().is_none(),
        "last renderer owner was actually released"
    );
    let request_threads = request_drops.lock().clone();
    assert_eq!(request_threads.len(), 1, "request retired exactly once");
    assert_eq!(
                request_threads[0],
                retirement_thread,
                "completion owner must retire on original retirement thread; closed_receiver={closed_receiver}"
            );
    let (renderer_thread, before_output_shutdown) =
        dropped_on.lock().expect("actual last renderer Drop");
    assert_eq!(renderer_thread, retirement_thread);
    assert_ne!(renderer_thread, caller_thread);
    assert!(
        before_output_shutdown,
        "completion owner must retire before output shutdown and receipt construction"
    );
}

#[test]
fn unconsumed_awaiting_completion_retires_before_shutdown_receipt() {
    completion_owner_shutdown(false, false);
}

#[test]
fn failed_completion_send_retires_owner_on_original_retirement_worker() {
    completion_owner_shutdown(true, false);
}

#[test]
fn completion_drop_panic_is_accounted_before_shutdown_receipt() {
    completion_owner_shutdown(false, true);
}

fn stopped_completion_publication(retirement_stopped: bool) {
    let (mut playback, _, renderer, target) = setup(false);
    let retirement_thread = playback
        .render_retirement_workers
        .first()
        .expect("original retirement worker")
        .handle
        .thread()
        .id();
    let requests = Arc::clone(&renderer.request_drops);
    let weak = Arc::downgrade(&renderer);
    let published_before = playback.render_queue.completion_publications.load(Ordering::Acquire);
    renderer.state_entry.store(true, Ordering::Release);
    renderer.pending.store(true, Ordering::Release);
    renderer.policy_gated.store(true, Ordering::Release);
    assert!(playback
        .request_native_author_handoff(renderer.request(target, 19, false))
        .expect("actual held request"));
    let deadline = Instant::now() + Duration::from_secs(2);
    while renderer.policy_queries.load(Ordering::Acquire) == 0 && Instant::now() < deadline {
        thread::yield_now();
    }
    assert_eq!(renderer.policy_queries.load(Ordering::Acquire), 1);
    assert_eq!(
        playback.render_queue.completion_publications.load(Ordering::Acquire),
        published_before,
        "actual producer remains inside the policy latch"
    );
    playback.begin_shutdown();
    if retirement_stopped {
        playback.render_retirement_queue.stop();
    }
    renderer.apply_release.store(true, Ordering::Release);
    let deadline = Instant::now() + Duration::from_secs(2);
    while !playback.render_worker.as_ref().expect("actual producer").is_finished()
        && Instant::now() < deadline
    {
        thread::yield_now();
    }
    assert!(playback.render_worker.as_ref().expect("actual producer").is_finished());
    playback.stop_render_worker();
    let published_after = playback.render_queue.completion_publications.load(Ordering::Acquire);
    drop(renderer);
    let evidence = playback.shutdown_and_wait();
    assert_eq!(
        published_after, published_before,
        "stopped producer must not publish a late completion"
    );
    if retirement_stopped {
        assert!(evidence.foreign_owner_abandonments > 0, "{evidence:?}");
        assert!(evidence.shutdown_owner_lifetime_unresolved_at_deadline);
        assert!(!evidence.shutdown_resource_facts_complete_at_deadline);
        assert!(
            requests.lock().is_empty(),
            "stopped queue must not caller-drop Work"
        );
        assert!(
            weak.upgrade().is_some(),
            "abandonment retains the unresolved owner"
        );
    } else {
        assert!(evidence.all_workers_terminated(), "{evidence:?}");
        assert_eq!(*requests.lock(), [retirement_thread]);
        assert!(weak.upgrade().is_none());
    }
}

#[test]
fn stopped_publication_retires_late_completion_on_original_worker() {
    stopped_completion_publication(false);
}

#[test]
fn stopped_retirement_abandons_late_completion_without_caller_drop() {
    stopped_completion_publication(true);
}

#[test]
fn native_scope_media_waits_real_output_token_keeps_same_arc_seek_and_enters_fresh_pcm() {
    let (mut playback, output, renderer, target) = setup(false);
    renderer.state_entry.store(true, Ordering::Release);
    renderer.pending.store(true, Ordering::Release);
    output.lock().auto_confirm_quiescence = false;
    assert!(playback
        .request_native_author_handoff(renderer.request(target, 19, false))
        .expect("one serial queue"));
    wait(&mut playback, |events| {
        events.iter().any(|event| {
            matches!(
                event,
                AudioPlaybackEvent::NativeAuthorStateEntryRequired { .. }
            )
        })
    });
    let generation = playback.generation;
    let materialization =
        playback.renderer.as_ref().expect("actual retained source").materialization_id;
    let claim = playback.owner_installation.current_claim().expect("source").expect("installed");
    assert_eq!(
        renderer.installs.load(Ordering::Acquire),
        0,
        "no foreign state application while output is alive"
    );
    assert!(!playback
        .finalize_native_control_anchor(generation, sample_position(17))
        .expect("not quiesced"));
    playback
        .prepare(
            sample_position(17),
            renderer.clone(),
            AudioPcmContinuityModel::GenerationState,
        )
        .expect("human seek keeps the captured exact Arc and pending native work");
    assert_eq!(
        playback.renderer.as_ref().expect("source").materialization_id,
        materialization
    );
    let current_claim = playback
        .owner_installation
        .current_claim()
        .expect("actual source")
        .expect("unchanged installed slot");
    assert_eq!(current_claim.generation(), claim.generation());
    let verifier = renderer.installed.verifier();
    assert!(verifier.validate(&current_claim).is_ok());
    assert!(verifier.validate(&claim).is_ok());
    assert_eq!(renderer.installs.load(Ordering::Acquire), 0);
    {
        let mut output = output.lock();
        output.confirmed_quiescence_revision = output.quiescence_revision;
    }
    wait(&mut playback, |events| {
        events.iter().any(|event|matches!(event,
                AudioPlaybackEvent::NativeAuthorStateEntryOutputQuiesced {pending_generation,..} if *pending_generation==generation))
    });
    assert!(playback
        .finalize_native_control_anchor(generation, sample_position(17))
        .expect("actual token and current user anchor"));
    wait(&mut playback, |events| {
        events.iter().any(|event| {
            matches!(
                event,
                AudioPlaybackEvent::NativeAuthorHandoffObserved {
                    status: AudioPcmNativeAuthorHandoffStatus::Acknowledged {
                        continuity: AudioPcmNativeAuthorHandoffContinuity::StateEntryRequired,
                        ..
                    },
                    ..
                }
            )
        })
    });
    let installed = renderer.target.lock().expect("actual target");
    assert_eq!(renderer.installs.load(Ordering::Acquire), 1);
    assert_eq!(renderer.acks.load(Ordering::Acquire), 1);
    assert!(playback
        .finish_native_author_state_entry(installed, sample_position(17))
        .expect("exact accepted fresh entry"));
    poll_until_settled(&mut playback, sample_position(17));
    assert_eq!(
        renderer.enters.load(Ordering::Acquire),
        2,
        "explicit discontinuity has one fresh entry"
    );
    assert!(
        renderer.processed.lock().iter().any(|request| request.start_sample == 17
            && matches!(request.continuity, AudioPcmContinuity::Enter(_)))
    );
    assert_eq!(playback.render_substitution_count, 0);
    assert_eq!(
        playback.renderer.as_ref().expect("same source").materialization_id,
        materialization
    );
    assert!(!playback
        .finish_native_author_state_entry(installed, sample_position(17))
        .expect("one-shot completion"));
}
#[test]
fn native_scope_media_actual_source_replacement_cancels_original_work_without_install() {
    let (mut playback, output, renderer, target) = setup(false);
    renderer.state_entry.store(true, Ordering::Release);
    renderer.pending.store(true, Ordering::Release);
    output.lock().auto_confirm_quiescence = false;
    assert!(playback
        .request_native_author_handoff(renderer.request(target, 19, false))
        .expect("queue"));
    wait(&mut playback, |events| {
        events.iter().any(|event| {
            matches!(
                event,
                AudioPlaybackEvent::NativeAuthorStateEntryRequired { .. }
            )
        })
    });
    let replacement = Renderer::new(false);
    playback
        .prepare(
            sample_position(0),
            replacement,
            AudioPcmContinuityModel::GenerationState,
        )
        .expect("actual different source replaces the retained slot");
    {
        let mut output = output.lock();
        output.confirmed_quiescence_revision = output.quiescence_revision;
    }
    settle_native_installation(&mut playback);
    for _ in 0..3 {
        playback
            .poll(AudioPlaybackMode::Idle, sample_position(0))
            .expect("old completion settles");
    }
    assert_eq!(renderer.installs.load(Ordering::Acquire), 0);
    assert_eq!(renderer.acks.load(Ordering::Acquire), 0);
    assert!(playback.native_author_state_entry_target().is_none());
    assert_eq!(playback.render_substitution_count, 0);
}
#[test]
fn native_author_preserved_ack_does_not_resume_a_suspended_pcm_generation() {
    struct ReleaseApply(Arc<Renderer>);
    impl Drop for ReleaseApply {
        fn drop(&mut self) {
            self.0.apply_release.store(true, Ordering::Release);
        }
    }
    let (mut playback, output) = playback_with_buffered_frames(0);
    let renderer = Renderer::new(true);
    let release = ReleaseApply(Arc::clone(&renderer));
    let deadline = Instant::now() + Duration::from_secs(2);
    playback
        .prepare(
            sample_position(0),
            renderer.clone(),
            AudioPcmContinuityModel::GenerationStateFromOrigin(sample_position(0)),
        )
        .unwrap();
    while Instant::now() < deadline {
        playback.poll(AudioPlaybackMode::Idle, sample_position(0)).unwrap();
        if playback.native_owner_binding_status().is_some() {
            break;
        }
        thread::yield_now();
    }
    assert!(playback.native_owner_binding_status().is_some());
    let target = renderer.address();
    renderer.pending.store(true, Ordering::Release);
    while Instant::now() < deadline {
        playback.poll(AudioPlaybackMode::Consume, sample_position(0)).unwrap();
        if matches!(
            playback.native_control_hold,
            Some(NativeControlHold::AuthorPending { first_unrendered_sample: Some(0), .. })
        ) {
            break;
        }
        thread::yield_now();
    }
    assert!(
        matches!(
            playback.native_control_hold,
            Some(NativeControlHold::AuthorPending { first_unrendered_sample: Some(0), .. })
        ),
        "actual deferred PCM establishes the first unrendered coordinate"
    );
    assert_eq!(renderer.refused.lock()[0].start_sample, 0);
    assert!(playback
        .request_native_author_handoff(renderer.request(target, 1, false))
        .unwrap());
    while !renderer.apply_entered.load(Ordering::Acquire) && Instant::now() < deadline {
        thread::yield_now();
    }
    assert!(
        renderer.apply_entered.load(Ordering::Acquire),
        "real queued author apply is in flight"
    );
    let materialization = playback.renderer.as_ref().unwrap().materialization_id;
    let old_claim = renderer.installed.verifier().current_claim().unwrap();
    let old_pcm = playback.generation_cancellation.clone();
    let old_native = playback.native_control_cancellation.clone();
    let old_generation = playback.generation;
    {
        let mut state = output.lock();
        state.queued_frames = 11;
        let snapshot = state.snapshot.as_mut().unwrap();
        snapshot.active = true;
        snapshot.buffered_frames = 11;
    }
    let idle = playback.poll(AudioPlaybackMode::Idle, sample_position(5));
    if let Err(error) = idle {
        assert_eq!(
            error,
            AudioPlaybackError::FreshEntryOriginMismatch {
                required: sample_position(0),
                actual: sample_position(5),
            }
        );
    }
    assert!(old_pcm.is_canceled());
    assert_ne!(playback.generation, old_generation);
    assert!(!old_native.is_canceled());
    assert!(renderer.installed.verifier().validate(&old_claim).is_ok());
    assert_eq!(
        playback.renderer.as_ref().unwrap().materialization_id,
        materialization
    );
    assert_eq!(playback.generation_render_anchor, None);
    assert!(playback.render_blocked);
    assert!(!output.lock().snapshot.unwrap().active);
    let suspended_next = playback.next_start_sample;
    assert_ne!(
        suspended_next, 0,
        "Suspend must not schedule the legal origin as an implicit replay"
    );
    release.0.apply_release.store(true, Ordering::Release);
    let mut events = Vec::new();
    while Instant::now() < deadline {
        events.extend(playback.poll(AudioPlaybackMode::Idle, sample_position(5)).unwrap().events);
        if events.iter().any(|event| {
            matches!(
                event,
                AudioPlaybackEvent::NativeAuthorHandoffObserved {
                    status: AudioPcmNativeAuthorHandoffStatus::Acknowledged {
                        continuity: AudioPcmNativeAuthorHandoffContinuity::Preserved,
                        ..
                    },
                    ..
                }
            )
        }) {
            break;
        }
        thread::yield_now();
    }
    assert!(
        events.iter().any(|event| matches!(
            event,
            AudioPlaybackEvent::NativeAuthorHandoffObserved {
                status: AudioPcmNativeAuthorHandoffStatus::Acknowledged {
                    continuity: AudioPcmNativeAuthorHandoffContinuity::Preserved,
                    ..
                },
                ..
            }
        )),
        "actual apply/commit/Ack must finish on the original serial queue"
    );
    assert_eq!(renderer.installs.load(Ordering::Acquire), 1);
    assert_eq!(renderer.acks.load(Ordering::Acquire), 1);
    assert_eq!(renderer.enters.load(Ordering::Acquire), 0);
    assert!(renderer.processed.lock().is_empty());
    assert_eq!(
        playback.next_start_sample, suspended_next,
        "Ack is not permission to rewind or render"
    );
    assert_eq!(playback.generation_render_anchor, None);
    assert!(playback.render_blocked);
    assert_eq!(
        playback.renderer.as_ref().unwrap().materialization_id,
        materialization
    );
    let current = renderer.target.lock().unwrap();
    assert_eq!(
        renderer.installed.verifier().current_claim().unwrap().generation(),
        current.installed_generation
    );
    assert!(!old_native.is_canceled());
    assert!(!output.lock().snapshot.unwrap().active);
    assert_eq!(output.lock().queued_frames, 0);
    // Check retained token identity only after successful real Ack.
    old_native.cancel();
    assert!(playback.native_control_cancellation.is_canceled());
    assert!(playback.shutdown_and_wait().all_workers_terminated());

    // A real Preserved Ack may finish before the output callback
    // acknowledges deactivation. Repeated pause/paused-seek must keep
    // that separate retirement obligation even after AuthorPending ends.
    {
        let (mut playback, output) = playback_with_buffered_frames(0);
        output.lock().auto_confirm_quiescence = false;
        let renderer = Renderer::new(true);
        let release = ReleaseApply(Arc::clone(&renderer));
        let deadline = Instant::now() + Duration::from_secs(2);
        playback
            .prepare(
                sample_position(0),
                renderer.clone(),
                AudioPcmContinuityModel::GenerationStateFromOrigin(sample_position(0)),
            )
            .unwrap();
        while Instant::now() < deadline {
            playback.poll(AudioPlaybackMode::Idle, sample_position(0)).unwrap();
            if playback.native_owner_binding_status().is_some() {
                break;
            }
            thread::yield_now();
        }
        assert_eq!(
            playback.native_owner_binding_status(),
            Some(AudioPcmNativeOwnerBindingStatus::Ready)
        );
        let materialization = playback.renderer.as_ref().unwrap().materialization_id;
        let native_token = playback.native_control_cancellation.clone();
        let target = renderer.address();
        renderer.pending.store(true, Ordering::Release);
        while Instant::now() < deadline {
            playback.poll(AudioPlaybackMode::Consume, sample_position(0)).unwrap();
            if matches!(
                playback.native_control_hold,
                Some(NativeControlHold::AuthorPending { first_unrendered_sample: Some(0), .. })
            ) {
                break;
            }
            thread::yield_now();
        }
        assert!(matches!(
            playback.native_control_hold,
            Some(NativeControlHold::AuthorPending { first_unrendered_sample: Some(0), .. })
        ));
        assert!(playback
            .request_native_author_handoff(renderer.request(target, 1, false))
            .unwrap());
        while !renderer.apply_entered.load(Ordering::Acquire) && Instant::now() < deadline {
            thread::yield_now();
        }
        assert!(renderer.apply_entered.load(Ordering::Acquire));
        {
            let mut state = output.lock();
            state.queued_frames = 11;
            let snapshot = state.snapshot.as_mut().unwrap();
            snapshot.active = true;
            snapshot.buffered_frames = 11;
        }
        playback.suspend(sample_position(5)).unwrap();
        let first_retirement =
            playback.native_control_output_retirement.expect("actual output obligation");
        let first_token = first_retirement.token.expect("actual deactivation token");
        assert_eq!(first_retirement.generation, playback.generation);
        assert!(!first_retirement.acknowledged);
        assert!(output.lock().confirmed_quiescence_revision < first_token.revision);
        assert!(!playback.output_generation_ready);
        assert!(playback.native_control_hold.is_some());
        release.0.apply_release.store(true, Ordering::Release);
        let mut events = Vec::new();
        while Instant::now() < deadline {
            events
                .extend(playback.poll(AudioPlaybackMode::Idle, sample_position(5)).unwrap().events);
            if renderer.acks.load(Ordering::Acquire) == 1 && playback.native_control_hold.is_none()
            {
                break;
            }
            thread::yield_now();
        }
        assert!(
            events.iter().any(|event| matches!(
                event,
                AudioPlaybackEvent::NativeAuthorHandoffObserved {
                    status: AudioPcmNativeAuthorHandoffStatus::Acknowledged {
                        continuity: AudioPcmNativeAuthorHandoffContinuity::Preserved,
                        ..
                    },
                    ..
                }
            )),
            "real queued apply/commit/Ack completed before callback acknowledgement"
        );
        assert_eq!(renderer.installs.load(Ordering::Acquire), 1);
        assert_eq!(renderer.acks.load(Ordering::Acquire), 1);
        assert!(playback.native_control_hold.is_none());
        let outstanding = playback
            .native_control_output_retirement
            .expect("Ack must not erase the unacknowledged output token");
        assert_eq!(outstanding.token, Some(first_token));
        assert!(!outstanding.acknowledged);
        assert!(output.lock().confirmed_quiescence_revision < first_token.revision);
        let old_work_unsettled = playback.pcm_journal.old_work_unsettled();
        let previous_generation = playback.generation;
        playback.suspend(sample_position(7)).unwrap();
        assert_ne!(playback.generation, previous_generation);
        let repeated = playback
            .native_control_output_retirement
            .expect("repeat Suspend must carry the pending output obligation");
        let current_token = repeated.token.expect("current real deactivation token");
        assert_eq!(repeated.generation, playback.generation);
        assert_eq!(repeated.token, playback.quiescence_token);
        assert_eq!(repeated.stream_generation, outstanding.stream_generation);
        assert_eq!(repeated.media_anchor, outstanding.media_anchor);
        assert!(!repeated.acknowledged);
        assert!(output.lock().confirmed_quiescence_revision < first_token.revision);
        assert!(output.lock().confirmed_quiescence_revision < current_token.revision);
        assert_eq!(
            playback.pcm_journal.old_work_unsettled(),
            old_work_unsettled
        );
        assert_eq!(playback.generation_render_anchor, None);
        assert!(playback.render_blocked);
        assert_eq!(playback.next_start_sample, 7);
        assert!(!output.lock().snapshot.unwrap().active);
        playback.poll(AudioPlaybackMode::Idle, sample_position(7)).unwrap();
        let still_pending = playback
            .native_control_output_retirement
            .expect("poll cannot manufacture callback acknowledgement");
        assert_eq!(still_pending.generation, playback.generation);
        assert!(!still_pending.acknowledged);
        assert!(!playback.output_generation_ready);
        assert_eq!(
            playback.pcm_journal.old_work_unsettled(),
            old_work_unsettled
        );
        // This changes only the existing fake output's callback witness,
        // never the native author result, claim, token or journal state.
        {
            let mut state = output.lock();
            assert_eq!(
                state.snapshot.unwrap().stream_generation,
                current_token.stream_generation
            );
            assert_eq!(state.quiescence_revision, current_token.revision);
            state.confirmed_quiescence_revision = current_token.revision;
        }
        while Instant::now() < deadline {
            playback.poll(AudioPlaybackMode::Idle, sample_position(7)).unwrap();
            if playback.native_control_output_retirement.is_none()
                && !playback.pcm_journal.old_work_unsettled()
            {
                break;
            }
            thread::yield_now();
        }
        assert!(playback.native_control_output_retirement.is_none());
        assert!(!playback.pcm_journal.old_work_unsettled());
        assert!(playback.output_generation_ready);
        assert_eq!(playback.generation_render_anchor, None);
        assert!(playback.render_blocked);
        assert_eq!(playback.next_start_sample, 7);
        assert_eq!(
            playback.renderer.as_ref().unwrap().materialization_id,
            materialization
        );
        assert_eq!(renderer.enters.load(Ordering::Acquire), 0);
        assert!(renderer.processed.lock().is_empty());
        assert!(!native_token.is_canceled());
        assert!(!output.lock().snapshot.unwrap().active);
        assert_eq!(output.lock().queued_frames, 0);
        assert!(playback.shutdown_and_wait().all_workers_terminated());
    }
}

#[test]
fn first_pcm_author_deferral_prioritizes_its_source_before_the_periodic_deadline() {
    let (mut playback, _) = playback_with_buffered_frames(0);
    let mut renderer = Renderer::new(false);
    Arc::get_mut(&mut renderer).unwrap().observation_polls = Some(Mutex::new(Vec::new()));
    let polls = renderer.observation_polls.as_ref().unwrap();
    let origin = sample_position(0);
    playback
        .prepare(
            origin,
            renderer.clone(),
            AudioPcmContinuityModel::GenerationState,
        )
        .unwrap();
    settle_native_installation(&mut playback);
    let target = renderer.address();

    // Issue and finish the first ordinary observation. Keep the next
    // periodic deadline well past the test's bounded worker wait.
    let deadline = Instant::now() + Duration::from_secs(2);
    while polls.lock().is_empty() || playback.native_diagnostic_in_flight.is_some() {
        playback.poll(AudioPlaybackMode::Idle, origin).unwrap();
        assert!(Instant::now() < deadline, "initial native observation");
        thread::yield_now();
    }
    let before = polls.lock().len();
    assert!(polls.lock().iter().all(Option::is_none));
    let periodic_deadline = Instant::now() + Duration::from_secs(30);
    playback.native_observation_schedule = NativeObservationSchedule::After(periodic_deadline);
    renderer.pending.store(true, Ordering::Release);
    wait(&mut playback, |events| {
        events
            .iter()
            .any(|event| matches!(event, AudioPlaybackEvent::NativeAuthorPending { .. }))
    });
    assert_ne!(
        playback.native_observation_schedule,
        NativeObservationSchedule::After(periodic_deadline)
    );
    assert!(playback.native_diagnostic_in_flight.is_some());
    let deadline = Instant::now() + Duration::from_secs(2);
    while polls.lock().len() == before {
        assert!(
            Instant::now() < deadline,
            "urgent observation ran on the original worker"
        );
        thread::yield_now();
    }
    assert_eq!(polls.lock()[before..], [Some(target)]);

    // Multiple old PCM completions share one blocking condition.
    playback.native_observation_schedule = NativeObservationSchedule::After(periodic_deadline);
    playback.begin_native_author_hold(target, Some(origin.sample()));
    assert_eq!(
        playback.native_observation_schedule,
        NativeObservationSchedule::After(periodic_deadline)
    );
    assert!(playback.shutdown_and_wait().all_workers_terminated());
}

#[test]
fn native_author_deferral_retries_the_unconsumed_generation_entry() {
    let (mut playback, _) = playback_with_buffered_frames(0);
    let renderer = Renderer::new(false);
    playback
        .prepare(
            sample_position(0),
            renderer.clone(),
            AudioPcmContinuityModel::GenerationState,
        )
        .unwrap();
    settle_native_installation(&mut playback);
    let target = renderer.address();
    let generation = playback.generation;
    renderer.pending.store(true, Ordering::Release);
    wait(&mut playback, |events| {
        events
            .iter()
            .any(|event| matches!(event, AudioPlaybackEvent::NativeAuthorPending { .. }))
    });
    let first = renderer.refused.lock()[0];
    assert_eq!(first.start_sample, 0);
    assert!(matches!(first.continuity, AudioPcmContinuity::Enter(_)));
    assert!(playback
        .request_native_author_handoff(renderer.request(target, 1, false))
        .unwrap());
    poll_until_settled(&mut playback, sample_position(0));

    assert_eq!(renderer.refused.lock().as_slice(), &[first]);
    assert_eq!(renderer.processed.lock().first().copied(), Some(first));
    assert_eq!(renderer.enters.load(Ordering::Acquire), 1);
    assert_eq!(playback.generation, generation);
    assert_eq!(playback.render_generation_recovery_count, 0);
}

#[test]
fn native_author_media_queued_deferred_windows_ack_and_continue_without_entry_or_generation_change()
{
    let (mut playback, output, renderer, target) = setup(false);
    let generation = playback.generation;
    renderer.pending.store(true, Ordering::Release);
    {
        let mut output = output.lock();
        output.queued_frames = 0;
        output.snapshot.as_mut().expect("actual fake output").buffered_frames = 0;
    }
    wait(&mut playback, |_| !renderer.refused.lock().is_empty());
    assert!(playback
        .request_native_author_handoff(renderer.request(target, 1, false))
        .expect("same queue admission"));
    wait(&mut playback, |events| {
        events.iter().any(|event| {
            matches!(
                event,
                AudioPlaybackEvent::NativeAuthorHandoffObserved {
                    status: AudioPcmNativeAuthorHandoffStatus::Acknowledged { .. },
                    ..
                }
            )
        })
    });
    poll_until_settled(&mut playback, sample_position(0));
    assert_eq!(playback.generation, generation);
    assert_eq!(renderer.enters.load(Ordering::Acquire), 1);
    assert_eq!(renderer.installs.load(Ordering::Acquire), 1);
    assert_eq!(renderer.acks.load(Ordering::Acquire), 1);
    assert_eq!(playback.render_substitution_count, 0);
    assert_eq!(playback.render_generation_recovery_count, 0);
    let held = renderer.refused.lock()[0].start_sample;
    assert!(
        renderer.processed.lock().iter().any(|request| request.start_sample == held),
        "the first held coordinate must actually resume"
    );
}
#[test]
fn native_author_media_observed_attachment_closes_after_same_object_claim_rebinding() {
    let (mut playback, _output, renderer, target) = setup(false);
    assert_eq!(
        playback
            .request_native_audio_editor(Intent::Open {
                target,
                title: mondrian_core::NativeAudioEditorTitle::new("portable actual owner".into())
                    .expect("bounded title"),
            })
            .expect("actual serial Open"),
        Submission::Queued
    );
    wait(&mut playback, |events| {
        events.iter().any(|event| {
            matches!(
                event,
                AudioPlaybackEvent::NativeEditorObserved { outcome: Outcome::Opened { .. }, .. }
            )
        })
    });
    renderer.pending.store(true, Ordering::Release);
    assert!(playback
        .request_native_author_handoff(renderer.request(target, 1, false))
        .expect("same object author rebind"));
    wait(&mut playback, |events| {
        events.iter().any(|event| {
            matches!(
                event,
                AudioPlaybackEvent::NativeAuthorHandoffObserved {
                    status: AudioPcmNativeAuthorHandoffStatus::Acknowledged { .. },
                    ..
                }
            )
        })
    });
    let current = renderer.target.lock().expect("current actual target");
    assert_ne!(target.installed_generation, current.installed_generation);
    assert_eq!(
        playback
            .request_native_audio_editor(Intent::Close { target })
            .expect("retained observed original attachment"),
        Submission::Queued
    );
    wait(&mut playback, |events| {
        events.iter().any(|event| {
            matches!(
                event,
                AudioPlaybackEvent::NativeEditorObserved { outcome: Outcome::Closed { .. }, .. }
            )
        })
    });
    assert_eq!(renderer.closes.load(Ordering::Acquire), 1);
    assert!(playback.native_editor_attachment.is_none());
    assert_eq!(
        playback
            .request_native_audio_editor(Intent::Close { target })
            .expect("no retained attachment remains"),
        Submission::Refused(mondrian_core::NativeAudioEditorControlRefusal::OwnerChanged)
    );
}

#[test]
fn native_author_media_original_queued_close_survives_same_object_plan_claim_replacement() {
    let (mut playback, _output, renderer, target) = setup(true);
    let generation = playback.generation;
    renderer.pending.store(true, Ordering::Release);
    assert!(playback
        .request_native_author_handoff(renderer.request(target, 1, false))
        .expect("handoff queue"));
    let deadline = Instant::now() + Duration::from_secs(2);
    while !renderer.apply_entered.load(Ordering::Acquire) && Instant::now() < deadline {
        thread::yield_now();
    }
    assert!(renderer.apply_entered.load(Ordering::Acquire));
    assert_eq!(
        playback
            .request_native_audio_editor(Intent::Close { target })
            .expect("same attachment Close behind handoff"),
        Submission::Queued
    );
    renderer.apply_release.store(true, Ordering::Release);
    let events = wait(&mut playback, |events| {
        events.iter().any(|event| {
            matches!(
                event,
                AudioPlaybackEvent::NativeEditorObserved { outcome: Outcome::Closed { .. }, .. }
            )
        })
    });
    assert!(events.iter().any(|event| matches!(
        event,
        AudioPlaybackEvent::NativeAuthorHandoffObserved {
            status: AudioPcmNativeAuthorHandoffStatus::Acknowledged { .. },
            ..
        }
    )));
    assert_eq!(renderer.closes.load(Ordering::Acquire), 1);
    assert_eq!(playback.generation, generation);
    assert!(renderer.target.lock().is_some_and(|current| current.binding != target.binding));
    assert_eq!(renderer.enters.load(Ordering::Acquire), 1);
}
