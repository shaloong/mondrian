//! Ordinary author commits over the actual installed Timeline/BuiltIn source.
//! Native presentation behavior belongs to the separate real-plugin history control.

use super::project_close_audio_contracts::{available_state, install_builtin_source};
use super::*;
use std::sync::mpsc;

struct BlockingResolver {
    entered: mpsc::Sender<()>,
    release: parking_lot::Mutex<mpsc::Receiver<()>>,
}

impl AudioProcessorResolver for BlockingResolver {
    fn native_child_settlement_requirement(
        &self,
    ) -> mondrian_core::NativeChildSettlementRequirement {
        BuiltInAudioProcessorResolver.native_child_settlement_requirement()
    }

    fn prepare(
        &self,
        request: AudioProcessorPrepareRequest<'_>,
    ) -> Result<Arc<dyn mondrian_audio::AudioProcessorFactory>, AudioProcessorHostError> {
        self.entered.send(()).unwrap();
        self.release.lock().recv_timeout(Duration::from_secs(5)).unwrap();
        BuiltInAudioProcessorResolver.prepare(request)
    }
}

fn block_audio_resolver(state: &mut AppState) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
    let (entered_tx, entered) = mpsc::channel();
    let (release, release_rx) = mpsc::channel();
    state.audio_processor_resolver = Arc::new(BlockingResolver {
        entered: entered_tx,
        release: parking_lot::Mutex::new(release_rx),
    });
    (entered, release)
}

#[test]
fn play_starts_the_observation_clock_after_source_admission() {
    check_prepared_playback_clock(AppState::play);
    check_prepared_playback_clock(|state| state.shuttle(PlaybackShuttleDirection::Forward));
}

fn check_prepared_playback_clock(start: impl FnOnce(&mut AppState) -> mondrian_core::Result<()>) {
    let (mut state, _) = available_state();
    install_builtin_source(&mut state);
    let (entered, release) = block_audio_resolver(&mut state);
    let admission = std::thread::spawn(move || {
        entered.recv_timeout(Duration::from_secs(5)).unwrap();
        let preparing_at = Instant::now();
        release.send(()).unwrap();
        preparing_at
    });
    start(&mut state).unwrap();
    let preparing_at = admission.join().unwrap();
    let observed_at = Instant::now();
    let latest = state
        .playback_engine
        .monotonic_high_water()
        .checked_add(observed_at.duration_since(preparing_at))
        .unwrap();
    assert!(
        state.playback_timestamp_for_observation(observed_at).unwrap() <= latest,
        "the new playback epoch included time spent preparing its unpublished Source"
    );
}

#[test]
fn owned_audio_preparation_refuses_project_closed_while_resolving() {
    let (mut state, _) = available_state();
    install_builtin_source(&mut state);
    let (entered, release) = block_audio_resolver(&mut state);
    let captured = state
        .capture_timeline_audio_preparation("seek", state.active_sequence().unwrap())
        .unwrap()
        .unwrap();
    let preparation = std::thread::spawn(move || captured.prepare("seek"));
    entered.recv_timeout(Duration::from_secs(5)).unwrap();
    // Close the actual Authoring Session and revoke its admission.
    // Releasing the resolver afterwards also exercises disposal on its worker.
    state.close_project().expect("close while the candidate is still resolving");
    release.send(()).unwrap();
    let error = preparation.join().unwrap().err().expect("closed project refuses preparation");
    assert!(matches!(
        error,
        mondrian_core::MondrianError::ActionNotExecuted { action, reason }
            if action == "seek" && reason == mondrian_editor_state::AuthorExecutionAdmissionError::SessionClosed.to_string()
    ));
    let cleanup = state.shutdown_for_endurance(Instant::now() + Duration::from_secs(2));
    assert!(cleanup.all_resources_released(), "{cleanup:?}");
}

