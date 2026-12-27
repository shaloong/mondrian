use super::*;
use mondrian_core::{
    NativeAudioEditorControlIntent as Intent, NativeAudioEditorControlOutcome as Outcome,
    NativeAudioEditorControlRefusal as Refusal, NativeAudioEditorControlSubmission as Submission,
    NativeAudioEditorTarget as Target,
};
use std::sync::atomic::{AtomicUsize, Ordering};

// Explicit portable renderer adapter. Its control evidence tests the actual
// Media queue/claim/hold boundary; it makes no native HWND/SDK/author claim.
struct CleanupRenderer {
    installed: Arc<NativeInstallationProbe>,
    target: Mutex<Option<Target>>,
    cleanup: AtomicBool,
    closes: AtomicUsize,
    renders: AtomicUsize,
    control_threads: Mutex<Vec<thread::ThreadId>>,
    gate_pcm: AtomicBool,
    pcm_entered: AtomicBool,
    entered: AtomicBool,
    release: AtomicBool,
    gated: bool,
    defer_open: AtomicBool,
}
impl CleanupRenderer {
    fn new(gated: bool) -> Arc<Self> {
        Arc::new(Self {
            installed: NativeInstallationProbe::new(false, false),
            target: Mutex::new(None),
            cleanup: AtomicBool::new(false),
            closes: AtomicUsize::new(0),
            renders: AtomicUsize::new(0),
            control_threads: Mutex::new(Vec::new()),
            gate_pcm: AtomicBool::new(false),
            pcm_entered: AtomicBool::new(false),
            entered: AtomicBool::new(false),
            release: AtomicBool::new(false),
            gated,
            defer_open: AtomicBool::new(false),
        })
    }
    fn publish_fixture_address(&self) -> Target {
        let claim = self.installed.verifier().current_claim().expect("actual current Media slot");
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
            installed_generation: claim.generation(),
        };
        *self.target.lock() = Some(target);
        target
    }
}
impl AudioPcmRenderer for CleanupRenderer {
    fn bind_native_child_settlement(
        &self,
        registrar: &mondrian_core::NativeChildSettlementRegistrar,
    ) -> Result<(), mondrian_core::NativeChildSettlementError> {
        self.installed.bind_native_child_settlement(registrar)
    }
    fn validate_native_author_source_closed(
        &self,
        cancellation: &ExecutionCancellationToken,
    ) -> mondrian_core::Result<AudioPcmSourceCloseVerification> {
        // Portable queue model only: it has no author producer. This
        // does not qualify a native GUI/SDK SourceClosed implementation.
        if cancellation.is_canceled() {
            Err(mondrian_core::MondrianError::Cancelled)
        } else {
            Ok(AudioPcmSourceCloseVerification::Closed)
        }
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
    fn render(
        &self,
        request: AudioPcmRenderRequest,
        _cancellation: &ExecutionCancellationToken,
    ) -> mondrian_core::Result<AudioPcmRenderOutcome> {
        if self.gate_pcm.load(Ordering::Acquire)
            && matches!(request.continuity, AudioPcmContinuity::Continue(_))
        {
            self.pcm_entered.store(true, Ordering::Release);
            let deadline = Instant::now() + Duration::from_secs(2);
            while !self.release.load(Ordering::Acquire) && Instant::now() < deadline {
                thread::yield_now();
            }
        }
        if self.cleanup.load(Ordering::Acquire) {
            return Ok(AudioPcmRenderOutcome::DeferredForEditorCleanup(
                self.target.lock().expect("one exact cleanup address"),
            ));
        }
        self.renders.fetch_add(1, Ordering::AcqRel);
        Ok(AudioPcmRenderOutcome::Rendered(AudioBuffer::silent(
            request.sample_rate,
            request.channel_layout,
            request.frame_count,
        )))
    }
    fn begin_native_editor_control(
        &self,
        intent: Intent,
        cancellation: &ExecutionCancellationToken,
    ) -> mondrian_core::Result<Option<Outcome>> {
        if self.defer_open.load(Ordering::Acquire) && matches!(intent, Intent::Open { .. }) {
            self.entered.store(true, Ordering::Release);
            return Ok(None);
        }
        self.control_native_editor(intent, cancellation).map(Some)
    }
    fn poll_native_editor_control(
        &self,
        cancellation: &ExecutionCancellationToken,
    ) -> mondrian_core::Result<Option<Outcome>> {
        if !self.release.load(Ordering::Acquire) {
            return Ok(None);
        }
        assert!(
            cancellation.is_canceled(),
            "reanchor revoked the original request"
        );
        self.closes.fetch_add(1, Ordering::AcqRel);
        Ok(Some(Outcome::Refused(Refusal::Cancelled)))
    }
    fn control_native_editor(
        &self,
        intent: Intent,
        cancellation: &ExecutionCancellationToken,
    ) -> mondrian_core::Result<Outcome> {
        self.entered.store(true, Ordering::Release);
        if self.gated {
            let deadline = Instant::now() + Duration::from_secs(2);
            while !self.release.load(Ordering::Acquire)
                && !cancellation.is_canceled()
                && Instant::now() < deadline
            {
                thread::yield_now();
            }
        }
        if cancellation.is_canceled() {
            return Ok(Outcome::Refused(Refusal::Cancelled));
        }
        if *self.target.lock() != intent.expected_target()
            || self.installed.verifier().current_claim().is_err()
        {
            return Ok(Outcome::Refused(Refusal::OwnerChanged));
        }
        let claim = self
            .installed
            .verifier()
            .current_claim()
            .expect("current registered portable source");
        if intent
            .expected_target()
            .is_none_or(|target| claim.generation() != target.installed_generation)
        {
            return Ok(Outcome::Refused(Refusal::OwnerChanged));
        }
        self.control_threads.lock().push(thread::current().id());
        Ok(match intent {
            Intent::ResolveAndOpen { .. } => Outcome::Refused(Refusal::UnsupportedAdapter),
            Intent::Open { target, .. } => Outcome::Opened { target, width: 320, height: 160 },
            Intent::Close { target } => {
                if self.closes.fetch_add(1, Ordering::AcqRel) == 0 {
                    self.cleanup.store(true, Ordering::Release);
                    Outcome::ClosePending {
                        target,
                        stage: mondrian_core::NativeAudioEditorDetachStage::ClearHostFrame,
                    }
                } else {
                    self.cleanup.store(false, Ordering::Release);
                    Outcome::Closed { target }
                }
            }
        })
    }
}

fn wait_editor(
    playback: &mut AudioPlayback,
    closed: bool,
    mode: AudioPlaybackMode,
) -> Vec<AudioPlaybackEvent> {
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut events = Vec::new();
    while Instant::now() < deadline {
        events.extend(
            playback
                .poll(mode, sample_position(0))
                .expect("actual serial completion")
                .events,
        );
        if events.iter().any(|event| {
            matches!(event, AudioPlaybackEvent::NativeEditorObserved { outcome, .. }
                if matches!(outcome, Outcome::Closed { .. }) == closed)
        }) {
            return events;
        }
        thread::yield_now();
    }
    panic!("same serial editor control did not finish");
}

#[test]
fn native_editor_media_opened_receipt_survives_poll_after_same_source_reanchor() {
    let origin = sample_position(0);
    let (output, _) = fake_output();
    let mut send_completion = None;
    let mut playback = AudioPlayback::with_output_and_spawner(
        test_config(),
        output,
        |queue, completion, terminal| {
            send_completion = Some(completion.clone());
            spawn_render_worker(queue, completion, terminal)
        },
    )
    .unwrap();
    let renderer = CleanupRenderer::new(false);
    playback
        .prepare(
            origin,
            renderer.clone(),
            AudioPcmContinuityModel::GenerationState,
        )
        .unwrap();
    settle_native_installation(&mut playback);
    let target = renderer.publish_fixture_address();
    let intent = Intent::Open {
        target,
        title: mondrian_core::NativeAudioEditorTitle::new("completed open".into()).unwrap(),
    };
    assert_eq!(
        playback.request_native_audio_editor(intent.clone()).unwrap(),
        Submission::Queued
    );
    // Require proof that the original worker had already completed the
    // SDK operation before the same Runtime installed its next claim.
    let deadline = Instant::now() + Duration::from_secs(2);
    let completion = loop {
        let completion = playback
            .completion_rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("editor completion");
        if let RenderCompletion::NativeEditor(editor) = &completion {
            assert!(
                matches!(editor.outcome, Outcome::Opened { target: actual, .. } if actual == target)
            );
            break completion;
        }
    };
    playback.recover_at(origin).unwrap();
    assert_ne!(
        renderer.installed.verifier().current_claim().unwrap().generation(),
        target.installed_generation
    );
    send_completion.unwrap().send(completion).unwrap();

    let poll = playback.poll(AudioPlaybackMode::Idle, origin).unwrap();
    assert!(
        poll.events.iter().any(|event| matches!(
            event,
            AudioPlaybackEvent::NativeEditorObserved {
                intent: actual_intent,
                outcome: Outcome::Opened { target: actual_target, .. },
                ..
            } if *actual_intent == intent && *actual_target == target
        )),
        "the actual attachment must retain an owner after the reanchor"
    );
    assert_eq!(
        playback.native_editor_attachment,
        Some((
            playback.renderer.as_ref().unwrap().materialization_id,
            target
        ))
    );
}

#[test]
fn native_editor_media_pending_open_yields_to_pcm_then_polls_after_reanchor() {
    let origin = sample_position(0);
    let (mut playback, _) = playback_with_buffered_frames(0);
    let renderer = CleanupRenderer::new(false);
    renderer.defer_open.store(true, Ordering::Release);
    playback
        .prepare(
            origin,
            renderer.clone(),
            AudioPcmContinuityModel::GenerationState,
        )
        .unwrap();
    settle_native_installation(&mut playback);
    let target = renderer.publish_fixture_address();
    let intent = Intent::Open {
        target,
        title: mondrian_core::NativeAudioEditorTitle::new("queued deferred view".into()).unwrap(),
    };
    assert_eq!(
        playback.request_native_audio_editor(intent.clone()).unwrap(),
        Submission::Queued
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    while !renderer.entered.load(Ordering::Acquire) {
        assert!(Instant::now() < deadline);
        thread::yield_now();
    }

    let installed = playback.renderer.as_ref().unwrap();
    let request = AudioPcmRenderRequest {
        transport_activity: Some(mondrian_core::TimelineTransportActivity::Playing),
        loop_position: None,
        start_sample: origin.sample(),
        frame_count: playback.config.chunk_frames,
        sample_rate: playback.config.sample_rate,
        channel_layout: playback.config.channel_layout,
        continuity: AudioPcmContinuity::Continue(AudioPcmRenderGeneration::new(
            playback.generation,
        )),
    };
    assert!(playback
        .render_queue
        .push(RenderWork::Pcm(PcmRenderWork {
            generation: playback.generation,
            renderer_id: installed.materialization_id,
            request,
            allow_window_silence: false,
            renderer: Arc::clone(&installed.owner),
            cancellation: playback.generation_cancellation.clone(),
        }))
        .is_ok());
    let completion = playback.completion_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    assert!(matches!(completion, RenderCompletion::Pcm(pcm) if pcm.request == request));
    assert_eq!(renderer.closes.load(Ordering::Acquire), 0);

    playback.recover_at(origin).unwrap();
    renderer.release.store(true, Ordering::Release);
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let poll = playback.poll(AudioPlaybackMode::Idle, origin).unwrap();
        if poll.events.iter().any(|event| matches!(event,
                    AudioPlaybackEvent::NativeEditorObserved { intent: actual, outcome: Outcome::Refused(Refusal::Cancelled), .. }
                        if actual == &intent
                )) {
                    break;
                }
        assert!(
            Instant::now() < deadline,
            "accepted open must settle after reanchor"
        );
        thread::yield_now();
    }
    assert_eq!(renderer.closes.load(Ordering::Acquire), 1);
    assert!(playback.native_editor_attachment.is_none());
}

#[test]
fn native_editor_media_recovery_settles_cancelled_opens_on_same_renderer() {
    let origin = sample_position(0);
    let (mut playback, _) = playback_with_buffered_frames(0);
    let renderer = CleanupRenderer::new(true);
    playback
        .prepare(
            origin,
            renderer.clone(),
            AudioPcmContinuityModel::GenerationState,
        )
        .unwrap();
    settle_native_installation(&mut playback);
    let target = renderer.publish_fixture_address();
    let intents = ["in flight", "queued"].map(|label| Intent::Open {
        target,
        title: mondrian_core::NativeAudioEditorTitle::new(label.into()).unwrap(),
    });
    for intent in &intents {
        assert_eq!(
            playback.request_native_audio_editor(intent.clone()).unwrap(),
            Submission::Queued
        );
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while !renderer.entered.load(Ordering::Acquire) {
        assert!(
            Instant::now() < deadline,
            "first open did not reach the worker"
        );
        thread::yield_now();
    }

    let original = Arc::clone(&playback.renderer.as_ref().unwrap().owner);
    playback.recover_at(origin).unwrap();
    assert!(playback.matches_source(&original));
    assert_ne!(
        renderer.installed.verifier().current_claim().unwrap().generation(),
        target.installed_generation
    );
    // A startup parameter callback can hold PCM after device recovery.
    // Its control lane must still settle the original editor requests
    // even once the wall clock has advanced beyond the hidden queue.
    playback.begin_native_author_hold(target, Some(origin.sample()));
    let beyond_output_capacity = sample_position(
        i64::try_from(output_capacity_frames(playback.config.sample_rate).unwrap()).unwrap() + 1,
    );
    renderer.release.store(true, Ordering::Release);

    let deadline = Instant::now() + Duration::from_secs(2);
    let mut settled = Vec::new();
    while settled.len() < intents.len() && Instant::now() < deadline {
        let poll = playback
            .poll(AudioPlaybackMode::Consume, beyond_output_capacity)
            .expect("PCM catch-up must not prevent control from settling");
        for event in poll.events {
            if let AudioPlaybackEvent::NativeEditorObserved { intent, outcome, .. } = event {
                assert_eq!(outcome, Outcome::Refused(Refusal::Cancelled));
                settled.push(intent);
            }
        }
        thread::yield_now();
    }
    assert_eq!(
        settled, intents,
        "cancelled opens must settle exactly once in order"
    );
    assert!(playback.native_editor_attachment.is_none());
}

#[test]
fn native_editor_media_paused_close_pending_preserves_claim_and_refuses_reprime_until_exact_retry()
{
    let (mut playback, _) = playback_with_buffered_frames(0);
    let renderer = CleanupRenderer::new(false);
    playback
        .prepare(
            sample_position(0),
            renderer.clone(),
            AudioPcmContinuityModel::GenerationState,
        )
        .expect("actual slot");
    settle_native_installation(&mut playback);
    let target = renderer.publish_fixture_address();
    let claim = renderer.installed.verifier().current_claim().expect("actual claim");
    assert_eq!(
        playback
            .request_native_audio_editor(Intent::Close { target })
            .expect("queue close"),
        Submission::Queued
    );
    let events = wait_editor(&mut playback, false, AudioPlaybackMode::Idle);
    assert!(events.iter().any(|event| matches!(event, AudioPlaybackEvent::NativeEditorCleanupRequired { target: actual, .. } if *actual == target)),
            "a paused close failure must hold immediately without waiting for a PCM request");
    assert_eq!(playback.native_editor_cleanup_target(), Some(target));
    assert_eq!(
        playback.snapshot(AudioPlaybackMode::Idle).state,
        AudioPlaybackState::EditorCleanupPending
    );
    assert_eq!(
        renderer
            .installed
            .verifier()
            .current_claim()
            .expect("retained same slot")
            .generation(),
        claim.generation()
    );
    let held = playback.generation;
    assert_eq!(
        playback.reprime(sample_position(100)),
        Err(AudioPlaybackError::NativeEditorCleanupPending)
    );
    assert_eq!(
        playback.generation, held,
        "rejected continuity cannot supersede the only retryable binding"
    );
    assert_eq!(
        playback
            .request_native_audio_editor(Intent::Open {
                target,
                title: mondrian_core::NativeAudioEditorTitle::new("portable source".into())
                    .expect("bounded title")
            })
            .expect("open preflight"),
        Submission::Refused(Refusal::ConfigurationPending)
    );
    assert_eq!(
        playback
            .request_native_audio_editor(Intent::Close { target })
            .expect("same binding retry"),
        Submission::Queued
    );
    wait_editor(&mut playback, true, AudioPlaybackMode::Idle);
    let deadline = Instant::now() + Duration::from_secs(2);
    while playback
        .native_control_output_retirement
        .is_some_and(|retirement| !retirement.acknowledged)
        && Instant::now() < deadline
    {
        playback
            .poll(AudioPlaybackMode::Idle, sample_position(0))
            .expect("exact output retirement");
        thread::yield_now();
    }
    assert!(!playback
        .finalize_native_control_anchor(held - 1, sample_position(0))
        .expect("wrong generation"));
    assert!(playback
        .finalize_native_control_anchor(held, sample_position(0))
        .expect("same acknowledged output anchor"));
    assert_eq!(
        playback.snapshot(AudioPlaybackMode::Idle).state,
        AudioPlaybackState::EditorCleanupCompletePaused
    );
    assert_eq!(
        renderer.closes.load(Ordering::Acquire),
        2,
        "one failed frame clear plus one actual retry"
    );
    assert_eq!(
        renderer.renders.load(Ordering::Acquire),
        0,
        "paused control never fabricates PCM"
    );
    assert!(renderer.control_threads.lock().iter().all(|id| *id != thread::current().id()));
    playback
        .reprime(sample_position(0))
        .expect("only explicit fresh continuity releases completed cleanup");
    settle_native_installation(&mut playback);
    assert!(playback.native_editor_cleanup_target().is_none());
    assert_ne!(
        renderer
            .installed
            .verifier()
            .current_claim()
            .expect("fresh actual slot generation")
            .generation(),
        claim.generation()
    );
}

#[test]
fn source_close_accepts_only_its_suspend_after_completed_editor_cleanup() {
    let (mut playback, _) = playback_with_buffered_frames(0);
    let renderer = CleanupRenderer::new(false);
    let erased: Arc<dyn AudioPcmRenderer> = renderer.clone();
    playback
        .prepare(
            sample_position(0),
            erased.clone(),
            AudioPcmContinuityModel::GenerationState,
        )
        .unwrap();
    settle_native_installation(&mut playback);
    let target = renderer.publish_fixture_address();
    playback.request_native_audio_editor(Intent::Close { target }).unwrap();
    wait_editor(&mut playback, false, AudioPlaybackMode::Idle);
    let held = playback.generation;
    assert!(matches!(
        playback.request_source_close(&erased, sample_position(0)),
        Err(AudioPlaybackError::SourceClosePending)
    ));
    assert_eq!(
        playback.generation, held,
        "unfinished cleanup refuses before Suspend"
    );
    playback.request_native_audio_editor(Intent::Close { target }).unwrap();
    wait_editor(&mut playback, true, AudioPlaybackMode::Idle);
    let deadline = Instant::now() + Duration::from_secs(2);
    while playback
        .native_control_output_retirement
        .is_some_and(|retirement| !retirement.acknowledged)
    {
        assert!(Instant::now() < deadline);
        playback.poll(AudioPlaybackMode::Idle, sample_position(0)).unwrap();
        thread::yield_now();
    }
    assert!(playback.finalize_native_control_anchor(held, sample_position(0)).unwrap());
    assert_eq!(
        playback.native_control_hold,
        Some(NativeControlHold::EditorCleanupCompletePaused(target))
    );
    assert!(playback.native_control_output_retirement.is_none());
    let ticket = playback.request_source_close(&erased, sample_position(0)).unwrap();
    let own_retirement = playback
        .native_control_output_retirement
        .expect("this Suspend's new output obligation");
    assert_eq!(own_retirement.generation, playback.generation);
    assert_eq!(own_retirement.token, playback.quiescence_token);
    let deadline = Instant::now() + Duration::from_secs(2);
    while matches!(
        playback.source_close_status(&ticket).unwrap(),
        AudioPcmSourceCloseStatus::Pending
    ) {
        assert!(Instant::now() < deadline);
        playback.poll(AudioPlaybackMode::Idle, sample_position(0)).unwrap();
        thread::yield_now();
    }
    assert!(matches!(
        playback.source_close_status(&ticket).unwrap(),
        AudioPcmSourceCloseStatus::Closed
    ));
    assert_eq!(
        playback.native_control_hold,
        Some(NativeControlHold::EditorCleanupCompletePaused(target)),
        "no completed record was cleared for eligibility"
    );
    let mut foreign_retirement = playback.native_control_output_retirement.unwrap();
    foreign_retirement.generation -= 1;
    playback.native_control_output_retirement = Some(foreign_retirement);
    assert_eq!(
        playback.finish_source_close(&ticket, sample_position(0)),
        Err(AudioPlaybackError::SourceClosePending)
    );
    playback.native_control_output_retirement = Some(own_retirement);
    let current_token = playback.quiescence_token.take();
    assert!(
        current_token.is_some(),
        "actual software output issued a token"
    );
    assert_eq!(
        playback.finish_source_close(&ticket, sample_position(0)),
        Err(AudioPlaybackError::SourceClosePending),
        "a foreign token cannot reuse this close epoch"
    );
    playback.quiescence_token = current_token;
    playback.native_control_output_retirement = Some(own_retirement);
    playback.finish_source_close(&ticket, sample_position(0)).unwrap();
    assert!(playback.native_control_hold.is_none());
    assert!(playback.native_control_output_retirement.is_none());
    assert!(matches!(
        renderer.installed.verifier().current_claim(),
        Err(AudioOwnerInstallationError::NotInstalled)
    ));
    assert_eq!(renderer.closes.load(Ordering::Acquire), 2);
    assert_eq!(renderer.renders.load(Ordering::Acquire), 0);
    drop((erased, renderer));
    assert!(playback.shutdown_and_wait().all_workers_terminated());
}

#[test]
fn native_editor_media_cleanup_holds_normal_pcm_without_fault_substitution_or_new_owner() {
    let (mut playback, _) = playback_with_buffered_frames(0);
    let renderer = CleanupRenderer::new(false);
    playback
        .prepare(
            sample_position(0),
            renderer.clone(),
            AudioPcmContinuityModel::GenerationState,
        )
        .expect("actual slot");
    settle_native_installation(&mut playback);
    let target = renderer.publish_fixture_address();
    poll_until_settled(&mut playback, sample_position(0));
    let positive = renderer.renders.load(Ordering::Acquire);
    assert!(
        positive > 0,
        "actual ordinary PCM must run before testing cleanup hold"
    );
    assert_eq!(
        playback
            .request_native_audio_editor(Intent::Close { target })
            .expect("source close"),
        Submission::Queued
    );
    wait_editor(&mut playback, false, AudioPlaybackMode::Consume);
    let after_hold = renderer.renders.load(Ordering::Acquire);
    for _ in 0..8 {
        playback
            .poll(AudioPlaybackMode::Consume, sample_position(0))
            .expect("normal parent must retain rather than Process/retire");
    }
    assert_eq!(
        renderer.renders.load(Ordering::Acquire),
        after_hold,
        "control hold admits no new normal PCM"
    );
    assert_eq!(
        playback.snapshot(AudioPlaybackMode::Consume).render_substitution_count,
        0
    );
    assert_eq!(
        playback.snapshot(AudioPlaybackMode::Consume).render_generation_recovery_count,
        0
    );
    assert!(playback.renderer.as_ref().is_some_and(|actual| Arc::ptr_eq(
        &actual.owner,
        &(renderer.clone() as Arc<dyn AudioPcmRenderer>)
    )));
    assert_eq!(
        renderer.installed.calls.lock().len(),
        1,
        "hold must not bind a different native owner"
    );
}

#[test]
fn native_editor_media_reserved_control_slots_survive_saturated_pcm_fifo() {
    let (mut playback, _) = playback_with_buffered_frames(0);
    playback.config.high_watermark_frames += playback.config.chunk_frames;
    let renderer = CleanupRenderer::new(false);
    playback
        .prepare(
            sample_position(0),
            renderer.clone(),
            AudioPcmContinuityModel::GenerationState,
        )
        .expect("actual installed source");
    settle_native_installation(&mut playback);
    let target = renderer.publish_fixture_address();
    renderer.gate_pcm.store(true, Ordering::Release);
    let deadline = Instant::now() + Duration::from_secs(2);
    while !renderer.pcm_entered.load(Ordering::Acquire) && Instant::now() < deadline {
        playback
            .poll(AudioPlaybackMode::Consume, sample_position(0))
            .expect("actual saturated PCM admission");
        thread::yield_now();
    }
    assert!(renderer.pcm_entered.load(Ordering::Acquire));
    assert_eq!(playback.in_flight, playback.config.max_in_flight);
    let first = playback
        .request_native_audio_editor(Intent::Close { target })
        .expect("first exact serial close");
    let second = playback
        .request_native_audio_editor(Intent::Close { target })
        .expect("one exact serial retry");
    let excess = playback
        .request_native_audio_editor(Intent::Close { target })
        .expect("bounded excess submission");
    renderer.release.store(true, Ordering::Release);
    assert_eq!(
        [first, second],
        [Submission::Queued; 2],
        "PCM admission cannot consume both reserved native control slots"
    );
    assert_eq!(
        excess,
        Submission::Refused(Refusal::WorkerUnavailable),
        "native controls retain an independent finite queue bound"
    );
    wait_editor(&mut playback, true, AudioPlaybackMode::Consume);
    assert_eq!(renderer.closes.load(Ordering::Acquire), 2);
    assert_eq!(playback.render_substitution_count, 0);
}

#[test]
fn native_editor_media_pcm_hold_retains_active_and_queued_same_owner_close() {
    let (mut playback, _) = playback_with_buffered_frames(0);
    let renderer = CleanupRenderer::new(true);
    playback
        .prepare(
            sample_position(0),
            renderer.clone(),
            AudioPcmContinuityModel::GenerationState,
        )
        .expect("actual installed source");
    settle_native_installation(&mut playback);
    let target = renderer.publish_fixture_address();
    let original = renderer.installed.verifier().current_claim().expect("actual source claim");
    let original_generation = playback.generation;
    // The actual renderer reports cleanup on an ordinary PCM request.
    // Both controls run on the SAME serial worker after that PCM call.
    renderer.cleanup.store(true, Ordering::Release);
    playback
        .poll(AudioPlaybackMode::Consume, sample_position(0))
        .expect("ordinary PCM scheduling before any parent hold");
    assert!(
        playback.in_flight > 0,
        "real PCM must be queued before native control"
    );
    for _ in 0..2 {
        assert_eq!(
            playback
                .request_native_audio_editor(Intent::Close { target })
                .expect("actual control queue"),
            Submission::Queued
        );
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while !renderer.entered.load(Ordering::Acquire) && Instant::now() < deadline {
        thread::yield_now();
    }
    assert!(
        renderer.entered.load(Ordering::Acquire),
        "serial worker must enter Close AFTER producing the real PCM completion"
    );
    let mut events = Vec::new();
    while playback.native_editor_cleanup_target() != Some(target) && Instant::now() < deadline {
        events.extend(
            playback
                .poll(AudioPlaybackMode::Consume, sample_position(0))
                .expect("same-owner PCM-origin hold")
                .events,
        );
        thread::yield_now();
    }
    assert_eq!(playback.native_editor_cleanup_target(), Some(target));
    assert!(
        playback.generation > original_generation,
        "PCM scheduling generation really rotated"
    );
    assert_eq!(
        renderer
            .installed
            .verifier()
            .current_claim()
            .expect("same actual source")
            .generation(),
        original.generation(),
        "control hold must retain actual installed owner"
    );
    renderer.release.store(true, Ordering::Release);
    let deadline = Instant::now() + Duration::from_secs(2);
    while !events.iter().any(|event| {
        matches!(event,
                AudioPlaybackEvent::NativeEditorObserved{outcome:Outcome::Closed{target:actual},..}
                    if *actual==target)
    }) && Instant::now() < deadline
    {
        events.extend(
            playback
                .poll(AudioPlaybackMode::Consume, sample_position(0))
                .expect("close completion after the PCM hold")
                .events,
        );
        thread::yield_now();
    }
    assert!(
        events.iter().any(|event| matches!(event,
                AudioPlaybackEvent::NativeEditorObserved{outcome:Outcome::Closed{target:actual},..}
                    if *actual==target)),
        "same-owner PCM hold must not cancel the active or queued native Close"
    );
    assert_eq!(
        renderer.closes.load(Ordering::Acquire),
        2,
        "one failed clear followed by the one exact queued retry must both reach the same object"
    );
    assert_eq!(
        renderer.installed.calls.lock().len(),
        1,
        "hold must not issue another binding"
    );
    assert_eq!(
        playback.snapshot(AudioPlaybackMode::Consume).render_substitution_count,
        0
    );
    assert_eq!(
        playback.snapshot(AudioPlaybackMode::Consume).render_generation_recovery_count,
        0
    );
    assert_eq!(
        renderer.renders.load(Ordering::Acquire),
        0,
        "cleanup never fabricates an accepted PCM or advances the renderer"
    );
}

#[test]
fn native_editor_media_superseded_actual_slot_discards_late_control_without_publishing_success() {
    let (mut playback, _) = playback_with_buffered_frames(0);
    let renderer = CleanupRenderer::new(true);
    playback
        .prepare(
            sample_position(0),
            renderer.clone(),
            AudioPcmContinuityModel::GenerationState,
        )
        .expect("old actual slot");
    settle_native_installation(&mut playback);
    let target = renderer.publish_fixture_address();
    assert_eq!(
        playback
            .request_native_audio_editor(Intent::Close { target })
            .expect("old queued native work"),
        Submission::Queued
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    while !renderer.entered.load(Ordering::Acquire) && Instant::now() < deadline {
        thread::yield_now();
    }
    assert!(
        renderer.entered.load(Ordering::Acquire),
        "real serial worker must enter the source before replacement"
    );
    let replacement = NativeInstallationProbe::new(false, false);
    playback
        .prepare(
            sample_position(0),
            replacement,
            AudioPcmContinuityModel::GenerationState,
        )
        .expect("actual current slot swap");
    renderer.release.store(true, Ordering::Release);
    let events = settle_native_installation(&mut playback);
    assert!(events
        .iter()
        .all(|event| !matches!(event, AudioPlaybackEvent::NativeEditorObserved { .. })));
    assert!(playback.native_editor_cleanup_target().is_none());
    assert_eq!(
        renderer.closes.load(Ordering::Acquire),
        0,
        "canceled stale source must not call a native cleanup"
    );
    assert!(playback.stale_completion_count > 0);
    assert_eq!(
        playback
            .request_native_audio_editor(Intent::Close { target })
            .expect("old target metadata"),
        Submission::Refused(Refusal::OwnerChanged)
    );
}
