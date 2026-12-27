//! Real owned mode7 through the original App/Media producer and retirement queue.
//! Finite software-output/PDC qualification; no physical device or realtime clock claim.
use super::*;
use mondrian_media::{
    AudioPcmNativeOwnerBindingStatus, AudioPcmNativeReprepareStatus, AudioPlaybackEvent,
};

const RESTART: Scenario = Scenario {
    mode: 7,
    chunk: 4,
    watermark: 8,
    capture_windows: 8,
    capture_clears: 8,
    output_capacity: 16,
    lookahead: 3,
};

fn restart_sample(mode: u8, frame: usize) -> [f32; 2] {
    let [left, right] = input_sample(frame);
    match mode {
        17 | 19 | 22 => [left + 1.5 * ((left + right) * 0.5), right],
        0 | 20 | 21 | 37 | 41 | 43 => [2.5 * left, 2.5 * right],
        38 | 42 => [3.5 * left, 3.5 * right],
        32 => [left - right; 2],
        35 => [right, left],
        _ => [left, right],
    }
}

fn assert_restart_windows(output: &CaptureState, first: usize, anchor: i64, mode: u8) {
    let windows = &output.windows[first..first + 2];
    assert_eq!(windows[0].clear_serial, windows[1].clear_serial);
    for (block, window) in windows.iter().enumerate() {
        assert_eq!(window.samples.len(), 8);
        for (offset, pair) in window.samples.chunks_exact(2).enumerate() {
            let absolute = usize::try_from(anchor).unwrap() + block * 4 + offset;
            assert!(absolute < SOURCE_FRAMES, "finite real WAV coverage");
            let expected = restart_sample(mode, absolute);
            for channel in 0..2 {
                assert!(
                    (pair[channel] - expected[channel]).abs() <= 1e-6,
                    "PDC public{absolute} channel{channel}: {} != {}",
                    pair[channel],
                    expected[channel]
                );
            }
        }
    }
}

#[test]
#[ignore = "current normal Product and owned CLAP sidechain mode7; actual App/Media queues and software output, no physical DAC"]
fn native_clap_restart_installs_same_source_and_enters_fresh_pdc_pcm() {
    run_native_restart_control(&[], 7);
}

#[test]
#[ignore = "current normal Product and CLAP mode19; actual App/Media width migration"]
fn native_clap_input_width_installs_same_source_and_fresh_stereo_pcm() {
    run_native_restart_control(&[], 19);
}
#[test]
#[ignore = "current normal Product and CLAP mode20; actual App/Media reverse width migration"]
fn native_clap_input_width_installs_same_source_and_fresh_mono_pcm() {
    run_native_restart_control(&[], 20);
}
#[test]
#[ignore = "current normal Product and CLAP mode19; public seeks before output quiescence"]
fn native_clap_input_width_seek_before_quiescence_preserves_latest_fresh_target() {
    run_native_restart_control(&[0, 1, 2], 19);
}
#[test]
#[ignore = "current normal Product and CLAP mode20; reverse width with public seeks"]
fn native_clap_reverse_input_width_seek_preserves_latest_fresh_target() {
    run_native_restart_control(&[0, 1, 2], 20);
}

