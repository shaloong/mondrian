use super::*;

struct GatedInstalledRenderer {
    installed: Arc<NativeInstallationProbe>,
    pcm: GateRenderer,
    gate_entry: bool,
}

impl AudioPcmRenderer for GatedInstalledRenderer {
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
    fn render(
        &self,
        request: AudioPcmRenderRequest,
        cancellation: &ExecutionCancellationToken,
    ) -> mondrian_core::Result<AudioPcmRenderOutcome> {
        if !self.gate_entry && matches!(request.continuity, AudioPcmContinuity::Enter(_)) {
            return Ok(AudioPcmRenderOutcome::Rendered(AudioBuffer::silent(
                request.sample_rate,
                request.channel_layout,
                request.frame_count,
            )));
        }
        self.pcm.render(request, cancellation)
    }
}

#[test]
fn origin_refusal_preserves_installed_claim_pending_pcm_and_output() {
    let (output, state) = fake_output();
    let mut playback = AudioPlayback::with_output(test_config(), output).unwrap();
    playback.config.high_watermark_frames += playback.config.chunk_frames;
    let installed = NativeInstallationProbe::new(false, false);
    let entered = Arc::new(AtomicBool::new(false));
    let released = Arc::new(AtomicBool::new(false));
    let canceled = Arc::new(AtomicBool::new(false));
    // Release precedes Playback destruction even when an assertion fails.
    let release = NativeHoldRelease(Arc::clone(&released));
    playback
        .prepare(
            sample_position(0),
            Arc::new(GatedInstalledRenderer {
                gate_entry: false,
                installed: Arc::clone(&installed),
                pcm: GateRenderer {
                    entered: Arc::clone(&entered),
                    released,
                    canceled: Arc::clone(&canceled),
                },
            }),
            AudioPcmContinuityModel::GenerationStateFromOrigin(sample_position(0)),
        )
        .unwrap();
    settle_native_installation(&mut playback);
    let deadline = Instant::now() + Duration::from_secs(2);
    while !entered.load(Ordering::Acquire) && Instant::now() < deadline {
        playback.poll(AudioPlaybackMode::Preroll, sample_position(0)).unwrap();
        thread::yield_now();
    }
    assert!(entered.load(Ordering::Acquire));
    {
        let mut output = state.lock();
        output.queued_frames = 11;
        let snapshot = output.snapshot.as_mut().unwrap();
        snapshot.active = true;
        snapshot.buffered_frames = 11;
    }
    let claim = installed.verifier().current_claim().unwrap();
    let generation = playback.generation;
    let renderer = playback.renderer.as_ref().unwrap().materialization_id;
    let pending = playback.render_queue.state.lock().pending.len();
    assert_eq!(pending, 2, "actual serial PCM admissions remain queued");
    let before = playback.snapshot(AudioPlaybackMode::Preroll);
    let quiescence = state.lock().quiescence_revision;
    let candidate = NativeInstallationProbe::new(false, false);
    let refused = AudioPlaybackError::FreshEntryOriginMismatch {
        required: sample_position(0),
        actual: sample_position(10),
    };
    assert_eq!(
        playback.prepare(
            sample_position(10),
            candidate.clone(),
            AudioPcmContinuityModel::GenerationStateFromOrigin(sample_position(0)),
        ),
        Err(refused)
    );
    assert!(
        candidate.verifier.lock().is_none(),
        "refused before foreign registration"
    );
    assert_eq!(playback.reprime(sample_position(10)), Err(refused));
    // This is the actual Fresh helper used by automatic recovery. It
    // retires only the passed clone, never the still-installed owner.
    assert_eq!(
        playback.reprime_prevalidated(
            sample_position(10),
            true,
            playback.renderer.clone(),
            PcmRetirementPolicy::FreshContinuity,
        ),
        Err(refused)
    );
    assert_eq!(playback.snapshot(AudioPlaybackMode::Preroll), before);
    assert_eq!(playback.generation, generation);
    assert_eq!(
        playback.renderer.as_ref().unwrap().materialization_id,
        renderer
    );
    assert_eq!(playback.render_queue.state.lock().pending.len(), pending);
    assert_eq!(state.lock().quiescence_revision, quiescence);
    assert!(installed.verifier().validate(&claim).is_ok());
    assert!(!playback.generation_cancellation.is_canceled());
    assert!(!playback.native_control_cancellation.is_canceled());
    assert!(!canceled.load(Ordering::Acquire));
    release.0.store(true, Ordering::Release);
    assert!(playback.shutdown_and_wait().all_workers_terminated());
}