#[test]
fn project_close_cancels_pending_seek_and_retires_its_worker() {
    let (mut state, output) = available_state();
    install_builtin_source(&mut state);
    state.set_playback_frame_running(2);
    output.lock().snapshot.active = true;
    let (entered, release) = block_audio_resolver(&mut state);

    state.seek(3).expect("seek dispatch returns before the resolver is released");
    entered.recv_timeout(Duration::from_secs(5)).expect("worker owns the seek");
    assert!(state.audio_source_preparation.is_pending());
    assert_eq!(state.current_frame(), 3);
    assert!(!output.lock().snapshot.active);

    state.close_project().expect("close with outstanding seek preparation");
    assert!(!state.audio_source_preparation.is_pending());
    assert!(state.active_sequence().is_none());
    release.send(()).unwrap();
    state.pump_audio_output().unwrap();
    assert!(state.native_audio_renderer.is_none());
    assert!(!output.lock().snapshot.active);
    assert_eq!(output.lock().queued, 0);
    let cleanup = state.shutdown_for_endurance(Instant::now() + Duration::from_secs(2));
    assert!(cleanup.all_resources_released(), "{cleanup:?}");
}

#[test]
fn in_flight_seek_preparation_is_reused_until_audio_execution_changes() {
    for change_resolver in [false, true] {
        let (mut state, output) = available_state();
        install_builtin_source(&mut state);
        state.set_playback_frame_running(2);
        output.lock().snapshot.active = true;
        let (entered, release) = block_audio_resolver(&mut state);
        state.seek(3).unwrap();
        entered
            .recv_timeout(Duration::from_secs(5))
            .expect("first preparation entered resolver");
        let earlier = state.playback_engine.snapshot().epoch;
        let next_resolver = change_resolver.then(|| block_audio_resolver(&mut state));

        state.seek(7).unwrap();
        let latest = state.playback_engine.snapshot().epoch;
        assert_ne!(latest, earlier);
        let retired = state.audio_playback_snapshot().generation;
        release.send(()).unwrap();
        if let Some((new_entered, new_release)) = next_resolver {
            new_entered
                .recv_timeout(Duration::from_secs(5))
                .expect("changed resolver must prepare separately");
            state.pump_audio_output().unwrap();
            assert_eq!(state.audio_playback_snapshot().generation, retired);
            assert!(
                state.audio_source_preparation.is_pending(),
                "old resolver cannot satisfy the latest seek"
            );
            new_release.send(()).unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while state.audio_source_preparation.is_pending() {
            state.pump_audio_output().unwrap();
            assert!(
                Instant::now() < deadline,
                "the latest seek must finish without another call to its resolver"
            );
            std::thread::yield_now();
        }
        assert!(
            entered.try_recv().is_err(),
            "the original resolver only ran once"
        );
        assert_eq!(state.playback_engine.snapshot().epoch, latest);
        assert_eq!(state.current_frame(), 7);
        assert_eq!(state.audio_playback_snapshot().generation, retired + 1);
        state.close_project().unwrap();
        let cleanup = state.shutdown_for_endurance(Instant::now() + Duration::from_secs(2));
        assert!(cleanup.all_resources_released(), "{cleanup:?}");
    }
}

fn start_playing_with_retained_audio(state: &mut AppState) {
    state.set_playback_frame_running(2);
    let now = state.playback_engine.monotonic_high_water();
    let playback = state.playback_engine.complete_priming(ClockMaster::Synthetic, now).unwrap();
    assert_eq!(playback.state, TransportState::Playing);
}

fn edit_output_gain(state: &mut AppState, value: f64) {
    let id = mondrian_core::ParameterId::new_static(mondrian_timeline::audio::GAIN_DB_PARAMETER_ID);
    let curve =
        mondrian_core::ExactAutomationCurve::new(id.clone(), value).expect("finite test gain");
    state
        .commit_active_sequence_edit("edit audible BuiltIn gain", |sequence| {
            sequence.audio_program.outputs[0].strip.pre_fader.processors[0]
                .parameters
                .get_mut(&id)
                .expect("actual BuiltIn gain parameter")
                .set_automation(curve)
                .expect("compatible BuiltIn gain automation");
            Ok(())
        })
        .expect("the author commit returns without waiting for Source preparation");
}

#[test]
fn playing_author_edits_keep_the_old_source_until_the_latest_graph_is_ready() {
    let (mut state, output) = available_state();
    let original = install_builtin_source(&mut state);
    start_playing_with_retained_audio(&mut state);
    output.lock().snapshot.active = true;
    let (entered, release) = block_audio_resolver(&mut state);
    let epoch = state.playback_engine.snapshot().epoch;
    let generation = state.audio_playback_snapshot().generation;

    edit_output_gain(&mut state, -3.0);
    entered
        .recv_timeout(Duration::from_secs(5))
        .expect("worker owns the first edit");
    edit_output_gain(&mut state, -9.0);
    assert_eq!(state.playback_engine.snapshot().epoch, epoch);
    assert_eq!(state.audio_playback_snapshot().generation, generation);
    assert!(output.lock().snapshot.active);
    assert!(std::sync::Weak::ptr_eq(
        state.native_audio_renderer.as_ref().unwrap(),
        &original
    ));

    release.send(()).unwrap();
    entered
        .recv_timeout(Duration::from_secs(5))
        .expect("second edit replaces the earlier build");
    assert!(
        !state.audio_source_preparation.ready(),
        "the first result cannot satisfy the second edit"
    );
    assert_eq!(state.audio_playback_snapshot().generation, generation);
    assert!(output.lock().snapshot.active);
    release.send(()).unwrap();

    let deadline = Instant::now() + Duration::from_secs(5);
    while !state.audio_source_preparation.ready() {
        assert!(
            Instant::now() < deadline,
            "latest audio Source preparation must complete"
        );
        std::thread::yield_now();
    }
    state.pump_audio_output().unwrap();
    assert!(!state.audio_source_preparation.is_pending());
    assert_eq!(state.audio_playback_snapshot().generation, generation + 1);
    assert_eq!(state.playback_engine.snapshot().epoch, epoch);
    assert_eq!(
        state.audio_playback_author_binding,
        state.current_audio_playback_author_binding().unwrap(),
    );
    state.close_project().unwrap();
    let cleanup = state.shutdown_for_endurance(Instant::now() + Duration::from_secs(2));
    assert!(cleanup.all_resources_released(), "{cleanup:?}");
}

#[test]
fn seek_retargets_playing_author_preparation_for_the_same_snapshot() {
    assert_seek_after_playing_author_edit(false);
}

#[test]
fn seek_rebuilds_playing_author_preparation_after_a_resolver_change() {
    assert_seek_after_playing_author_edit(true);
}

fn assert_seek_after_playing_author_edit(change_resolver: bool) {
    let (mut state, output) = available_state();
    install_builtin_source(&mut state);
    start_playing_with_retained_audio(&mut state);
    output.lock().snapshot.active = true;
    let (entered, release) = block_audio_resolver(&mut state);

    edit_output_gain(&mut state, -3.0);
    entered.recv_timeout(Duration::from_secs(5)).expect("worker owns the edit");
    let replacement = change_resolver.then(|| block_audio_resolver(&mut state));
    state
        .seek(7)
        .expect("seek takes publication authority from the in-flight author edit");
    let seek_epoch = state.playback_engine.snapshot().epoch;
    let suspended = state.audio_playback_snapshot().generation;
    assert!(state.audio_source_preparation.is_pending_seek());
    assert!(!output.lock().snapshot.active);
    release.send(()).unwrap();

    if let Some((new_entered, new_release)) = replacement {
        new_entered
            .recv_timeout(Duration::from_secs(5))
            .expect("changed resolver needs a new build");
        assert!(!state.audio_source_preparation.ready());
        assert_eq!(state.audio_playback_snapshot().generation, suspended);
        new_release.send(()).unwrap();
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while state.audio_source_preparation.is_pending() {
        state.pump_audio_output().unwrap();
        assert!(
            Instant::now() < deadline,
            "the seek must finish with the new author graph"
        );
        std::thread::yield_now();
    }
    assert!(
        entered.try_recv().is_err(),
        "the original resolver only built once"
    );
    assert_eq!(state.current_frame(), 7);
    assert_eq!(state.playback_engine.snapshot().epoch, seek_epoch);
    assert_eq!(state.audio_playback_snapshot().generation, suspended + 1);
    assert_eq!(
        state.audio_playback_author_binding,
        state.current_audio_playback_author_binding().unwrap(),
    );
    state.close_project().unwrap();
    let cleanup = state.shutdown_for_endurance(Instant::now() + Duration::from_secs(2));
    assert!(cleanup.all_resources_released(), "{cleanup:?}");
}

#[test]
fn project_close_retires_unpublished_playing_author_preparation() {
    let (mut state, output) = available_state();
    install_builtin_source(&mut state);
    start_playing_with_retained_audio(&mut state);
    output.lock().snapshot.active = true;
    let (entered, release) = block_audio_resolver(&mut state);

    edit_output_gain(&mut state, -3.0);
    entered.recv_timeout(Duration::from_secs(5)).expect("worker owns the edit");
    assert!(state.audio_source_preparation.is_pending());
    state
        .close_project()
        .expect("the old physical Source closes while its successor is unentered");
    release.send(()).unwrap();

    assert!(!state.audio_source_preparation.is_pending());
    state.pump_audio_output().unwrap();
    assert!(state.native_audio_renderer.is_none());
    assert!(state.active_sequence().is_none());
    assert!(!output.lock().snapshot.active);
    let cleanup = state.shutdown_for_endurance(Instant::now() + Duration::from_secs(2));
    assert!(cleanup.all_resources_released(), "{cleanup:?}");
}

#[test]
fn idle_audible_author_edit_retires_installed_source_without_moving_transport() {
    assert_idle_audible_author_edit(false);
}

#[test]
fn idle_musical_reference_edit_retires_installed_source_without_moving_transport() {
    assert_idle_audible_author_edit(true);
}

fn assert_idle_audible_author_edit(musical_reference: bool) {
    let (mut state, output) = available_state();
    let mut installed = None;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let weak = install_builtin_source(&mut state);
        installed = Some(weak.clone());
        let verifier = weak.upgrade().unwrap().owner_installation_verifier().unwrap();
        let claim = verifier.current_claim().expect("actual installed Source claim");
        assert!(verifier.validate(&claim).is_ok());
        assert!(state.audio_playback.native_editor_source_available());
        assert!(state.active_audio_delivery_evidence().is_some());
        let binding = state
            .current_audio_playback_author_binding()
            .expect("actual compiled audible binding")
            .expect("active Program Output");
        let engine = state.playback_engine.snapshot();
        let playback = state.audio_playback_snapshot();
        let session = state.authoring_session_id().unwrap();
        let sequence = state.active_sequence_id().unwrap();
        let author_generation = state.authoring.as_ref().unwrap().author_generation();
        let history = state.authoring.as_ref().unwrap().history().diagnostics();
        let processor_count = state.active_sequence().unwrap().audio_program.outputs[0]
            .strip
            .pre_fader
            .processors
            .len();
        assert_eq!(engine.state, TransportState::Paused);
        assert_eq!(state.current_frame(), 0);
        assert_eq!(playback.in_flight, 0);
        assert_eq!(playback.next_start_sample, 0);
        assert_eq!(output.lock().queued, 0);

        if musical_reference {
            state
                .dispatch_action(
                    crate::app::ui_actions::sequence_set_musical_time_reference_action(
                        crate::app::product_action::SequenceSetMusicalTimeReferencePayload {
                            sequence_id: sequence,
                            reference: Some(
                                mondrian_core::MusicalTimeReference::new(
                                    TimelineTime::ZERO,
                                    TimelineTime::new(3, 4).unwrap(),
                                )
                                .unwrap()
                                .into(),
                            ),
                        },
                    ),
                )
                .expect("public musical reference author transaction");
        } else {
            state
                .commit_active_sequence_edit("append audible BuiltIn gain", |sequence| {
                    sequence.audio_program.outputs[0].strip.pre_fader.processors.push(
                        mondrian_timeline::audio::AudioProcessorInstance::built_in(
                            mondrian_timeline::audio::BUILTIN_GAIN_DEFINITION_ID,
                            1,
                        ),
                    );
                    Ok(())
                })
                .expect("one original author transaction");
        }

        let author = state.authoring.as_ref().unwrap();
        let committed_history = author.history().diagnostics();
        assert_eq!(state.authoring_session_id(), Some(session));
        assert_eq!(state.active_sequence_id(), Some(sequence));
        assert_eq!(
            author.author_generation().get(),
            author_generation.get() + 1
        );
        assert_eq!(committed_history.undo_entries, history.undo_entries + 1);
        assert_eq!(committed_history.redo_entries, 0);
        assert_eq!(committed_history.pending_entries, 0);
        assert_eq!(
            state.active_sequence().unwrap().audio_program.outputs[0]
                .strip
                .pre_fader
                .processors
                .len(),
            processor_count + usize::from(!musical_reference)
        );
        assert_ne!(
            state.current_audio_playback_author_binding().unwrap().as_ref(),
            Some(&binding),
            "the committed processor changes the actual compiled audible closure"
        );
        assert_eq!(state.playback_engine.snapshot(), engine);
        assert_eq!(state.current_frame(), 0);
        assert!(!state.is_playing());
        assert!(
            !state.audio_playback.native_editor_source_available(),
            "Idle authoring must not retain the old audible Source"
        );
        assert!(state.native_audio_renderer.is_none());
        assert!(matches!(
            verifier.current_claim(),
            Err(mondrian_core::AudioOwnerInstallationError::NotInstalled)
        ));
        assert!(state.active_audio_delivery_evidence().is_none());
        assert!(state.audio_playback_snapshot().generation > playback.generation);
        assert_eq!(state.audio_playback_snapshot().in_flight, 0);
        assert_eq!(state.audio_playback_snapshot().next_start_sample, 0);
        assert_eq!(output.lock().queued, 0);

        let deadline = Instant::now() + Duration::from_secs(2);
        while weak.strong_count() != 0 && Instant::now() < deadline {
            let poll = state
                .audio_playback
                .poll(AudioPlaybackMode::Idle, audio_anchor(0))
                .expect("original retirement worker remains pollable");
            assert!(
                poll.events.is_empty(),
                "retirement cannot rebuild the Source"
            );
            assert_eq!(poll.snapshot.in_flight, 0);
            assert_eq!(poll.snapshot.next_start_sample, 0);
            std::thread::yield_now();
        }
        assert!(
            weak.upgrade().is_none(),
            "old Timeline retires while App remains alive"
        );
        assert_eq!(state.playback_engine.snapshot(), engine);
        assert_eq!(output.lock().queued, 0);
    }));
    let cleanup = state.shutdown_for_endurance(Instant::now() + Duration::from_secs(2));
    assert!(
        cleanup.all_resources_released(),
        "AUTHOR_AUDIO_RECONCILIATION_CLEANUP_HOLD: {cleanup:?}"
    );
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
    assert!(installed.unwrap().upgrade().is_none());
}