pub(super) fn run_native_restart_control(seek_frames: &[i64], mode: u8) {
    // Each explicit seek can clear immediately and again at its real output ack.
    // These extra bounded records are observations, never more FIFO or PCM.
    let scenario = Scenario {
        mode,
        capture_clears: RESTART
            .capture_clears
            .checked_add(seek_frames.len().checked_mul(2).unwrap())
            .unwrap(),
        ..RESTART
    };
    let next_mode = match mode {
        19 => 0,
        20 => 17,
        _ => 7,
    };
    let next_lookahead = if mode == 7 { 7 } else { 3 };
    let mut configuration = vec![mode];
    configuration.extend_from_slice(&0.5_f32.to_le_bytes());
    if mode == 7 {
        configuration.push(0);
    }
    let (_directory, mut state, output, _) =
        native_fader_fixture_with_configuration(scenario, Some(configuration));
    let target = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if !seek_frames.is_empty() {
            assert_eq!(
                state.active_sequence().unwrap().settings.frame_rate,
                Rational::FPS_25
            );
        }
        // The actual WAV fixture is 48kHz at 25fps: an independent exact target.
        let expected_seek_anchor =
            seek_frames.last().map(|frame| frame.checked_mul(1_920).unwrap());
        let document = state.authoring.as_ref().unwrap().document().clone();
        let author_generation = state.project_author_generation();
        let history = state.authoring_history().unwrap().diagnostics();
        let deadline = Instant::now() + Duration::from_secs(30);
        // The functional software driver has an explicit observation clock.
        // Resource waits retain that instant; only an actual FIFO consumption
        // advances it. Real process/deadline/cleanup clocks remain untouched.
        state.play().expect("one original public play and native Source");
        let software_origin = state.playback_observation_instant_anchor;
        let mut tick = software_origin;
        let mut consumed_frames = 0_u64;
        let old_generation = state.audio_playback_snapshot().generation;
        let weak = state.native_audio_renderer.as_ref().unwrap().clone();
        let renderer = weak.upgrade().expect("actual sole Timeline renderer");
        let verifier = renderer.owner_installation_verifier().unwrap();
        let old_claim = verifier.current_claim().unwrap();
        let old_identity = cursor_facts(&state).session.unwrap().identity;
        {
            let mut capture = output.lock();
            let silent = capture.callback(INACTIVE_CALLBACK_FRAMES, tick);
            assert_eq!(silent, vec![[0.0; 2]; INACTIVE_CALLBACK_FRAMES]);
            assert!(capture.queue.is_empty());
            assert_eq!(capture.snapshot.active_callback_consumed_frames, 0);
        }
        crate::app::playback::tests::current_playback_ready_at(&mut state, tick);
        let original_playback_epoch = state.playback_engine.snapshot().epoch;
        let mut old_ready = false;
        let mut renderer_id = None;
        let mut old_object = None;
        let mut new_object = None;
        let mut pending = None;
        let mut quiesced = false;
        let mut installed = None;
        let mut new_identity = None;
        let mut old_lease = None;
        let mut consumed_old = false;
        let mut fresh = None;
        let mut fresh_video_ready = false;
        let mut seeks_applied = seek_frames.is_empty();
        loop {
            state
                .pump_audio_output_clocked_for_test(&mut || tick, &mut |state, event| match event {
                    AudioPlaybackEvent::NativeOwnerBindingsObserved {
                        renderer_id: actual,
                        generation,
                        status,
                    } => {
                        assert_eq!(*status, AudioPcmNativeOwnerBindingStatus::Ready);
                        if *generation == old_generation {
                            assert!(!old_ready, "one original Media binding completion");
                            old_ready = true;
                            renderer_id = Some(*actual);
                        } else {
                            assert_eq!(
                                Some(*actual),
                                renderer_id,
                                "same installed renderer materialization"
                            );
                            assert!(installed.is_some(), "new binding follows actual settlement");
                        }
                    }
                    AudioPlaybackEvent::NativeParameterObservationsObserved { .. } => {
                        panic!("restart fixtures have no parameter lanes or parameter-observation DTOs");
                    }
                    AudioPlaybackEvent::NativeReprepareRequired {
                        previous_generation,
                        pending_generation,
                        start_sample,
                        notice,
                        ..
                    } => {
                        assert!(old_ready && pending.is_none());
                        assert_eq!(*previous_generation, old_generation);
                        assert_ne!(*pending_generation, old_generation);
                        assert_eq!(*start_sample, 8);
                        assert_eq!(
                            notice.request,
                            mondrian_core::NativeAudioReprepareRequest::ClapRestart
                        );
                        let facts = cursor_facts(state);
                        assert_eq!(facts.session.unwrap().identity, old_identity);
                        assert_heads(&facts, old_generation, 8, scenario);
                        let lease = actual_native_lease(&renderer, &facts);
                        old_lease = Some(lease);
                        // One real non-RT Preserve RPC under the original Runtime mutex.
                        // The actual Required boundary precedes capture/installation.
                        let object = renderer
                            .state
                            .lock()
                            .delivery
                            .observe_native_owner_object(lease)
                            .expect("authenticated old object while the original restart is held");
                        assert_ne!(object.process_id().get(), std::process::id());
                        old_object = Some((object.process_id(), object.object_serial()));
                        assert_eq!(
                            notice.instance_id,
                            facts.processor.unwrap().occurrence.instance_id
                        );
                        let capture = output.lock();
                        assert_eq!(capture.windows.len(), 2);
                        assert_restart_windows(&capture, 0, 0, mode);
                        assert!(capture.queue.is_empty() && !capture.snapshot.active);
                        pending = Some(*pending_generation);
                    }
                    AudioPlaybackEvent::NativeReprepareOutputQuiesced {
                        pending_generation,
                        ..
                    } => {
                        assert_eq!(Some(*pending_generation), pending);
                        assert!(!quiesced);
                        let capture = output.lock();
                        assert!(capture.queue.is_empty() && !capture.snapshot.active);
                        assert_eq!(
                            capture.windows.len(),
                            2,
                            "no PCM while original output retires"
                        );
                        quiesced = true;
                    }
                    AudioPlaybackEvent::NativeReprepareObserved {
                        renderer_id: actual,
                        generation,
                        status,
                    } => {
                        assert_eq!(Some(*actual), renderer_id);
                        assert_eq!(Some(*generation), pending);
                        assert!(quiesced && installed.is_none());
                        let AudioPcmNativeReprepareStatus::Settled { installed_generation } =
                            status
                        else {
                            panic!("real retained restart must settle: {status:?}");
                        };
                        let current = verifier.current_claim().unwrap();
                        assert_eq!(current.generation(), *installed_generation);
                        assert!(verifier.validate(&old_claim).is_err());
                        assert_ne!(*installed_generation, old_claim.generation());
                        let facts = cursor_facts(state);
                        let next = facts.session.unwrap().identity;
                        assert_ne!(next.session_id, old_identity.session_id);
                        assert_ne!(next.prepared_plan_id, old_identity.prepared_plan_id);
                        assert_eq!(
                            facts.session.unwrap().state,
                            AudioSessionCursorState::Unentered
                        );
                        assert_eq!(
                            facts.processor.unwrap().state,
                            AudioProcessorCursorState::Unentered
                        );
                        assert_eq!(facts.session.unwrap().public_output_lookahead_frames, next_lookahead);
                        let runtime = renderer.state.lock();
                        assert!(runtime.generation.is_none());
                        assert!(runtime
                            .delivery
                            .native_owner_lease(old_lease.unwrap().address())
                            .is_err());
                        drop(runtime);
                        let AppAudioPlayback::Available(playback) = &state.audio_playback else {
                            panic!("same Media");
                        };
                        assert_eq!(
                            playback.native_owner_binding_status(),
                            None,
                            "old Ready is revoked before Fresh Enter"
                        );
                        let capture = output.lock();
                        assert!(capture.queue.is_empty() && !capture.snapshot.active);
                        assert_eq!(
                            capture.windows.len(),
                            2,
                            "retirement/settlement grants no PCM"
                        );
                        installed = Some(*installed_generation);
                        new_identity = Some(next);
                    }
                    AudioPlaybackEvent::NativeDiagnosticsObserved { .. } => {}
                    other => {
                        panic!("no editor/author/substitution/recovery side path: {other:?}")
                    }
                })
                .expect("original App poll/handler/provider/retirement queue");
            if pending.is_some() && !seeks_applied {
                // Media publishes output quiescence before it handles render
                // completions. The poll which first reports Required therefore
                // cannot have acknowledged this newly created hold yet.
                assert!(!quiesced && installed.is_none());
                for &frame in seek_frames {
                    let old_ticket = state
                        .playback_engine
                        .native_audio_control_hold_ticket()
                        .expect("actual held Engine ticket before public seek");
                    let old_demand = state.playback_engine.frame_demand().unwrap().identity();
                    let previous = state.audio_playback_snapshot().generation;
                    {
                        // Pure transport intent must not wait for native work.
                        // A regression taking this same Runtime lock fails under
                        // the original outer Job deadline, not a fake latency limit.
                        let busy_runtime = renderer.state.lock();
                        state.seek(frame).expect("public seek retains the same native work");
                        drop(busy_runtime);
                    }
                    pending = Some(previous.checked_add(1).unwrap());
                    assert_eq!(state.audio_playback_snapshot().generation, pending.unwrap());
                    assert_eq!(state.current_frame(), frame);
                    assert_eq!(
                        state.playback_engine.snapshot().state,
                        mondrian_playback::TransportState::HoldingForNativeAudioControl
                    );
                    assert_eq!(
                        state
                            .playback_engine
                            .native_audio_control_hold_ticket()
                            .unwrap()
                            .pending_generation(),
                        pending.unwrap()
                    );
                    assert_ne!(state.playback_engine.snapshot().epoch, old_ticket.epoch());
                    assert!(state.native_audio_renderer.as_ref().unwrap().ptr_eq(&weak));
                    assert_eq!(
                        verifier.current_claim().unwrap().generation(),
                        old_claim.generation()
                    );
                    assert!(verifier.validate(&old_claim).is_ok());
                    assert_eq!(cursor_facts(&state).session.unwrap().identity, old_identity);
                    // Public seek reanchors the real observation projection.
                    // Refresh only the inactive software callback at that instant;
                    // no active PCM consumption or transport coordinate is invented.
                    tick = state.playback_observation_instant_anchor;
                    {
                        let mut capture = output.lock();
                        assert!(!capture.snapshot.active && capture.queue.is_empty());
                        assert_eq!(capture.windows.len(), 2);
                        let active_consumed = capture.snapshot.active_callback_consumed_frames;
                        assert_eq!(
                            capture.callback(INACTIVE_CALLBACK_FRAMES, tick),
                            vec![[0.0; 2]; INACTIVE_CALLBACK_FRAMES]
                        );
                        assert_eq!(
                            capture.snapshot.active_callback_consumed_frames,
                            active_consumed
                        );
                    }
                    let snapshot = state.playback_engine.snapshot();
                    assert!(!state
                        .observe_frame_delivery_candidate_with_receipt(
                            mondrian_playback::FrameDeliveryCandidate::for_demand(
                                old_demand,
                                mondrian_playback::FrameDeliveryKind::Ready
                            ),
                            tick
                        )
                        .accepted());
                    assert_eq!(state.playback_engine.snapshot(), snapshot);
                    let mut old_completion = state.playback_engine.clone();
                    let now = old_completion.monotonic_high_water();
                    assert!(!old_completion
                        .finalize_native_audio_control_hold(old_ticket, None, now)
                        .expect("superseded original-epoch ticket"));
                    assert_eq!(old_completion.snapshot(), snapshot);
                }
                seeks_applied = true;
            }
            let snapshot = state.audio_playback_snapshot();
            assert_eq!(snapshot.render_substitution_count, 0);
            assert_eq!(snapshot.render_generation_recovery_count, 0);
            assert_eq!(snapshot.underrun_recovery_count, 0);
            assert!(!snapshot.output.unwrap().stream_failed);
            assert!(state.native_audio_renderer.as_ref().unwrap().ptr_eq(&weak));
            if installed.is_some() && fresh.is_none() {
                assert!(
                    snapshot.generation > pending.unwrap(),
                    "actual distinct Fresh render generation"
                );
                let anchor = state
                    .authoritative_audio_anchor(
                        &state.playback_engine,
                        state.playback_engine.monotonic_high_water(),
                        "owned restart E2E actual Fresh anchor",
                    )
                    .unwrap();
                assert_eq!(snapshot.next_start_sample, anchor.sample());
                if let Some(expected) = expected_seek_anchor {
                    assert!(seeks_applied);
                    assert_eq!(
                        anchor.sample(),
                        expected,
                        "latest public seek owns the Fresh target"
                    );
                }
                assert!(anchor.sample() >= 0 && (anchor.sample() as usize + 15) < SOURCE_FRAMES);
                fresh = Some((snapshot.generation, anchor.sample()));
            }
            // Do not assume which original consumer first reports pending. If
            // a full old FIFO still needs another render request, consume exactly
            // one real software block; otherwise leave the actual hold alone.
            if pending.is_none() && !consumed_old {
                let mut capture = output.lock();
                if capture.windows.len() == 2 && capture.snapshot.active && capture.queue.len() == 8
                {
                    consumed_frames += 4;
                    // Derive cumulative time once, avoiding per-block rounding drift.
                    tick = software_origin
                        + Duration::from_nanos(
                            (consumed_frames * 1_000_000_000).div_ceil(u64::from(RATE)),
                        );
                    let consumed = capture.consume(4, tick);
                    for (frame, sample) in consumed.iter().enumerate() {
                        assert_eq!(*sample, restart_sample(mode, frame));
                    }
                    consumed_old = true;
                }
            }
            if let Some((generation, anchor)) = fresh
                && snapshot.generation == generation
                && snapshot.in_flight == 0
                && snapshot.output.unwrap().buffered_frames == 8
            {
                if !fresh_video_ready {
                    assert_eq!(
                        state.playback_engine.snapshot().state,
                        mondrian_playback::TransportState::Priming
                    );
                    assert_ne!(
                        state.playback_engine.snapshot().epoch,
                        original_playback_epoch
                    );
                    assert!(
                        !snapshot.output.unwrap().active,
                        "Fresh PCM cannot activate before its current video demand is ready"
                    );
                    crate::app::playback::tests::current_playback_ready_at(&mut state, tick);
                    fresh_video_ready = true;
                } else {
                    assert!(
                        snapshot.activation_preroll_satisfied && snapshot.output.unwrap().active
                    );
                    assert_eq!(snapshot.media_anchor.unwrap().sample(), anchor);
                    {
                        let capture = output.lock();
                        assert_eq!(
                            capture.windows.len(),
                            4,
                            "two complete old and two complete new windows"
                        );
                        assert_restart_windows(&capture, 0, 0, mode);
                        assert_restart_windows(&capture, 2, anchor, next_mode);
                        assert!(!capture.overflow);
                        assert_eq!(capture.activation_discarded, 0);
                    }
                    let facts = cursor_facts(&state);
                    let lease = actual_native_lease(&renderer, &facts);
                    // A second real non-RT RPC, only after actual Fresh Ready,
                    // activation and both complete new PCM windows. No output lock.
                    let object = renderer
                        .state
                        .lock()
                        .delivery
                        .observe_native_owner_object(lease)
                        .expect("authenticated new object after the original Fresh entry");
                    new_object = Some((object.process_id(), object.object_serial()));
                    assert!(
                        Instant::now() < deadline,
                        "authenticated identity RPC exceeded the original restart deadline"
                    );
                    break;
                }
            }
            assert!(
                Instant::now() < deadline,
                "owned App/Media restart did not complete: {snapshot:?}; old_ready={old_ready} old_object={old_object:?} new_object={new_object:?} pending={pending:?} quiesced={quiesced} installed={installed:?} fresh={fresh:?} fresh_video_ready={fresh_video_ready}"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        let old_object = old_object
            .expect("NOT_COVERED_OBJECT: original authenticated native observation required");
        assert_eq!(
            new_object,
            Some(old_object),
            "same actual child PID and native load incarnation"
        );
        assert!(seeks_applied);
        let (generation, anchor) = fresh.unwrap();
        let facts = cursor_facts(&state);
        assert_eq!(facts.session.unwrap().identity, new_identity.unwrap());
        let final_scenario = Scenario {
            lookahead: i64::try_from(next_lookahead).unwrap(),
            ..scenario
        };
        assert_heads(&facts, generation, anchor + 8, final_scenario);
        let new_lease = actual_native_lease(&renderer, &facts);
        assert_ne!(new_lease.binding(), old_lease.unwrap().binding());
        assert_eq!(
            new_lease.installed_root_serial(),
            verifier.current_claim().unwrap().generation()
        );
        assert!(renderer
            .state
            .lock()
            .delivery
            .native_owner_lease(old_lease.unwrap().address())
            .is_err());
        assert_eq!(state.authoring.as_ref().unwrap().document(), &document);
        assert_eq!(state.project_author_generation(), author_generation);
        assert_eq!(state.authoring_history().unwrap().diagnostics(), history);
        assert!(state.native_audio_editor.is_none());
        let AppAudioPlayback::Available(playback) = &state.audio_playback else {
            panic!("the original Media remains available");
        };
        assert!(playback.native_reprepare_pending_generation().is_none());
        println!("owned restart E2E: old_generation={old_generation} pending={:?} fresh={generation} A={anchor} PDC=3->{next_lookahead} mode={mode} same_child={old_object:?}", pending);
        drop(renderer);
    }));
    let deadline = Instant::now() + Duration::from_secs(2);
    let pause = state.pause();
    let audio = state.shutdown_audio_playback_until(deadline);
    let cleanup = state.shutdown_for_endurance(deadline);
    assert!(
        pause.is_ok() && audio.all_workers_terminated() && cleanup.all_resources_released(),
        "complete owned restart cleanup: pause={pause:?}, audio={audio:?}, app={cleanup:?}"
    );
    if target.is_ok() && !seek_frames.is_empty() {
        let capture = output.lock();
        assert!(
            !capture.overflow,
            "the complete bounded observation includes cleanup"
        );
        assert!(capture.cleared.len() <= scenario.capture_clears);
        assert_eq!(capture.cleared.len() as u64, capture.clear_serial);
        assert!(!capture.snapshot.active && capture.queue.is_empty());
    }
    if let Err(payload) = target {
        std::panic::resume_unwind(payload);
    }
}