#[test]
fn origin_allows_contiguous_windows_and_unconstrained_nonzero_replacement() {
    let (output, _) = fake_output();
    let mut playback = AudioPlayback::with_output(test_config(), output).unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    playback
        .prepare(
            sample_position(0),
            Arc::new(RecordingRenderer {
                requests: Arc::clone(&requests),
                wrong_frame_count: false,
            }),
            AudioPcmContinuityModel::GenerationStateFromOrigin(sample_position(0)),
        )
        .unwrap();
    poll_until_settled(&mut playback, sample_position(0));
    let generation = AudioPcmRenderGeneration::new(playback.generation);
    assert_eq!(
        requests
            .lock()
            .iter()
            .map(|request| (request.start_sample, request.continuity))
            .collect::<Vec<_>>(),
        vec![
            (0, AudioPcmContinuity::Enter(generation)),
            (10, AudioPcmContinuity::Continue(generation)),
            (20, AudioPcmContinuity::Continue(generation)),
        ]
    );
    playback.validate_anchor(sample_position(40)).unwrap();
    playback.clear_source(sample_position(40)).unwrap();
    assert!(
        playback.renderer.is_none(),
        "clear must not enforce retired source origin"
    );
    playback
        .prepare(
            sample_position(0),
            Arc::new(RecordingRenderer { requests, wrong_frame_count: false }),
            AudioPcmContinuityModel::GenerationStateFromOrigin(sample_position(0)),
        )
        .unwrap();
    playback
        .prepare(
            sample_position(50),
            Arc::new(RecordingRenderer {
                requests: Arc::new(Mutex::new(Vec::new())),
                wrong_frame_count: false,
            }),
            AudioPcmContinuityModel::GenerationState,
        )
        .unwrap();
    assert_eq!(playback.next_start_sample, 50);
    assert_eq!(
        playback.renderer.as_ref().unwrap().continuity_model,
        AudioPcmContinuityModel::GenerationState
    );
    let generic_requests = Arc::new(Mutex::new(Vec::new()));
    let generic_renderer: Arc<dyn AudioPcmRenderer> = Arc::new(RecordingRenderer {
        requests: Arc::clone(&generic_requests),
        wrong_frame_count: false,
    });
    playback
        .prepare(
            sample_position(70),
            Arc::clone(&generic_renderer),
            AudioPcmContinuityModel::GenerationStateFromOrigin(sample_position(70)),
        )
        .unwrap();
    assert_eq!(
        playback.next_start_sample, 70,
        "Media enforces the supplied generic origin"
    );
    let generic_before = playback.snapshot(AudioPlaybackMode::Preroll);
    let generic_generation = playback.generation;
    assert_eq!(
        playback.prepare(
            sample_position(80),
            generic_renderer,
            AudioPcmContinuityModel::GenerationStateFromOrigin(sample_position(70)),
        ),
        Err(AudioPlaybackError::FreshEntryOriginMismatch {
            required: sample_position(70),
            actual: sample_position(80),
        })
    );
    assert_eq!(
        playback.snapshot(AudioPlaybackMode::Preroll),
        generic_before
    );
    assert_eq!(playback.generation, generic_generation);
    poll_until_settled(&mut playback, sample_position(70));
    let generation = AudioPcmRenderGeneration::new(generic_generation);
    assert_eq!(
        generic_requests
            .lock()
            .iter()
            .map(|request| (request.start_sample, request.continuity))
            .collect::<Vec<_>>(),
        vec![
            (70, AudioPcmContinuity::Enter(generation)),
            (80, AudioPcmContinuity::Continue(generation)),
            (90, AudioPcmContinuity::Continue(generation)),
        ]
    );
    assert!(playback.shutdown_and_wait().all_workers_terminated());
}