#[test]
fn idle_metadata_author_edit_retains_installed_source_and_rebinds_author_snapshot() {
    let (mut state, output) = available_state();
    let mut installed = None;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let weak = install_builtin_source(&mut state);
        installed = Some(weak.clone());
        let verifier = weak.upgrade().unwrap().owner_installation_verifier().unwrap();
        let claim = verifier.current_claim().expect("actual installed Source claim");
        assert!(verifier.validate(&claim).is_ok());
        assert!(weak.upgrade().unwrap().native_author_snapshot_current());
        let delivery = state.active_audio_delivery_evidence().expect("actual delivery mapping");
        let binding = state
            .current_audio_playback_author_binding()
            .expect("actual compiled audible binding")
            .expect("active Program Output");
        let engine = state.playback_engine.snapshot();
        let playback = state.audio_playback_snapshot();
        let session = state.authoring_session_id().unwrap();
        let sequence = state.active_sequence_id().unwrap();
        let author_generation = state.authoring.as_ref().unwrap().author_generation();
        let history = state.authoring.as_ref().unwrap().history().diagnostics();
        assert_ne!(
            state.active_sequence().unwrap().name,
            "renamed Idle Program"
        );
        assert_eq!(engine.state, TransportState::Paused);
        assert_eq!(state.current_frame(), 0);
        assert_eq!(playback.in_flight, 0);
        assert_eq!(playback.next_start_sample, 0);
        assert_eq!(output.lock().queued, 0);

        state
            .commit_active_sequence_edit("rename Idle Sequence", |sequence| {
                sequence.name = "renamed Idle Program".to_owned();
                Ok(())
            })
            .expect("one original metadata transaction");

        let author = state.authoring.as_ref().unwrap();
        let committed_history = author.history().diagnostics();
        assert_eq!(state.authoring_session_id(), Some(session));
        assert_eq!(state.active_sequence_id(), Some(sequence));
        assert_eq!(
            author.author_generation().get(),
            author_generation.get() + 1
        );
        assert_eq!(committed_history.undo_entries, history.undo_entries + 1);
        assert_eq!(committed_history.redo_entries, 0);
        assert_eq!(committed_history.pending_entries, 0);
        assert_eq!(
            state.active_sequence().unwrap().name,
            "renamed Idle Program"
        );
        assert_eq!(
            state.current_audio_playback_author_binding().unwrap().as_ref(),
            Some(&binding),
            "metadata leaves the actual audible closure unchanged"
        );
        assert_eq!(state.audio_playback_author_binding.as_ref(), Some(&binding));
        assert_eq!(state.playback_engine.snapshot(), engine);
        assert_eq!(state.current_frame(), 0);
        assert!(!state.is_playing());
        assert!(state.audio_playback.native_editor_source_available());
        assert!(state
            .native_audio_renderer
            .as_ref()
            .is_some_and(|current| { std::sync::Weak::ptr_eq(current, &weak) }));
        assert!(
            verifier.validate(&claim).is_ok(),
            "the original claim stays current"
        );
        assert!(
            weak.upgrade().unwrap().native_author_snapshot_current(),
            "the retained Runtime accepts the new author generation without replacing DSP"
        );
        assert_eq!(state.active_audio_delivery_evidence(), Some(delivery));
        assert_eq!(
            state.audio_playback_snapshot().generation,
            playback.generation
        );
        assert_eq!(state.audio_playback_snapshot().in_flight, 0);
        assert_eq!(state.audio_playback_snapshot().next_start_sample, 0);
        assert_eq!(output.lock().queued, 0);
    }));
    let cleanup = state.shutdown_for_endurance(Instant::now() + Duration::from_secs(2));
    assert!(
        cleanup.all_resources_released(),
        "AUTHOR_AUDIO_RECONCILIATION_CLEANUP_HOLD: {cleanup:?}"
    );
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
    assert!(installed.unwrap().upgrade().is_none());
}