#[test]
#[ignore = "current normal Product and owned CLAP mode13; two original App/Media restart cycles, software FIFO only"]
fn native_clap_repeated_restart_preserves_same_source_and_fresh_pdc_pcm() {
    run_native_repeated_restart_control([(13, 3), (13, 7), (13, 11)]);
}

#[test]
#[ignore = "current normal Product and owned CLAP mode21; two actual App/Media sidechain width installations"]
fn native_clap_repeated_input_width_preserves_same_source_and_fresh_pcm() {
    run_native_repeated_restart_control([(21, 3), (22, 3), (21, 3)]);
}

#[test]
#[ignore = "normal Product and owned CLAP mode32; same-instance App/Media auxiliary output width migration"]
fn native_clap_repeated_output_width_preserves_same_source_and_fresh_pcm() {
    run_native_repeated_restart_control([(32, 3), (33, 3), (32, 3)]);
}

#[test]
#[ignore = "normal Product and owned CLAP mode34; same-instance auxiliary output list changes"]
fn native_clap_auxiliary_output_insertion_and_removal_keep_routed_port_identity() {
    run_native_repeated_restart_control([(34, 3), (35, 3), (34, 3)]);
}

#[test]
#[ignore = "normal Product and owned CLAP mode37; same-instance auxiliary input list changes"]
fn native_clap_auxiliary_input_insertion_and_removal_keep_routed_port_identity() {
    run_native_repeated_restart_control([(37, 3), (38, 3), (37, 3)]);
}

#[test]
#[ignore = "normal Product and owned CLAP mode41; actual inactive HostAudioPorts LIST rescan"]
fn native_clap_auxiliary_input_rescan_keeps_sidechain_route() {
    run_native_repeated_restart_control([(41, 3), (42, 3), (41, 3)]);
}