#[test]
fn origin_preserves_hold_intent_and_rejects_only_the_actual_fresh_finish() {
    let (output, state) = fake_output();
    let mut playback = AudioPlayback::with_output(test_config(), output).unwrap();
    let installed = NativeInstallationProbe::new(false, false);
    playback
        .prepare(
            sample_position(0),
            installed.clone(),
            AudioPcmContinuityModel::GenerationStateFromOrigin(sample_position(0)),
        )
        .unwrap();
    settle_native_installation(&mut playback);
    let claim = installed.verifier().current_claim().unwrap();
    for (policy, sample) in [
        (PcmRetirementPolicy::BeginNativeHold, 10),
        (PcmRetirementPolicy::PreserveNativeHold, 20),
    ] {
        playback
            .reprime_prevalidated(
                sample_position(sample),
                false,
                playback.renderer.clone(),
                policy,
            )
            .unwrap();
        assert!(installed.verifier().validate(&claim).is_ok());
    }
    let root_plan = mondrian_core::AudioPreparedPlanId::new();
    let root_session = mondrian_core::AudioRenderSessionId::new();
    let target = mondrian_core::NativeAudioEditorTarget {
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
    let hold = NativeControlHold::AuthorStateEntry {
        target,
        phase: state_entry::AuthorStateEntryPhase::InstalledReady { anchor: sample_position(0) },
    };
    playback.native_control_hold = Some(hold);
    let generation = playback.generation;
    playback.reprime(sample_position(30)).unwrap();
    assert_eq!(
        playback.next_start_sample, 30,
        "metadata reanchor is not Enter"
    );
    assert_eq!(playback.generation_render_anchor, Some(sample_position(30)));
    // Same Arc/model delegates to the same metadata-only hold path.
    playback
        .prepare(
            sample_position(40),
            installed.clone(),
            AudioPcmContinuityModel::GenerationStateFromOrigin(sample_position(0)),
        )
        .unwrap();
    assert_eq!(playback.next_start_sample, 40);
    let before = playback.snapshot(AudioPlaybackMode::Idle);
    let quiescence = state.lock().quiescence_revision;
    assert_eq!(
        playback.finish_native_author_state_entry(target, sample_position(40)),
        Err(AudioPlaybackError::FreshEntryOriginMismatch {
            required: sample_position(0),
            actual: sample_position(40),
        })
    );
    assert_eq!(playback.snapshot(AudioPlaybackMode::Idle), before);
    assert_eq!(playback.native_control_hold, Some(hold));
    assert_eq!(playback.generation, generation);
    assert_eq!(state.lock().quiescence_revision, quiescence);
    assert!(installed.verifier().validate(&claim).is_ok());
    assert!(playback.finish_native_author_state_entry(target, sample_position(0)).unwrap());
    assert!(playback.native_control_hold.is_none());
    assert!(playback.shutdown_and_wait().all_workers_terminated());
}

#[test]
fn mandatory_retirement_at_non_origin_quiesces_failure_and_idle() {
    let mismatch = AudioPlaybackError::FreshEntryOriginMismatch {
        required: sample_position(0),
        actual: sample_position(5),
    };
    // Row 1: a real worker failure must retire poisoned execution even
    // when a new Fresh Enter at the current authority is inadmissible.
    {
        let (output, state) = fake_output();
        let mut playback = AudioPlayback::with_output(test_config(), output).unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        playback
            .prepare(
                sample_position(0),
                Arc::new(AlwaysFailStatefulRenderer { requests: Arc::clone(&requests) }),
                AudioPcmContinuityModel::GenerationStateFromOrigin(sample_position(0)),
            )
            .unwrap();
        // Consume Opened at its legal origin, independently of failure.
        playback.poll(AudioPlaybackMode::Idle, sample_position(0)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        playback.poll(AudioPlaybackMode::Preroll, sample_position(0)).unwrap();
        let old_generation = playback.generation;
        let old_cancellation = playback.generation_cancellation.clone();
        let quiescence = state.lock().quiescence_revision;
        {
            let mut output = state.lock();
            output.queued_frames = 11;
            let snapshot = output.snapshot.as_mut().unwrap();
            snapshot.active = true;
            snapshot.buffered_frames = 11;
        }
        let mut origin_refusal = None;
        while Instant::now() < deadline {
            match playback.poll(AudioPlaybackMode::Consume, sample_position(5)) {
                Err(error) => {
                    assert_eq!(
                        error, mismatch,
                        "no unrelated poll error may satisfy this control"
                    );
                    origin_refusal = Some(error);
                    break;
                }
                Ok(_)
                    if old_cancellation.is_canceled() || playback.generation != old_generation =>
                {
                    break
                }
                Ok(_) => thread::yield_now(),
            }
        }
        assert!(
            playback.render_generation_recovery_count > 0,
            "actual failed completion was consumed"
        );
        assert!(
            old_cancellation.is_canceled() || playback.generation != old_generation,
            "mandatory failure retirement cannot be skipped by {origin_refusal:?}"
        );
        assert!(!state.lock().snapshot.unwrap().active);
        assert!(state.lock().quiescence_revision > quiescence);
        // Fake output acknowledges its deactivation token immediately.
        assert_eq!(state.lock().queued_frames, 0);
        while Instant::now() < deadline {
            if let Err(error) = playback.poll(AudioPlaybackMode::Idle, sample_position(5)) {
                assert_eq!(error, mismatch);
            }
            assert!(!state.lock().snapshot.unwrap().active);
            assert_eq!(state.lock().queued_frames, 0);
            if playback.in_flight == 0 && !playback.pcm_journal.old_work_unsettled() {
                break;
            }
            thread::yield_now();
        }
        assert_eq!(playback.in_flight, 0);
        assert!(!playback.pcm_journal.old_work_unsettled());
        let enters = requests
            .lock()
            .iter()
            .filter(|request| matches!(request.continuity, AudioPcmContinuity::Enter(_)))
            .copied()
            .collect::<Vec<_>>();
        assert_eq!(
            enters.len(),
            1,
            "neither Enter5 nor a hidden replay of Enter0 is legal"
        );
        assert_eq!(enters[0].start_sample, 0);
        assert_eq!(enters[0].continuity.generation().get(), old_generation);
        assert_eq!(playback.render_substitution_count, 0);
        assert!(playback.shutdown_and_wait().all_workers_terminated());
    }

    // Row 2: Idle must quiesce an active output before a running old
    // render returns successful PCM. No candidate source is introduced.
    {
        let (output, state) = fake_output();
        let mut playback = AudioPlayback::with_output(test_config(), output).unwrap();
        let installed = NativeInstallationProbe::new(false, false);
        let entered = Arc::new(AtomicBool::new(false));
        let released = Arc::new(AtomicBool::new(false));
        let canceled = Arc::new(AtomicBool::new(false));
        // Reverse local drop order releases the worker even on RED panic.
        let release = NativeHoldRelease(Arc::clone(&released));
        playback
            .prepare(
                sample_position(0),
                Arc::new(GatedInstalledRenderer {
                    gate_entry: true,
                    installed: Arc::clone(&installed),
                    pcm: GateRenderer {
                        entered: Arc::clone(&entered),
                        released,
                        canceled: Arc::clone(&canceled),
                    },
                }),
                AudioPcmContinuityModel::GenerationStateFromOrigin(sample_position(0)),
            )
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            playback.poll(AudioPlaybackMode::Idle, sample_position(0)).unwrap();
            if playback.native_owner_binding_status().is_some() {
                break;
            }
            thread::yield_now();
        }
        assert!(playback.native_owner_binding_status().is_some());
        let claim = installed.verifier().current_claim().unwrap();
        assert!(installed.verifier().validate(&claim).is_ok());
        let bindings = installed.calls.lock().len();
        playback.poll(AudioPlaybackMode::Preroll, sample_position(0)).unwrap();
        while !entered.load(Ordering::Acquire) && Instant::now() < deadline {
            thread::yield_now();
        }
        assert!(entered.load(Ordering::Acquire), "actual old PCM is running");
        let old_generation = playback.generation;
        let old_cancellation = playback.generation_cancellation.clone();
        let stale_before = playback.stale_completion_count;
        let quiescence = state.lock().quiescence_revision;
        {
            let mut output = state.lock();
            output.queued_frames = 11;
            let snapshot = output.snapshot.as_mut().unwrap();
            snapshot.active = true;
            snapshot.buffered_frames = 11;
        }
        let idle = playback.poll(AudioPlaybackMode::Idle, sample_position(5));
        if let Err(error) = idle {
            assert_eq!(error, mismatch);
        }
        assert!(
            old_cancellation.is_canceled() || playback.generation != old_generation,
            "Idle must retire old work even if a new Enter5 is refused"
        );
        assert!(!state.lock().snapshot.unwrap().active);
        assert!(state.lock().quiescence_revision > quiescence);
        assert_eq!(state.lock().queued_frames, 0);
        // GateRenderer observes cancellation and still returns success:
        // this is a real late rendered buffer, never an injected packet.
        while Instant::now() < deadline {
            if let Err(error) = playback.poll(AudioPlaybackMode::Idle, sample_position(5)) {
                assert_eq!(error, mismatch);
            }
            assert!(!state.lock().snapshot.unwrap().active);
            assert_eq!(state.lock().queued_frames, 0, "retired PCM cannot enqueue");
            if canceled.load(Ordering::Acquire) && playback.stale_completion_count > stale_before {
                break;
            }
            thread::yield_now();
        }
        assert!(canceled.load(Ordering::Acquire));
        assert!(playback.stale_completion_count > stale_before);
        assert_eq!(
            installed.calls.lock().len(),
            bindings,
            "no duplicate native binding"
        );
        release.0.store(true, Ordering::Release);
        assert!(playback.shutdown_and_wait().all_workers_terminated());
    }
}