#[test]
fn pending_project_close_refuses_nonempty_history_before_transport_or_author_mutation() {
    for redo in [false, true] {
        let (mut state, output) = available_state();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            state
                .commit_active_sequence_edit("seed history lifecycle control", |sequence| {
                    sequence.name = "history before pending Close".to_owned();
                    Ok(())
                })
                .expect("one real metadata history entry");
            if redo {
                assert!(state.undo_timeline().expect("ordinary public Undo seeds Redo"));
            }
            let history = state.authoring.as_ref().unwrap().history().diagnostics();
            assert_eq!(history.undo_entries, usize::from(!redo));
            assert_eq!(history.redo_entries, usize::from(redo));
            assert_eq!(history.pending_entries, 0);
            assert!(!state.audio_playback.native_editor_source_available());
            assert!(state.native_audio_renderer.is_none());
            assert!(state.active_audio_delivery_evidence().is_none());
            assert!(state.begin_project_close().expect("original NoSource Close admission"));
            assert!(state.pending_project_close.is_some());
            assert!(
                !state.project_close_awaiting_audio(),
                "NoSource enters persistence Quiescing without a Media close gate"
            );
            assert!(state.project_lifecycle_blocks_actions());
            let session = state.authoring_session_id().unwrap();
            let author_generation = state.authoring.as_ref().unwrap().author_generation();
            let document = serde_json::to_value(state.authoring.as_ref().unwrap().document())
                .expect("complete retained author document");
            let engine = state.playback_engine.snapshot();
            let playback = state.audio_playback_snapshot();
            assert_eq!(playback.in_flight, 0);
            assert_eq!(playback.next_start_sample, 0);
            assert_eq!(output.lock().queued, 0);

            let action = if redo {
                "redo_timeline"
            } else {
                "undo_timeline"
            };
            let error = if redo {
                state.redo_timeline()
            } else {
                state.undo_timeline()
            }
            .expect_err("nonempty public history must respect Project lifecycle admission");
            assert!(
                matches!(&error,
                    mondrian_core::MondrianError::ActionNotExecuted { action: actual, reason }
                    if actual == action
                        && reason == "Project lifecycle must settle before history restore"),
                "unexpected {action} refusal: {error:?}"
            );
            assert_eq!(state.authoring_session_id(), Some(session));
            assert_eq!(
                state.authoring.as_ref().unwrap().author_generation(),
                author_generation
            );
            assert_eq!(
                state.authoring.as_ref().unwrap().history().diagnostics(),
                history
            );
            assert_eq!(
                serde_json::to_value(state.authoring.as_ref().unwrap().document()).unwrap(),
                document
            );
            assert_eq!(state.playback_engine.snapshot(), engine);
            assert_eq!(
                state.audio_playback_snapshot().generation,
                playback.generation
            );
            assert_eq!(state.audio_playback_snapshot().in_flight, 0);
            assert_eq!(state.audio_playback_snapshot().next_start_sample, 0);
            assert_eq!(output.lock().queued, 0);
            assert!(!state.audio_playback.native_editor_source_available());
            assert!(state.native_audio_renderer.is_none());
            assert!(state.active_audio_delivery_evidence().is_none());
            assert!(state.pending_project_close.is_some());
            assert!(!state.project_close_awaiting_audio());
            assert!(state.project_close_fault.is_none());
        }));
        let cleanup = state.shutdown_for_endurance(Instant::now() + Duration::from_secs(2));
        assert!(
            cleanup.all_resources_released(),
            "HISTORY_LIFECYCLE_GUARD_CLEANUP_HOLD: redo={redo}; {cleanup:?}"
        );
        if let Err(panic) = result {
            std::panic::resume_unwind(panic);
        }
    }
}