fn run_native_repeated_restart_control(phases: [(u8, usize); 3]) {
    let (mode, lookahead) = phases[0];
    // 2 startup clears + 4 per cycle + 2 reserved for a final pause/ack pair.
    // Current consuming cleanup does not poll that ack, using at most one of
    // the final two records. This bounds observations, not the output FIFO.
    let scenario = Scenario {
        mode,
        lookahead: i64::try_from(lookahead).unwrap(),
        capture_windows: 16,
        capture_clears: 2 + 4 * 2 + 2,
        ..RESTART
    };
    let mut configuration = vec![mode];
    configuration.extend_from_slice(&0.5_f32.to_le_bytes());
    if mode == 13 {
        configuration.push(0);
    }
    let (_directory, mut state, output, _) =
        native_fader_fixture_with_configuration(scenario, Some(configuration));
    let target = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let document = state.authoring.as_ref().unwrap().document().clone();
        let author_generation = state.project_author_generation();
        let history = state.authoring_history().unwrap().diagnostics();
        let deadline = Instant::now() + Duration::from_secs(30);
        state.play().expect("one public play for both real restart cycles");
        let origin = state.playback_observation_instant_anchor;
        let mut tick = origin;
        let mut consumed_frames = 0_u64;
        let weak = state.native_audio_renderer.as_ref().unwrap().clone();
        let erased: std::sync::Weak<dyn mondrian_media::AudioPcmRenderer> = weak.clone();
        let AppAudioPlayback::Available(playback) = &state.audio_playback else {
            panic!("original Media Source");
        };
        assert!(playback.matches_source_weak(&erased));
        let renderer = weak.upgrade().expect("actual original Timeline renderer");
        let verifier = renderer.owner_installation_verifier().unwrap();
        let mut claim = verifier.current_claim().unwrap();
        let mut identity = cursor_facts(&state).session.unwrap().identity;
        let mut generation = state.audio_playback_snapshot().generation;
        let mut renderer_id = None;
        let mut object = None;
        let mut binding_ready = false;
        let mut phase_first = 0;
        let mut phase_anchor = 0_i64;
        let mut phase_consumed = 0;
        // Each group uses its actual Fresh anchor and actual appended extent.
        // Actual restart requests delimit the groups.
        let assert_pcm = |capture: &CaptureState,
                          first: usize,
                          anchor: i64,
                          mode: u8,
                          cycle: usize,
                          phase: &str| {
            let windows = &capture.windows[first..];
            for (block, window) in windows.iter().enumerate() {
                assert_eq!(window.clear_serial, windows[0].clear_serial);
                assert_eq!(window.samples.len(), scenario.chunk * 2);
                for (frame, pair) in window.samples.chunks_exact(2).enumerate() {
                    let sample = usize::try_from(anchor).unwrap() + block * scenario.chunk + frame;
                    assert!(sample < SOURCE_FRAMES, "finite original WAV coverage");
                    for (channel, expected) in restart_sample(mode, sample).into_iter().enumerate()
                    {
                        assert!(
                            (pair[channel] - expected).abs() <= 1e-6,
                            "repeat public{sample} channel{channel}: {} != {expected}",
                            pair[channel]
                        );
                    }
                }
            }
            assert!(
                !capture.overflow,
                "repeat capture overflow: cycle={cycle} phase={phase} first={first} anchor={anchor}; windows={}/{} cleared={}/{} clear_serial={} queue={}/{} discards={:?} snapshot={:?}",
                capture.windows.len(), scenario.capture_windows, capture.cleared.len(),
                scenario.capture_clears,
                capture.clear_serial, capture.queue.len(), scenario.output_capacity,
                capture.cleared, capture.snapshot
            );
            assert_eq!(capture.activation_discarded, 0);
            windows.len() * scenario.chunk
        };
        {
            let mut capture = output.lock();
            assert_eq!(
                capture.callback(INACTIVE_CALLBACK_FRAMES, tick),
                vec![[0.0; 2]; INACTIVE_CALLBACK_FRAMES]
            );
            assert_eq!(capture.snapshot.active_callback_consumed_frames, 0);
            assert!(capture.queue.is_empty());
        }
        crate::app::playback::tests::current_playback_ready_at(&mut state, tick);
        for (cycle, phases) in phases.windows(2).enumerate() {
            let (mode, lookahead) = phases[0];
            let (next_mode, next_lookahead) = phases[1];
            let old_claim = claim.clone();
            let old_identity = identity;
            let old_epoch = state.playback_engine.snapshot().epoch;
            let mut pending = None;
            let mut held_windows = None;
            let mut quiesced = false;
            let mut installed = None;
            let mut settled_claim = None;
            let mut next_identity = None;
            let mut old_lease = None;
            let mut fresh = None;
            let mut video_ready = false;
            loop {
                state.pump_audio_output_clocked_for_test(&mut || tick, &mut |state, event| {
                    match event {
                        AudioPlaybackEvent::NativeOwnerBindingsObserved {
                            renderer_id: actual, generation: observed, status,
                        } => {
                            assert_eq!(*status, AudioPcmNativeOwnerBindingStatus::Ready);
                            if let Some(expected) = renderer_id {
                                assert_eq!(*actual, expected);
                            } else {
                                renderer_id = Some(*actual);
                            }
                            if *observed == generation {
                                binding_ready = true;
                            } else {
                                assert!(installed.is_some(), "new bindings follow real settlement");
                            }
                        }
                        AudioPlaybackEvent::NativeReprepareRequired {
                            previous_generation, pending_generation, start_sample, notice, ..
                        } => {
                            assert!(binding_ready && pending.is_none());
                            assert_eq!(*previous_generation, generation);
                            assert_ne!(*pending_generation, generation);
                            assert_eq!(notice.request,
                                mondrian_core::NativeAudioReprepareRequest::ClapRestart);
                            if cycle == 1 {
                                assert!(phase_consumed > 0,
                                    "second request follows real Playing/FIFO consumption after first Fresh");
                            }
                            assert!(verifier.validate(&old_claim).is_ok());
                            let facts = cursor_facts(state);
                            assert_eq!(facts.session.unwrap().identity, old_identity);
                            assert_heads(&facts, generation, *start_sample,
                                Scenario { lookahead: i64::try_from(lookahead).unwrap(), ..scenario });
                            assert_eq!(notice.instance_id,
                                facts.processor.unwrap().occurrence.instance_id);
                            let lease = actual_native_lease(&renderer, &facts);
                            let observed = renderer.state.lock().delivery
                                .observe_native_owner_object(lease)
                                .expect("authenticated held object before each real capture");
                            let observed = (observed.process_id(), observed.object_serial());
                            assert_ne!(observed.0.get(), std::process::id());
                            if let Some(expected) = object {
                                assert_eq!(observed, expected, "same native child and load incarnation");
                            } else {
                                object = Some(observed);
                            }
                            old_lease = Some(lease);
                            let capture = output.lock();
                            let published = assert_pcm(&capture, phase_first, phase_anchor, mode, cycle, "required");
                            assert!(published > 0);
                            assert_eq!(*start_sample, phase_anchor + published as i64);
                            let serial = capture.windows[phase_first].clear_serial;
                            let discarded: usize = capture.cleared.iter()
                                .filter(|discard| discard.clear_serial == serial)
                                .map(|discard| discard.frames).sum();
                            assert_eq!(published, phase_consumed + discarded,
                                "every old FIFO frame was really consumed or retired by original clear");
                            assert!(capture.queue.is_empty() && !capture.snapshot.active);
                            held_windows = Some(capture.windows.len());
                            pending = Some(*pending_generation);
                        }
                        AudioPlaybackEvent::NativeReprepareOutputQuiesced {
                            pending_generation, ..
                        } => {
                            assert_eq!(Some(*pending_generation), pending);
                            assert!(!quiesced);
                            let capture = output.lock();
                            assert!(capture.queue.is_empty() && !capture.snapshot.active);
                            assert_eq!(Some(capture.windows.len()), held_windows);
                            quiesced = true;
                        }
                        AudioPlaybackEvent::NativeReprepareObserved {
                            renderer_id: actual, generation: observed, status,
                        } => {
                            assert_eq!(Some(*actual), renderer_id);
                            assert_eq!(Some(*observed), pending);
                            assert!(quiesced && installed.is_none());
                            let AudioPcmNativeReprepareStatus::Settled { installed_generation } = status
                            else { panic!("both original work/retire/Settle chains must succeed: {status:?}"); };
                            let next_claim = verifier.current_claim().unwrap();
                            assert_eq!(next_claim.generation(), *installed_generation);
                            assert_ne!(next_claim.generation(), old_claim.generation());
                            assert!(verifier.validate(&old_claim).is_err());
                            let facts = cursor_facts(state);
                            let next = facts.session.unwrap().identity;
                            assert_ne!(next.session_id, old_identity.session_id);
                            assert_ne!(next.prepared_plan_id, old_identity.prepared_plan_id);
                            assert_eq!(facts.session.unwrap().state, AudioSessionCursorState::Unentered);
                            assert_eq!(facts.processor.unwrap().state, AudioProcessorCursorState::Unentered);
                            assert_eq!(facts.session.unwrap().public_output_lookahead_frames, next_lookahead);
                            let runtime = renderer.state.lock();
                            assert!(runtime.generation.is_none());
                            assert!(runtime.delivery.native_owner_lease(old_lease.unwrap().address()).is_err());
                            assert!(runtime.delivery.native_owner_lease(mondrian_audio::AudioNativeProcessorAddress {
                                root: next, local: next, occurrence: facts.processor.unwrap().occurrence,
                                epoch: None,
                            }).is_err());
                            drop(runtime);
                            let AppAudioPlayback::Available(playback) = &state.audio_playback else {
                                panic!("original Media");
                            };
                            assert_eq!(playback.native_owner_binding_status(), None);
                            let capture = output.lock();
                            assert!(capture.queue.is_empty() && !capture.snapshot.active);
                            assert_eq!(Some(capture.windows.len()), held_windows,
                                "install and real retirement grant no PCM while Unentered");
                            installed = Some(*installed_generation);
                            settled_claim = Some(next_claim);
                            next_identity = Some(next);
                        }
                        AudioPlaybackEvent::NativeDiagnosticsObserved { .. } => {}
                        other => panic!("no parameter/editor/author/recovery side path: {other:?}"),
                    }
                }).expect("original App poll/handler/provider and retirement queues");
                let snapshot = state.audio_playback_snapshot();
                assert_eq!(snapshot.render_substitution_count, 0);
                assert_eq!(snapshot.render_generation_recovery_count, 0);
                assert_eq!(snapshot.underrun_recovery_count, 0);
                assert_eq!(snapshot.active_interval_underrun_frames, 0);
                assert_eq!(snapshot.output.unwrap().underrun_frames(), 0);
                assert!(!snapshot.output.unwrap().stream_failed);
                assert!(state.native_audio_renderer.as_ref().unwrap().ptr_eq(&weak));
                let AppAudioPlayback::Available(playback) = &state.audio_playback else {
                    panic!("original Media remains available");
                };
                assert!(
                    playback.matches_source_weak(&erased),
                    "same actual Source Arc in both cycles"
                );
                if installed.is_some() && fresh.is_none() {
                    assert!(snapshot.generation > pending.unwrap());
                    let anchor = state
                        .authoritative_audio_anchor(
                            &state.playback_engine,
                            state.playback_engine.monotonic_high_water(),
                            "repeat actual Fresh anchor",
                        )
                        .unwrap();
                    assert_eq!(snapshot.next_start_sample, anchor.sample());
                    assert!(
                        anchor.sample() >= 0 && (anchor.sample() as usize + 15) < SOURCE_FRAMES
                    );
                    fresh = Some((snapshot.generation, anchor.sample()));
                }
                if let Some((new_generation, anchor)) = fresh {
                    if snapshot.generation == new_generation
                        && snapshot.in_flight == 0
                        && snapshot.output.unwrap().buffered_frames == scenario.watermark
                    {
                        if !video_ready {
                            assert_eq!(
                                state.playback_engine.snapshot().state,
                                mondrian_playback::TransportState::Priming
                            );
                            assert_ne!(state.playback_engine.snapshot().epoch, old_epoch);
                            assert!(
                                !snapshot.output.unwrap().active,
                                "each Fresh needs its own current video Ready"
                            );
                            crate::app::playback::tests::current_playback_ready_at(
                                &mut state, tick,
                            );
                            video_ready = true;
                        } else {
                            assert!(
                                snapshot.activation_preroll_satisfied
                                    && snapshot.output.unwrap().active
                            );
                            assert_eq!(
                                state.playback_engine.snapshot().state,
                                mondrian_playback::TransportState::Playing
                            );
                            assert_eq!(snapshot.media_anchor.unwrap().sample(), anchor);
                            let capture = output.lock();
                            let published = assert_pcm(
                                &capture,
                                held_windows.unwrap(),
                                anchor,
                                next_mode,
                                cycle,
                                "fresh",
                            );
                            assert!(
                                published >= scenario.watermark,
                                "two complete Fresh public windows"
                            );
                            assert_eq!(published, capture.queue.len());
                            assert_restart_windows(
                                &capture,
                                held_windows.unwrap(),
                                anchor,
                                next_mode,
                            );
                            drop(capture);
                            let facts = cursor_facts(&state);
                            assert_eq!(facts.session.unwrap().identity, next_identity.unwrap());
                            assert_heads(
                                &facts,
                                new_generation,
                                anchor + published as i64,
                                Scenario {
                                    lookahead: i64::try_from(next_lookahead).unwrap(),
                                    ..scenario
                                },
                            );
                            let lease = actual_native_lease(&renderer, &facts);
                            assert_ne!(lease.binding(), old_lease.unwrap().binding());
                            // Settled identifies the Unentered installation. The original
                            // Media Fresh reprime publishes a newer claim on the same Source.
                            let fresh_claim = verifier.current_claim().unwrap();
                            assert_eq!(verifier.validate(&fresh_claim), Ok(()));
                            assert_eq!(lease.installed_root_serial(), fresh_claim.generation());
                            assert!(fresh_claim.generation() > installed.unwrap());
                            assert_eq!(
                                verifier.validate(settled_claim.as_ref().unwrap()),
                                Err(mondrian_core::AudioOwnerInstallationError::Superseded)
                            );
                            let observed = renderer
                                .state
                                .lock()
                                .delivery
                                .observe_native_owner_object(lease)
                                .expect(
                                    "authenticated object after each activated Fresh and full PCM",
                                );
                            assert_eq!(
                                Some((observed.process_id(), observed.object_serial())),
                                object
                            );
                            assert_eq!(
                                playback.native_owner_binding_status(),
                                Some(AudioPcmNativeOwnerBindingStatus::Ready)
                            );
                            assert!(playback.native_reprepare_pending_generation().is_none());
                            claim = fresh_claim;
                            identity = next_identity.unwrap();
                            generation = new_generation;
                            phase_first = held_windows.unwrap();
                            phase_anchor = anchor;
                            phase_consumed = 0;
                            binding_ready = true;
                            break;
                        }
                    }
                } else if pending.is_none() {
                    let mut capture = output.lock();
                    if capture.snapshot.active
                        && capture.queue.len() == scenario.watermark
                        && snapshot.in_flight == 0
                    {
                        assert_eq!(
                            state.playback_engine.snapshot().state,
                            mondrian_playback::TransportState::Playing
                        );
                        assert_pcm(
                            &capture,
                            phase_first,
                            phase_anchor,
                            mode,
                            cycle,
                            "before-consume",
                        );
                        // Only the actual active callback moves this explicit software clock.
                        // Filling/pumping/waiting never fabricates consumed device frames.
                        consumed_frames += scenario.chunk as u64;
                        tick = origin
                            + Duration::from_nanos(
                                (consumed_frames * 1_000_000_000).div_ceil(u64::from(RATE)),
                            );
                        for (index, pair) in
                            capture.consume(scenario.chunk, tick).into_iter().enumerate()
                        {
                            assert_eq!(
                                pair,
                                restart_sample(
                                    mode,
                                    usize::try_from(phase_anchor).unwrap() + phase_consumed + index
                                )
                            );
                        }
                        phase_consumed += scenario.chunk;
                    }
                }
                assert_eq!(state.authoring.as_ref().unwrap().document(), &document);
                assert_eq!(state.project_author_generation(), author_generation);
                assert_eq!(state.authoring_history().unwrap().diagnostics(), history);
                assert!(Instant::now() < deadline,
                    "two-cycle restart incomplete: cycle={cycle}, {snapshot:?}; pending={pending:?} quiesced={quiesced} installed={installed:?} fresh={fresh:?} video_ready={video_ready}");
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(
                Instant::now() < deadline,
                "original total two-cycle work deadline"
            );
        }
        assert_eq!(
            cursor_facts(&state).session.unwrap().public_output_lookahead_frames,
            phases[2].1
        );
        assert_eq!(state.authoring.as_ref().unwrap().document(), &document);
        assert_eq!(state.project_author_generation(), author_generation);
        assert_eq!(state.authoring_history().unwrap().diagnostics(), history);
        assert!(state.native_audio_editor.is_none());
        drop(renderer);
    }));
    let deadline = Instant::now() + Duration::from_secs(2);
    let pause = state.pause();
    let audio = state.shutdown_audio_playback_until(deadline);
    let cleanup = state.shutdown_for_endurance(deadline);
    assert!(
        pause.is_ok() && audio.all_workers_terminated() && cleanup.all_resources_released(),
        "complete repeated restart cleanup: pause={pause:?}, audio={audio:?}, app={cleanup:?}"
    );
    if target.is_ok() {
        let capture = output.lock();
        assert!(
            !capture.overflow,
            "bounded capture observations include successful cleanup"
        );
        assert_eq!(
            capture.cleared.len() as u64,
            capture.clear_serial,
            "every clear, including empty clears and cleanup, retains its observation"
        );
    }
    if let Err(payload) = target {
        std::panic::resume_unwind(payload);
    }
}

#[test]
#[ignore = "normal Product and owned CLAP mode43; actual App queue, software output and Rack projection"]
fn native_clap_live_input_name_reaches_sidechain_panel() {
    use crate::app::audio_input_observation::{tests::finish, AudioInputObservation};
    use crate::app::product_action::{
        AudioProcessorInputQueryOperation, AudioProcessorInputQueryPayload,
    };
    use mondrian_audio::AudioProcessorInputInspectionTarget;
    use mondrian_timeline::{AudioChannelStripOwner, AudioChannelStripRack};
    let scenario = Scenario { mode: 43, ..RESTART };
    let (_directory, mut state, output, output_id) =
        native_fader_fixture_with_configuration(scenario, None);
    let target = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let sequence = state.active_sequence().unwrap();
        let route = sequence.audio_program.sidechain_routes.first().unwrap();
        let bus_key = route.bus_key.clone();
        let route_id = route.id;
        let query = AudioProcessorInputQueryPayload {
            session_id: state.authoring_session_id().unwrap(),
            sequence_id: sequence.id,
            target: AudioProcessorInputInspectionTarget::ChannelStrip {
                owner: AudioChannelStripOwner::ProgramOutput { output_id },
                rack: AudioChannelStripRack::PreFader,
            },
            processor_id: route.processor_id,
            operation: AudioProcessorInputQueryOperation::Query,
        };
        let source = mondrian_timeline::audio::AudioRouteSource::Track {
            track_id: sequence.audio_tracks[0].id,
            port: mondrian_timeline::audio::AudioChannelStripOutputPort::PreFader,
        };
        let document = state.authoring.as_ref().unwrap().document().clone();
        let history = state.authoring_history().unwrap().diagnostics();
        state
            .dispatch_action(
                ProductAction::Audio(AudioProductAction::QueryProcessorInputs(query))
                    .into_external_action(),
            )
            .unwrap();
        finish(&mut state);
        let AudioInputObservation::Ready(cold) = state.audio_processor_input_observation(query)
        else {
            panic!("cold inspection must finish before playback");
        };
        let inspection = cold.binding.observation_id;
        let locator = query.target.native_locator(query.sequence_id, query.processor_id);
        let confirm_projection = |state: &AppState, name: &str, main_name: &str| {
            crate::app_ui::test_utils::native_sidechain_source_action(
                state,
                query,
                source.clone(),
                &bus_key,
                Some(route_id),
                (name, Some(main_name)),
            )
        };
        assert_eq!(cold.inputs.main_input_name.as_deref(), Some("主输入"));
        confirm_projection(&state, "压缩探测 🙂", "主输入");
        let (generation, _) = warm_native_fader_source(&mut state, &output, scenario);
        let renderer = state.native_audio_renderer.as_ref().unwrap().upgrade().unwrap();
        let lease = actual_native_lease(&renderer, &cursor_facts(&state));
        let object = renderer.state.lock().delivery.observe_native_owner_object(lease).unwrap();
        let start = state.playback_observation_instant_anchor;
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut completed = None;
        while state
            .live_audio_processor_input_port_names(inspection)
            .and_then(|names| names.main_input.as_deref())
            != Some("主输入更新 🎙")
        {
            state
                .pump_audio_output_clocked_for_test(&mut || start, &mut |_, event| {
                    if let AudioPlaybackEvent::NativePortNamesObserved {
                        source,
                        locator: actual,
                        observation: Some(observation),
                    } = event
                        && observation.update.is_some()
                    {
                        assert_eq!(*actual, locator);
                        completed = Some((*source, (**observation).clone()));
                    }
                })
                .expect("original playback control pump");
            assert!(Instant::now() < deadline, "native rename was not delivered");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            state.poll_audio_processor_input_observations(),
            "labels invalidate the Rack model"
        );
        confirm_projection(&state, "侧链更新 🔊", "主输入更新 🎙");
        let AudioInputObservation::Ready(after) = state.audio_processor_input_observation(query)
        else {
            panic!("route edit authorization stays ready");
        };
        assert_eq!(after.binding, cold.binding);
        assert_eq!(after.inputs.input_names, cold.inputs.input_names);
        assert_eq!(state.authoring.as_ref().unwrap().document(), &document);
        assert_eq!(state.authoring_history().unwrap().diagnostics(), history);
        let final_lease = actual_native_lease(&renderer, &cursor_facts(&state));
        assert_eq!(final_lease, lease);
        assert_eq!(
            renderer.state.lock().delivery.observe_native_owner_object(final_lease).unwrap(),
            object
        );
        assert_healthy(state.audio_playback_snapshot(), generation);
        assert_restart_windows(&output.lock(), 0, 0, scenario.mode);
        state.pause().unwrap();
        assert_ne!(state.audio_playback_snapshot().generation, generation);
        assert!(state.live_audio_processor_input_port_names(inspection).is_none());
        let (old_source, old_labels) = completed.expect("actual current-source label delivery");
        state.observe_live_audio_port_names(old_source, locator, Some(old_labels));
        assert!(state.live_audio_processor_input_port_names(inspection).is_none());
        confirm_projection(&state, "压缩探测 🙂", "主输入");
        assert_eq!(state.authoring.as_ref().unwrap().document(), &document);
    }));
    assert!(state.shutdown_audio_playback_and_wait().all_workers_terminated());
    if let Err(payload) = target {
        std::panic::resume_unwind(payload);
    }
}