#[test]
fn project_snapshot_commit_preserves_pending_native_hold_and_reports_prepare_refusal() {
    let (mut state, output, required, handled_at) = native_hold_actual_required(true, false, false);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        state
            .handle_audio_playback_event(required, handled_at)
            .expect("original pending native control event");
        state.reanchor_playback_observation_projection(Instant::now());
        let engine = state.playback_engine.snapshot();
        let ticket = state.playback_engine.native_audio_control_hold_ticket();
        let playback = state.audio_playback_snapshot();
        let hold_generation = state.audio_playback.native_control_hold_generation();
        let reprepare_generation = state.audio_playback.native_reprepare_pending_generation();
        let binding = state.current_audio_playback_author_binding().expect("old audible closure");
        assert_eq!(
            state.audio_playback_author_binding.as_ref(),
            binding.as_ref()
        );
        let session = state.authoring_session_id().unwrap();
        let sequence = state.active_sequence_id().unwrap();
        let author_generation = state.authoring.as_ref().unwrap().author_generation();
        let history = state.authoring.as_ref().unwrap().history().diagnostics();
        let document = serde_json::to_value(state.authoring.as_ref().unwrap().document()).unwrap();
        let output_facts = {
            let owned = output.lock();
            (
                owned.snapshot,
                owned.revision,
                owned.acknowledged,
                owned.queued,
                owned.auto_acknowledge,
            )
        };
        assert_eq!(engine.state, TransportState::HoldingForNativeAudioControl);
        assert!(ticket.is_some());
        assert_eq!(hold_generation, Some(playback.generation));
        assert_eq!(reprepare_generation, Some(playback.generation));
        assert_eq!(
            playback.state,
            mondrian_media::AudioPlaybackState::RepreparePending
        );
        assert!(state.audio_playback.native_editor_source_available());
        assert!(state.native_audio_renderer.is_none());
        assert_ne!(
            output_facts.1, output_facts.2,
            "physical output retirement is outstanding"
        );
        assert_eq!(output_facts.3, 0);
        assert!(!output_facts.4);
        assert!(state
            .playback_engine
            .next_wake(state.playback_engine.monotonic_high_water())
            .expect("original output retirement wake")
            .is_some());
        assert_eq!(
            state.active_sequence().unwrap().audio_program.outputs[0].strip.fader_db,
            0.0
        );

        let before = state.authoring.as_ref().unwrap().document().clone();
        let mut after = before.clone();
        after
            .sequences
            .sequence_mut(sequence)
            .expect("actual active Sequence in the Project candidate")
            .audio_program
            .outputs[0]
            .strip
            .fader_db = -6.0;
        state
            .commit_project_snapshot_command("project snapshot during native hold", before, after)
            .expect("author commit succeeds before execution preparation is refused");

        let author = state.authoring.as_ref().unwrap();
        let committed_history = author.history().diagnostics();
        assert_eq!(state.authoring_session_id(), Some(session));
        assert_eq!(state.active_sequence_id(), Some(sequence));
        assert_eq!(
            author.author_generation().get(),
            author_generation.get() + 1
        );
        assert_eq!(committed_history.undo_entries, history.undo_entries + 1);
        assert_eq!(committed_history.redo_entries, 0);
        assert_eq!(committed_history.pending_entries, 0);
        assert_ne!(serde_json::to_value(author.document()).unwrap(), document);
        assert_eq!(
            state.active_sequence().unwrap().audio_program.outputs[0].strip.fader_db,
            -6.0
        );
        assert_ne!(
            state.current_audio_playback_author_binding().unwrap(),
            binding,
            "the Project snapshot transaction really changes the compiled audible closure"
        );
        assert_eq!(
            state.audio_playback_author_binding.as_ref(),
            binding.as_ref(),
            "a refused replacement does not rebind the retained Source to new author state"
        );
        assert_eq!(state.playback_engine.snapshot(), engine);
        assert_eq!(
            state.playback_engine.native_audio_control_hold_ticket(),
            ticket
        );
        assert_eq!(state.audio_playback_snapshot(), playback);
        assert_eq!(
            state.audio_playback.native_control_hold_generation(),
            hold_generation
        );
        assert_eq!(
            state.audio_playback.native_reprepare_pending_generation(),
            reprepare_generation
        );
        // This fixture exposes real Media Source occupancy and hold custody,
        // not a native Runtime verifier or a Timeline Source Arc.
        assert!(state.audio_playback.native_editor_source_available());
        assert!(state.native_audio_renderer.is_none());
        let current_output_facts = {
            let owned = output.lock();
            (
                owned.snapshot,
                owned.revision,
                owned.acknowledged,
                owned.queued,
                owned.auto_acknowledge,
            )
        };
        assert_eq!(current_output_facts, output_facts);
        assert!(state
            .playback_engine
            .next_wake(state.playback_engine.monotonic_high_water())
            .expect("the same unacknowledged output retirement remains pending")
            .is_some());
        let refusal = mondrian_core::MondrianError::ActionNotExecuted {
            action: "authoring_commit".to_owned(),
            reason: "native author or editor work must settle before audio Source replacement"
                .to_owned(),
        };
        let status = AppMessage::new("status-audio-prepare-failed")
            .with_text("error", format!("Authoring committed; {refusal}"));
        assert_eq!(state.status_hint(), Some(&(status, true)));
    }));
    // Target custody facts above precede explicit teardown. The fixture has no
    // device worker or native consumer; teardown does not manufacture their Ack.
    let deadline = Instant::now() + Duration::from_secs(2);
    let pause = state.pause();
    let audio = state.shutdown_audio_playback_until(deadline);
    let cleanup = state.shutdown_for_endurance(deadline);
    assert!(
        pause.is_ok() && audio.all_workers_terminated() && cleanup.all_resources_released(),
        "NATIVE_HOLD_AUTHOR_CONTROL_CLEANUP_HOLD: target_passed={}; pause={pause:?}; audio={audio:?}; app={cleanup:?}",
        result.is_ok()
    );
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}