#[test]
#[ignore = "normal Product and owned CLAP modes 44/45; actual Mixer labels and software PCM"]
fn native_clap_live_output_names_reach_mixer_without_an_input_inspection() {
    assert_clap_mixer_output_names(44, ["主输出更新 🔊", "分轨更新 🎚"]);
    assert_clap_mixer_output_names(45, ["静态主输出", "静态分轨"]);
}

fn assert_clap_mixer_output_names(mode: u8, labels: [&str; 2]) {
    use mondrian_timeline::audio::AudioRouteSource;
    use mondrian_timeline::AudioProcessorOutputPort;
    let scenario = Scenario { mode, ..RESTART };
    let (_directory, mut state, output, _) =
        native_fader_fixture_with_configuration(scenario, None);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let route = state.active_sequence().unwrap().audio_program.routes[0].clone();
        let AudioRouteSource::ProcessorOutput { processor_id, .. } = &route.source else {
            panic!("actual canonical raw auxiliary output route");
        };
        let main = AudioRouteSource::ProcessorOutput {
            processor_id: *processor_id,
            port: AudioProcessorOutputPort::Main,
        };
        let project_label = |state: &AppState| {
            crate::app_ui::test_utils::projected_processor_output_route_label(state, route.id)
        };
        let fallback = format!("{processor_id} · clap.audio-output.11");
        assert_eq!(project_label(&state), fallback);
        let document = state.authoring.as_ref().unwrap().document().clone();
        let history = state.authoring_history().unwrap().diagnostics();
        let (generation, _) = warm_native_fader_source(&mut state, &output, scenario);
        let renderer = state.native_audio_renderer.as_ref().unwrap().upgrade().unwrap();
        let lease = actual_native_lease(&renderer, &cursor_facts(&state));
        let object = renderer.state.lock().delivery.observe_native_owner_object(lease).unwrap();
        let origin = state.playback_observation_instant_anchor;
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut completed = None;
        while state.live_audio_processor_output_name(&route.source) != Some(labels[1]) {
            state
                .pump_audio_output_clocked_for_test(&mut || origin, &mut |_, event| {
                    if let AudioPlaybackEvent::NativePortNamesObserved {
                        source,
                        locator,
                        observation: Some(observed),
                    } = event
                        && let Some(update) = &observed.update
                    {
                        assert!(
                            update.auxiliary_inputs.is_empty(),
                            "this producer has no auxiliary inputs"
                        );
                        completed = Some((*source, *locator, (**observed).clone()));
                    }
                })
                .unwrap();
            assert!(
                Instant::now() < deadline,
                "routed output label was not delivered"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            state.poll_audio_processor_input_observations(),
            "labels invalidate Mixer projection"
        );
        assert_eq!(
            state.live_audio_processor_output_name(&main),
            Some(labels[0])
        );
        assert_eq!(
            project_label(&state),
            format!("{processor_id} · {}", labels[1])
        );
        assert_eq!(state.authoring.as_ref().unwrap().document(), &document);
        assert_eq!(state.authoring_history().unwrap().diagnostics(), history);
        let final_lease = actual_native_lease(&renderer, &cursor_facts(&state));
        assert_eq!(final_lease, lease);
        assert_eq!(
            renderer.state.lock().delivery.observe_native_owner_object(final_lease).unwrap(),
            object
        );
        assert_healthy(state.audio_playback_snapshot(), generation);
        assert_restart_windows(&output.lock(), 0, 0, scenario.mode);
        state.pause().unwrap();
        let (source, locator, labels) = completed.expect("current-source label reply");
        state.observe_live_audio_port_names(source, locator, Some(labels));
        assert_eq!(project_label(&state), fallback);
        assert_eq!(state.authoring.as_ref().unwrap().document(), &document);
    }));
    assert!(state.shutdown_audio_playback_and_wait().all_workers_terminated());
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

#[test]
#[ignore = "normal Product and owned CLAP modes 0/45; actual retained sidechain source label and PCM"]
fn native_clap_live_output_name_reaches_sidechain_only_route() {
    use mondrian_timeline::audio::{
        AudioChannelStripOutputPort, AudioProcessorSidechainRoute, AudioRouteSource,
    };

    let scenario = Scenario { mode: 45, ..RESTART };
    let (_directory, mut state, output, _) =
        native_fader_fixture_with_configuration(scenario, None);
    let mut sequence = state.active_sequence().unwrap().clone();
    let mut consumer_state = vec![0];
    consumer_state.extend_from_slice(&0.5_f32.to_le_bytes());
    let consumer = discover_clap_sidechain_fixture()
        .create_instance(
            "org.mondrian.fixture.sidechain",
            reference_render_contract(),
            Some(consumer_state),
        )
        .unwrap();
    let processor_id = consumer.id;
    sequence.audio_program.outputs[0].strip.pre_fader.processors.push(consumer);
    let source = std::mem::replace(
        &mut sequence.audio_program.routes[0].source,
        AudioRouteSource::Track {
            track_id: sequence.audio_tracks[0].id,
            port: AudioChannelStripOutputPort::PostMute,
        },
    );
    let AudioRouteSource::ProcessorOutput { processor_id: producer, .. } = source else {
        panic!("fixture requires a raw processor output");
    };
    let key = "clap.audio-input.11";
    let sidechain = AudioProcessorSidechainRoute::new(source.clone(), processor_id, key);
    let route_id = sidechain.id;
    sequence.audio_program.sidechain_routes.push(sidechain);
    state.test_set_sequence(Some(sequence));

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let before = state.authoring.as_ref().unwrap().document().clone();
        let history = state.authoring_history().unwrap().diagnostics();
        let project = |state: &AppState| {
            crate::app_ui::test_utils::projected_sidechain_route_labels(state, route_id)
        };
        let fallback = format!("{producer} · clap.audio-output.11");
        assert_eq!(
            project(&state),
            (fallback.clone(), format!("{fallback} → {key}"))
        );
        let generation = start_software_playback(&mut state, &output);
        fill_to_watermark(&mut state, generation, scenario);
        let origin = state.playback_observation_instant_anchor;
        let deadline = Instant::now() + Duration::from_secs(10);
        while state.live_audio_processor_output_name(&source) != Some("静态分轨") {
            state
                .pump_audio_output_clocked_for_test(&mut || origin, &mut |_, _| {})
                .unwrap();
            assert!(
                Instant::now() < deadline,
                "no labels for the sidechain-only producer"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(state.poll_audio_processor_input_observations());
        let label = format!("{producer} · 静态分轨");
        assert_eq!(project(&state), (label.clone(), format!("{label} → {key}")));
        assert_healthy(state.audio_playback_snapshot(), generation);
        assert_restart_windows(&output.lock(), 0, 0, 0);
        assert_eq!(state.authoring.as_ref().unwrap().document(), &before);
        assert_eq!(state.authoring_history().unwrap().diagnostics(), history);
        state.pause().unwrap();
        assert_eq!(
            project(&state),
            (fallback.clone(), format!("{fallback} → {key}"))
        );
    }));
    assert!(state.shutdown_audio_playback_and_wait().all_workers_terminated());
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

#[test]
#[ignore = "requires current Product and native CLAP NoteGate; App project and software output"]
fn native_clap_dirty_note_restart_survives_project_archive() {
    use mondrian_core::{
        AssetId, AudioNoteId, AudioNoteLaneId, AudioSamplePosition, AudioSampleRate, Color,
        TimelineTime,
    };
    use mondrian_media::{AudioPcmNativeAuthorTerminalBatchStatus, AudioPlaybackMode};
    use mondrian_timeline::audio::{AudioNote, AudioNoteLane, AudioNoteTarget};
    use mondrian_timeline::{Clip, Sequence};

    const PLUGIN: &str = "org.mondrian.fixture.note-gate.grows-note-ends";
    const PLAYBACK: Scenario = Scenario {
        chunk: 64,
        watermark: 256,
        output_capacity: RATE as usize,
        capture_windows: 256,
        lookahead: 0,
        ..RESTART
    };
    let material = |key| std::path::PathBuf::from(std::env::var_os(key).unwrap());
    let helper = material("MONDRIAN_CLAP_TEST_HELPER");
    let library = material("MONDRIAN_CLAP_NOTE_RESTART_PLUGIN");
    let clap = Arc::new(
        mondrian_audio::InstalledClapAudioProcessorSpecResolver::new(helper.clone()).unwrap(),
    );
    let vst3 =
        Arc::new(mondrian_audio::InstalledVst3AudioProcessorSpecResolver::new(helper).unwrap());
    assert!(clap.install_library(library).unwrap().iter().any(|row| row.plugin_id == PLUGIN));
    let mut seed = b"MNR2".to_vec();
    seed.extend_from_slice(&1.0_f64.to_le_bytes());
    seed.extend_from_slice(&0_u32.to_le_bytes());
    seed.extend_from_slice(&9_u32.to_le_bytes());
    seed.push(2); // The owned fixture reports StateDirty during deactivation.
    let render = mondrian_audio::AudioRenderContract {
        channel_layout: AudioChannelLayout::Mono,
        processing_mode: mondrian_audio::AudioProcessingMode::Realtime,
        ..reference_render_contract()
    };
    let processor = clap.create_instance(PLUGIN, render, Some(seed.clone())).unwrap();
    let processor_id = processor.id;

    let mut sequence = Sequence::new("Native CLAP dynamic state archive");
    sequence.settings.audio_channel_layout = render.channel_layout;
    sequence.settings.audio_sample_rate = render.sample_rate;
    sequence.video_tracks[0]
        .add_clip(
            Clip::new_solid_color(
                AssetId::new(),
                Color::from_rgba8(0, 0, 0, 255),
                TimelineTime::ZERO,
                TimelineTime::new(1, 1).unwrap(),
            )
            .unwrap(),
        )
        .unwrap();
    let track = sequence.audio_tracks[0].id;
    sequence
        .audio_program
        .track_channels
        .get_mut(&track)
        .unwrap()
        .strip
        .pre_fader
        .processors
        .push(processor);
    sequence.audio_program.note_lanes.push(AudioNoteLane {
        schema_version: 1,
        id: AudioNoteLaneId::new(),
        target: AudioNoteTarget {
            track_id: track,
            processor_id,
            input_port_key: "clap.note-input.0".into(),
        },
        notes: vec![AudioNote {
            id: AudioNoteId::new(),
            start: TimelineTime::new(1, RATE.into()).unwrap(),
            end: TimelineTime::new(3, 4).unwrap(),
            channel: 0,
            key: 60,
            on_velocity: 0.75,
            off_velocity: 0.25,
            initial_pressure: None,
            pressure_points: None,
            initial_tuning: None,
            parameter_modulations: None,
            tuning_points: None,
        }]
        .into(),
    });
    let score = sequence.audio_program.note_lanes.clone();
    let routes = sequence.audio_program.routes.clone();
    let project_seed = |state: &AppState| -> Vec<u8> {
        state.active_sequence().unwrap().audio_program.track_channels[&track]
            .strip
            .pre_fader
            .processors[0]
            .opaque_state
            .as_ref()
            .unwrap()
            .as_slice()
            .to_vec()
    };
    let software = |state: &mut AppState| {
        install_software_output(
            state,
            AudioPlaybackConfig {
                chunk_frames: PLAYBACK.chunk,
                preroll_frames: PLAYBACK.chunk,
                high_watermark_frames: PLAYBACK.watermark,
                max_in_flight: 1,
                ..AudioPlaybackConfig::product_default()
            },
            PLAYBACK,
        )
    };
    let archive_root = tempfile::tempdir().unwrap();
    let mut state = AppState::with_native_audio_catalogs(clap.clone(), vst3.clone());
    let output = software(&mut state);
    state.test_set_sequence(Some(sequence));
    state.test_set_asset_library(Some(
        AssetLibrary::open(archive_root.path().join("library")).unwrap(),
    ));
    let author = state.authoring.as_ref().unwrap();
    let old_project = author.project_id();
    let old_session = author.session_id();
    let history = author.history().diagnostics();
    assert_eq!(project_seed(&state), seed);

    start_software_playback(&mut state, &output);
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut settled_at = None;
    let mut author_acks = 0;
    loop {
        assert!(Instant::now() < deadline, "dynamic configuration did not settle (restart={settled_at:?}, author_acks={author_acks}): {:?}", state.audio_playback_snapshot());
        state
            .pump_audio_output_clocked_for_test(&mut Instant::now, &mut |_, event| match event {
                AudioPlaybackEvent::NativeReprepareObserved {
                    status: AudioPcmNativeReprepareStatus::Settled { .. },
                    ..
                } => {
                    assert!(settled_at.replace(output.lock().windows.len()).is_none());
                }
                AudioPlaybackEvent::NativeAuthorTerminalBatchObserved {
                    proposal,
                    status: AudioPcmNativeAuthorTerminalBatchStatus::Acknowledged { .. },
                    ..
                } => {
                    assert_eq!(
                        proposal.callbacks(),
                        &[mondrian_core::NativeAudioAuthorCallback::DirtyChanged(true)]
                    );
                    assert_eq!(
                        proposal.completion(),
                        mondrian_core::NativeAudioAuthorCompletion::CoherentConfiguration
                    );
                    author_acks += 1;
                }
                _ => {}
            })
            .unwrap();
        let snapshot = state.audio_playback_snapshot();
        assert_eq!(snapshot.render_substitution_count, 0);
        assert_eq!(snapshot.render_generation_recovery_count, 0);
        if let Some(windows) = settled_at
            && author_acks == 1
            && output.lock().windows.len() > windows
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }

    let mut saved = seed;
    *saved.last_mut().unwrap() = 1;
    assert_eq!(project_seed(&state), saved);
    let updated = state.active_sequence().unwrap();
    assert_eq!(updated.audio_program.note_lanes, score);
    assert_eq!(updated.audio_program.routes, routes);
    let author = state.authoring.as_ref().unwrap();
    assert!(!author.has_pending_native_authoring());
    assert_eq!(
        author.history().diagnostics().undo_entries,
        history.undo_entries + 1
    );
    let archive = archive_root.path().join("dirty-note.mdp");
    state.pause().unwrap();
    state.save_project_file_as(archive.clone()).unwrap();
    assert!(archive.is_file());
    state.close_project().unwrap();
    assert!(state.shutdown_audio_playback_and_wait().all_workers_terminated());

    let mut reopened = AppState::with_native_audio_catalogs(clap, vst3);
    let first = software(&mut reopened);
    reopened.open_project_file(archive).unwrap();
    let author = reopened.authoring.as_ref().unwrap();
    assert_eq!(author.project_id(), old_project);
    assert_ne!(author.session_id(), old_session);
    assert_eq!(project_seed(&reopened), saved);
    let sequence = reopened.active_sequence().unwrap();
    assert_eq!(sequence.audio_program.note_lanes, score);
    assert_eq!(sequence.audio_program.routes, routes);
    // Commit the same App Source used by playback and hold the actual Media
    // preroll at sample zero so the first output window has an exact oracle.
    reopened.synchronize_playback_authoring_binding().unwrap();
    let source = reopened.audio_playback_renderer("reopened CLAP note archive").unwrap().unwrap();
    let anchor = AudioSamplePosition::new(0, AudioSampleRate::new(RATE).unwrap());
    reopened
        .commit_audio_playback("reopened CLAP note archive", anchor, Some(source))
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    let samples = loop {
        assert!(
            Instant::now() < deadline,
            "reopened project did not enqueue PCM: {:?}",
            reopened.audio_playback_snapshot()
        );
        let AppAudioPlayback::Available(playback) = &mut reopened.audio_playback else {
            panic!("original Media source is unavailable");
        };
        let poll = playback.poll(AudioPlaybackMode::Preroll, anchor).unwrap();
        assert!(!poll
            .events
            .iter()
            .any(|event| matches!(event, AudioPlaybackEvent::NativeReprepareRequired { .. })));
        if let Some(window) = first.lock().windows.first() {
            break window.samples.clone();
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    assert_eq!(
        reopened.audio_playback_snapshot().render_substitution_count,
        0
    );
    assert_eq!(samples.len(), PLAYBACK.chunk * 2);
    assert_eq!(samples[..2], [0.0; 2]);
    // Native Note velocity 0.75, fixture divisor 32 and the restored 1/2 scale.
    assert_eq!(
        samples[2..],
        vec![1.75_f32 / 64.0; (PLAYBACK.chunk - 1) * 2]
    );
    reopened.close_project().unwrap();
    assert!(reopened.shutdown_audio_playback_and_wait().all_workers_terminated());
}
