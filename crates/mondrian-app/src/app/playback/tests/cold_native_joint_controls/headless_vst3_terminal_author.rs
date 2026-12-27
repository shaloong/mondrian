//! Two real owned VST3 prefixes share one App author group and Media Source.
//! Each real four-frame Preroll window triggers mode13; output never activates.
//! This qualifies joint author custody, not PCM samples or a physical device.
use super::native_author_test_support::{
    assert_export_refuses_pending_native_audio, initialize_nonzero_audio,
    prepare_app_native_control_with_instance, ColdNativeControl,
};
use super::*;
use mondrian_core::{
    AutomationSegmentInterpolation, ExactAutomationCurve, ExactAutomationKeyframe,
    ExecutionCancellationToken, NativeAudioAuthorCallback, NativeAudioAuthorCompletion,
    NativeAudioAuthorProposal, NativeAudioEditorControlIntent as Intent,
    NativeAudioEditorControlOutcome as Outcome, NativeAudioEditorControlRefusal as EditorRefusal,
    NativeAudioEditorTarget, NativeAudioParameterRescanKind, ParameterId,
};
use mondrian_media::{
    AudioPcmNativeAuthorHandoffRefusal as AuthorRefusal,
    AudioPcmNativeAuthorTerminalBatchStatus as Status, AudioPcmRenderer,
};
use std::collections::BTreeMap;

const CLASS: &str = "61921CF43A2B4A68AE5AE08241D85E22";
const BLOCK_FRAMES: usize = 4;
const GAIN_VALUES: [f64; 2] = [0.75, 0.5];

// The existing initial-values fixture state, identical to Audio's mode13 input.
// This constructs only owned native bytes; it never constructs a proposal/lease.
fn initial_mode13() -> Vec<u8> {
    let mut native = b"MIV1".to_vec();
    native.extend_from_slice(&1_u32.to_le_bytes());
    native.extend_from_slice(&0.375_f64.to_le_bytes());
    native.extend_from_slice(&13_u32.to_le_bytes());
    let mut state = b"VST3HOST_STATE\0\0".to_vec();
    for word in [1_u32, 20, 20] {
        state.extend_from_slice(&word.to_le_bytes());
    }
    state.extend_from_slice(&native);
    state.extend_from_slice(&native);
    state
}

fn actual_rescan(proposal: &NativeAudioAuthorProposal, gain: &ParameterId, expected: f64) -> u32 {
    assert!(proposal.terminal());
    assert_eq!(
        proposal.completion(),
        NativeAudioAuthorCompletion::CoherentConfiguration
    );
    assert_eq!(
        (proposal.open_parameter_edits(), proposal.group_depth()),
        (0, 0)
    );
    let [NativeAudioAuthorCallback::ParameterValuesRescanned { kind, values }] =
        proposal.callbacks()
    else {
        panic!("one actual controller rescan, not a fabricated author update");
    };
    assert_eq!(*kind, NativeAudioParameterRescanKind::Values);
    assert_eq!(values.as_slice(), [(gain.clone(), expected.to_bits())]);
    let state = proposal
        .state()
        .expect("actual same-instance component/controller save")
        .as_slice();
    assert_eq!(state.len(), 28 + 24 + 44);
    assert_eq!(&state[..16], b"VST3HOST_STATE\0\0");
    for (at, expected) in [(16, 1_u32), (20, 24), (24, 44)] {
        assert_eq!(&state[at..at + 4], &expected.to_le_bytes());
    }
    let mut native = b"MIV1".to_vec();
    native.extend_from_slice(&1_u32.to_le_bytes());
    native.extend_from_slice(&expected.to_le_bytes());
    native.extend_from_slice(&13_u32.to_le_bytes());
    assert_eq!(&state[28..48], native.as_slice());
    assert_eq!(&state[52..72], native.as_slice());
    let process_calls = u32::from_le_bytes(state[48..52].try_into().unwrap());
    assert!(
        process_calls >= 2,
        "actual PCM plus the original zero-sample author bridge"
    );
    assert_eq!(
        &state[92..96],
        &0_u32.to_le_bytes(),
        "no wrong-thread controller operation"
    );
    process_calls
}

#[test]
#[ignore = "current normal Product and owned initial-values mode13 plugin; two real App terminal owners, software Preroll only, no PCM-sample/GUI/device qualification"]
fn app_vst3_peer_terminal_author_publishes_one_frontier_and_closes_same_source() {
    run_terminal_frontiers(1);
}

#[test]
#[ignore = "current normal Product and owned initial-values mode13 plugin; two successive real dual-owner App frontiers, software Media Preroll authority only, no PCM-sample/Engine-clock/device qualification"]
fn app_vst3_successive_terminal_frontiers_preserve_same_source_and_native_objects() {
    run_terminal_frontiers(2);
}

fn run_terminal_frontiers(frontier_count: usize) {
    assert!((1..=GAIN_VALUES.len()).contains(&frontier_count));
    let deadline = Instant::now() + Duration::from_secs(30);
    let material = |name| {
        let path = std::path::PathBuf::from(
            std::env::var_os(name).expect("explicit current native material"),
        );
        assert!(path.is_absolute() && path.is_file());
        path
    };
    let helper = material("MONDRIAN_VST3_TEST_HELPER");
    let library = material("MONDRIAN_VST3_INITIAL_VALUES_TEST_PLUGIN");
    let clap = Arc::new(
        mondrian_audio::InstalledClapAudioProcessorSpecResolver::new(helper.clone()).unwrap(),
    );
    let vst3 =
        Arc::new(mondrian_audio::InstalledVst3AudioProcessorSpecResolver::new(helper).unwrap());
    assert!(vst3
        .install_plugin(library)
        .expect("actual owned catalog")
        .iter()
        .any(|descriptor| descriptor.class_id == CLASS));
    let config = mondrian_media::AudioPlaybackConfig {
        sample_rate: audio_anchor(0).rate().hz(),
        chunk_frames: BLOCK_FRAMES,
        preroll_frames: BLOCK_FRAMES,
        high_watermark_frames: BLOCK_FRAMES,
        max_in_flight: 1,
        ..mondrian_media::AudioPlaybackConfig::product_default()
    };
    let render = mondrian_audio::AudioRenderContract {
        sample_rate: config.sample_rate,
        channel_layout: config.channel_layout,
        max_block_frames: config.chunk_frames,
        processing_mode: mondrian_audio::AudioProcessingMode::Realtime,
        processor_session_scratch_budget_bytes:
            mondrian_audio::AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
        public_output_lookahead_budget_frames:
            mondrian_audio::AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
        compensation_delay_scratch_budget_bytes:
            mondrian_audio::AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
    };
    let gain = ParameterId::new_static("vst3.param.0");
    let mut instances = Vec::with_capacity(2);
    let mut authored_curves = BTreeMap::new();
    for _ in 0..2 {
        let seed = initial_mode13();
        let mut instance = vst3
            .create_instance(CLASS, render, Some(seed.clone()))
            .expect("independent real initial-values instance");
        assert_eq!(instance.parameters.len(), 1);
        assert_eq!(
            instance.opaque_state.as_ref().unwrap().as_slice(),
            seed.as_slice()
        );
        assert!(!instance.bypassed);
        let mut curve = ExactAutomationCurve::new(gain.clone(), GAIN_VALUES[0]).unwrap();
        if frontier_count > 1 {
            // Mode 13 requests a rescan when a new value reaches its control
            // setter. Supply a real step at the second PCM boundary.
            let mut first = ExactAutomationKeyframe::linear(TimelineTime::ZERO, GAIN_VALUES[0]);
            first.interpolation_to_next = AutomationSegmentInterpolation::Hold;
            let boundary = TimelineTime::new(
                i64::try_from(BLOCK_FRAMES).unwrap(),
                i64::from(config.sample_rate),
            )
            .unwrap();
            curve.set_keyframe(first).unwrap();
            curve
                .set_keyframe(ExactAutomationKeyframe::linear(boundary, GAIN_VALUES[1]))
                .unwrap();
        }
        authored_curves.insert(instance.id, curve.clone());
        instance.set_parameter_automation(curve).unwrap();
        instances.push(instance);
    }
    let second = instances.pop().unwrap();
    let first = instances.pop().unwrap();
    let ids = [first.id, second.id];
    assert_ne!(
        ids[0], ids[1],
        "two actual catalog creations, not cloned author IDs"
    );
    let ColdNativeControl { mut state, _directory, output, renderer: weak } =
        prepare_app_native_control_with_instance(
            clap,
            vst3,
            config,
            first,
            move |sequence, assets, root| {
                sequence.audio_program.outputs[0].strip.pre_fader.processors.push(second);
                initialize_nonzero_audio(sequence, assets, root);
            },
        );
    let mut installed_verifier = None;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        assert!(state.native_audio_editor.is_none());
        assert!(state.active_sequence().unwrap().audio_program.note_lanes.is_empty());
        let erased: std::sync::Weak<dyn AudioPcmRenderer> = weak.clone();
        assert!(state.audio_playback.matches_source_weak(&erased));
        let renderer = weak.upgrade().expect("actual installed same Timeline Source");
        let generation = state.audio_playback_snapshot().generation;
        let author_session = state.authoring.as_ref().unwrap().session_id();
        let starting_author_generation = state.authoring.as_ref().unwrap().author_generation();
        let starting_history = state.authoring.as_ref().unwrap().history().diagnostics();
        let sequence = state.active_sequence_id().unwrap();
        let mut renderer_id = None;
        let mut objects = BTreeMap::new();
        let mut parameter_targets = BTreeMap::new();
        let mut previous_members: BTreeMap<_, NativeAudioAuthorProposal> = BTreeMap::new();
        let mut previous_targets: BTreeMap<_, NativeAudioEditorTarget> = BTreeMap::new();
        let mut total_prepared = 0;
        let mut total_acknowledged = 0;
        let mut total_finished = 0;
        for (frontier, &expected_gain) in GAIN_VALUES[..frontier_count].iter().enumerate() {
            // The next authority is an explicit software Media Preroll request.
            // It is not Engine/device time or output consumption: keeping the
            // first four frames queued admits only the next real Continue window.
            // Never insert Idle, Suspend, clear, or a second Enter between batches.
            let authority = audio_anchor(i64::try_from(frontier * BLOCK_FRAMES).unwrap());
            let expected_frames = (frontier + 1) * BLOCK_FRAMES;
            let expected_end = i64::try_from(expected_frames).unwrap();
            let original_verifier = renderer.owner_installation_verifier().unwrap();
            let original_claim = original_verifier.current_claim().unwrap();
            original_verifier.validate(&original_claim).unwrap();
            installed_verifier = Some(original_verifier.clone());
            let author_generation = state.authoring.as_ref().unwrap().author_generation();
            let original_document =
                serde_json::to_value(state.authoring.as_ref().unwrap().document()).unwrap();
            let initial_history = state.authoring.as_ref().unwrap().history().diagnostics();
            if frontier != 0 {
                assert_eq!(previous_targets.len(), 2);
                for target in previous_targets.values() {
                    assert_eq!(target.installed_generation, original_claim.generation());
                    assert_eq!(parameter_targets[&target.instance], *target);
                }
                renderer
                    .validate_native_author_source_closed(&ExecutionCancellationToken::new())
                    .expect("the complete previous frontier is closed before the next Preroll");
            }
            let mut members: BTreeMap<_, NativeAudioAuthorProposal> = BTreeMap::new();
            let mut new_targets: BTreeMap<_, NativeAudioEditorTarget> = BTreeMap::new();
            let mut new_generation = None;
            let mut prepared_count = 0_usize;
            let mut acknowledged_count = 0_usize;
            let mut finished_count = 0_usize;
            let mut priming = frontier != 0;
            loop {
                assert!(
                    Instant::now() < deadline,
                    "joint App terminal author did not close within 30s: batch={}, \
                     priming={priming}, wanted_frames={expected_frames}, \
                     proposals={}, prepared={prepared_count}, acknowledged={acknowledged_count}, \
                     finished={finished_count}, rebound={}, playback={:?}",
                    frontier + 1,
                    members.len(),
                    new_targets.len(),
                    state.audio_playback_snapshot(),
                );
                assert!(state.native_audio_editor.is_none());
                assert!(state.audio_playback.matches_source_weak(&erased));
                let mode = if priming {
                    AudioPlaybackMode::Preroll
                } else {
                    AudioPlaybackMode::Idle
                };
                let poll =
                    state.audio_playback.poll(mode, authority).expect("original Media queue poll");
                assert_eq!(poll.snapshot.generation, generation);
                assert!(poll.snapshot.in_flight <= 1);
                assert!(
                    poll.snapshot.next_start_sample <= expected_end,
                    "no PCM request beyond this actual frontier"
                );
                assert!(
                    !poll.snapshot.output.unwrap().active,
                    "no device activation"
                );
                assert!(output.lock().queued <= expected_frames);
                assert_eq!(poll.snapshot.render_generation_recovery_count, 0);
                assert_eq!(poll.snapshot.render_substitution_count, 0);
                for event in poll.events {
                    let mut prepared = false;
                    let mut acknowledged = false;
                    match &event {
                        AudioPlaybackEvent::NativeOwnerBindingsObserved {
                            renderer_id: actual,
                            generation: observed,
                            status,
                        } => {
                            assert_eq!(*observed, generation);
                            assert_eq!(
                                *status,
                                mondrian_media::AudioPcmNativeOwnerBindingStatus::Ready
                            );
                            assert!(renderer_id.is_none_or(|prior| prior == *actual));
                            renderer_id = Some(*actual);
                        }
                        AudioPlaybackEvent::NativeParameterObservationsObserved {
                            renderer_id: actual,
                            generation: observed,
                            observation,
                        } => {
                            assert_eq!(Some(*actual), renderer_id);
                            assert_eq!(*observed, generation);
                            let target = observation.target();
                            assert!(ids.contains(&target.instance));
                            assert_eq!(target.root_plan, target.local_plan);
                            assert_eq!(target.root_session, target.local_session);
                            let object = (
                                observation.process_id().get(),
                                observation.object_serial().get(),
                            );
                            assert_ne!(object.0, std::process::id());
                            if let Some(previous) = objects.insert(target.instance, object) {
                                assert_eq!(
                                    previous, object,
                                    "same native incarnation across joint installation"
                                );
                            }
                            let fact = observation
                                .facts()
                                .iter()
                                .rev()
                                .find(|f| f.parameter == gain)
                                .expect("actual Gain query");
                            if target.installed_generation != original_claim.generation() {
                                assert_eq!(fact.value_bits, Some(expected_gain.to_bits()));
                            }
                            if prepared_count == 0 {
                                original_verifier.validate(&original_claim).unwrap();
                                assert_eq!(
                                    target.installed_generation,
                                    original_claim.generation()
                                );
                            } else if target.installed_generation != original_claim.generation() {
                                let actual = renderer.owner_installation_verifier().unwrap();
                                let claim = actual.current_claim().unwrap();
                                actual.validate(&claim).unwrap();
                                assert_eq!(target.installed_generation, claim.generation());
                                assert!(
                                    new_generation.is_none_or(|prior| prior == claim.generation())
                                );
                                new_generation = Some(claim.generation());
                                let original = members
                                    .get(&target.instance)
                                    .expect("actual original peer")
                                    .target();
                                assert_eq!(target.root_session, original.root_session);
                                assert_eq!(target.local_session, original.local_session);
                                assert_eq!(target.continuity_epoch, original.continuity_epoch);
                                assert_ne!(target.root_plan, original.root_plan);
                                assert_ne!(target.binding, original.binding);
                                if let Some(previous) = new_targets.insert(target.instance, target)
                                {
                                    assert_eq!(previous, target);
                                }
                                installed_verifier = Some(actual);
                            }
                            parameter_targets.insert(target.instance, target);
                        }
                        AudioPlaybackEvent::NativeAuthorProposalObserved {
                            renderer_id: actual,
                            generation: observed,
                            proposal,
                        } => {
                            assert!(
                                priming,
                                "mode13 must not be replaced with a fabricated startup callback"
                            );
                            assert_eq!(Some(*actual), renderer_id);
                            assert_eq!(*observed, generation);
                            assert_eq!(proposal.sequence(), sequence);
                            let target = proposal.target();
                            assert!(ids.contains(&target.instance));
                            assert!(objects.contains_key(&target.instance));
                            assert_eq!(target.root_plan, target.local_plan);
                            assert_eq!(target.root_session, target.local_session);
                            assert_eq!(target.installed_generation, original_claim.generation());
                            assert!(target.continuity_epoch.is_some());
                            let process_calls = actual_rescan(proposal, &gain, expected_gain);
                            if let Some(previous) = previous_members.get(&target.instance) {
                                assert_eq!(
                                    target, previous_targets[&target.instance],
                                    "the second prefix starts at the first actual post-Ack target"
                                );
                                assert!(!previous.same_retained_proposal(proposal));
                                assert!(proposal.revision() > previous.revision());
                                assert!(
                                    process_calls
                                        > actual_rescan(previous, &gain, GAIN_VALUES[frontier - 1]),
                                    "the second value comes from a later native process/save"
                                );
                            }
                            if let Some(previous) = members.get(&target.instance) {
                                assert!(previous.same_retained_proposal(proposal));
                            } else {
                                assert_eq!(
                                    prepared_count, 0,
                                    "no late peer silently joins a published frontier"
                                );
                                // Author delivery suppresses optional presentation
                                // queries. The cold DTO authenticates the object, not
                                // a future Enter binding/epoch. The actual proposal
                                // is projected from that Hosted owner after PCM.
                                let cold = parameter_targets.get(&target.instance).unwrap();
                                assert_eq!(target.root_plan, cold.root_plan);
                                assert_eq!(target.root_session, cold.root_session);
                                assert_eq!(target.local_session, cold.local_session);
                                assert_eq!(target.installed_generation, cold.installed_generation);
                                members.insert(target.instance, proposal.as_ref().clone());
                            }
                        }
                        AudioPlaybackEvent::NativeAuthorTerminalBatchPrepared {
                            renderer_id: actual,
                            generation: observed,
                            proposal,
                            ..
                        } => {
                            assert_eq!(Some(*actual), renderer_id);
                            assert_eq!(*observed, generation);
                            assert_eq!(
                                members.len(),
                                2,
                                "actual preparation covers both retained native peers"
                            );
                            assert!(members.values().any(|p| p.same_retained_proposal(proposal)));
                            assert!(state
                                .authoring
                                .as_ref()
                                .unwrap()
                                .has_pending_native_authoring());
                            assert_export_refuses_pending_native_audio(&mut state);
                            assert_eq!(
                                serde_json::to_value(state.authoring.as_ref().unwrap().document())
                                    .unwrap(),
                                original_document
                            );
                            assert_eq!(
                                state.authoring.as_ref().unwrap().author_generation(),
                                author_generation
                            );
                            prepared_count += 1;
                            assert_eq!(prepared_count, 1);
                            prepared = true;
                        }
                        AudioPlaybackEvent::NativeAuthorTerminalBatchObserved {
                            renderer_id: actual,
                            generation: observed,
                            proposal,
                            status,
                            ..
                        } => {
                            assert_eq!(Some(*actual), renderer_id);
                            assert_eq!(*observed, generation);
                            assert!(members.values().any(|p| p.same_retained_proposal(proposal)));
                            match status {
                                Status::Refused(AuthorRefusal::AuthorStatePending)
                                    if prepared_count == 0 =>
                                {
                                    // Missing/unpolled peer is an expected failed attempt.
                                    // It must not publish one member or erase the real group.
                                    assert_eq!(
                                        serde_json::to_value(
                                            state.authoring.as_ref().unwrap().document()
                                        )
                                        .unwrap(),
                                        original_document
                                    );
                                    assert_eq!(
                                        state.authoring.as_ref().unwrap().author_generation(),
                                        author_generation
                                    );
                                }
                                Status::Acknowledged { target }
                                | Status::InstalledAwaitingAcknowledgement { target } => {
                                    assert_eq!(prepared_count, 1);
                                    let original = members.get(&target.instance).unwrap().target();
                                    assert_eq!(target.root_session, original.root_session);
                                    assert_eq!(target.local_session, original.local_session);
                                    assert_eq!(target.continuity_epoch, original.continuity_epoch);
                                    assert_ne!(target.root_plan, original.root_plan);
                                    assert_eq!(target.root_plan, target.local_plan);
                                    assert_ne!(target.binding, original.binding);
                                    let actual = renderer.owner_installation_verifier().unwrap();
                                    let claim = actual.current_claim().unwrap();
                                    actual.validate(&claim).unwrap();
                                    assert_ne!(claim.generation(), original_claim.generation());
                                    assert_eq!(target.installed_generation, claim.generation());
                                    assert!(new_generation
                                        .is_none_or(|prior| prior == claim.generation()));
                                    new_generation = Some(claim.generation());
                                    installed_verifier = Some(actual);
                                    if matches!(status, Status::Acknowledged { .. }) {
                                        acknowledged_count += 1;
                                        assert_eq!(
                                            acknowledged_count, 1,
                                            "one all-member Ack outcome"
                                        );
                                        acknowledged = true;
                                    }
                                }
                                other => panic!("joint author operation refused: {other:?}"),
                            }
                        }
                        AudioPlaybackEvent::NativeDiagnosticsObserved {
                            renderer_id: actual,
                            generation: observed,
                            batch,
                        } => {
                            assert_eq!(Some(*actual), renderer_id);
                            assert_eq!(*observed, generation);
                            assert!(!batch.loss().incomplete());
                        }
                        other => panic!("joint NoGUI control admitted unexpected event: {other:?}"),
                    }
                    state
                        .handle_audio_playback_event(event, Instant::now())
                        .expect("original App event dispatcher");
                    let author = state.authoring.as_ref().unwrap();
                    assert_eq!(author.session_id(), author_session);
                    assert!(state.native_audio_editor.is_none());
                    if prepared {
                        assert_eq!(
                            author.author_generation().get(),
                            author_generation.get().checked_add(1).unwrap()
                        );
                        assert_eq!(
                            author.history().diagnostics().undo_entries,
                            initial_history.undo_entries + 1
                        );
                        assert!(
                            author.has_pending_native_authoring(),
                            "accepted Document still waits for native Acks"
                        );
                        for id in ids {
                            let current = state.active_sequence().unwrap().audio_program.outputs[0]
                                .strip
                                .pre_fader
                                .processors
                                .iter()
                                .find(|p| p.id == id)
                                .unwrap();
                            assert_eq!(
                                current.parameters[&gain].automation.as_ref(),
                                Some(&authored_curves[&id]),
                                "a native value refresh preserves the authored curve"
                            );
                            assert_eq!(
                                current.opaque_state.as_ref().unwrap().as_slice(),
                                members[&id].state().unwrap().as_slice()
                            );
                        }
                    } else if prepared_count == 0 {
                        assert_eq!(author.author_generation(), author_generation);
                        assert_eq!(author.history().diagnostics(), initial_history);
                    } else {
                        assert_eq!(
                            author.author_generation().get(),
                            author_generation.get().checked_add(1).unwrap()
                        );
                        assert_eq!(
                            author.history().diagnostics().undo_entries,
                            initial_history.undo_entries + 1
                        );
                    }
                    if acknowledged {
                        assert!(!author.has_pending_native_authoring());
                        finished_count += 1;
                        assert_eq!(finished_count, 1);
                    }
                    assert!(
                        Instant::now() < deadline,
                        "original event handler exceeded total work budget"
                    );
                }
                // This is the existing shared pump's retry tail, not a second
                // candidate/installation driver. Busy retirement custody may persist.
                state
                    .retry_native_audio_terminal_author(std::time::Instant::now)
                    .expect("original retained-work retry");
                if !priming && renderer_id.is_some() && objects.len() == 2 {
                    assert_ne!(
                        objects[&ids[0]].0, objects[&ids[1]].0,
                        "independent native children"
                    );
                    renderer
                        .validate_native_author_source_closed(&ExecutionCancellationToken::new())
                        .expect("actual cold frontier is closed before its first PCM");
                    assert_eq!(output.lock().queued, 0);
                    priming = true;
                }
                if acknowledged_count == 1 && new_targets.len() == 2 {
                    assert_eq!(prepared_count, 1);
                    assert_eq!(finished_count, 1);
                    assert_eq!(members.len(), 2);
                    assert_eq!(
                        output.lock().queued,
                        expected_frames,
                        "complete Preroll windows remain queued without fabricated consumption"
                    );
                    let snapshot = state.audio_playback_snapshot();
                    assert_eq!(snapshot.in_flight, 0);
                    assert_eq!(snapshot.next_start_sample, expected_end);
                    assert_eq!(snapshot.generation, generation);
                    assert!(!snapshot.output.unwrap().active);
                    assert_eq!(
                        new_targets[&ids[0]].root_plan,
                        new_targets[&ids[1]].root_plan
                    );
                    assert_eq!(
                        new_targets[&ids[0]].installed_generation,
                        new_targets[&ids[1]].installed_generation
                    );
                    assert_ne!(new_generation, Some(original_claim.generation()));
                    let author = state.authoring.as_ref().unwrap();
                    assert!(!author.has_pending_native_authoring());
                    assert_eq!(
                        author.history().diagnostics().pending_entries,
                        initial_history.pending_entries
                    );
                    renderer
                        .validate_native_author_source_closed(&ExecutionCancellationToken::new())
                        .expect("all actual retained prefixes acknowledged on the complete Root");
                    for original in members.values() {
                        assert!(matches!(
                            renderer
                                .control_native_editor(
                                    Intent::Close { target: original.target() },
                                    &ExecutionCancellationToken::new()
                                )
                                .unwrap(),
                            Outcome::Refused(EditorRefusal::NotInstalled)
                        ));
                    }
                    assert!(Instant::now() < deadline);
                    break;
                }
                std::thread::yield_now();
            }
            total_prepared += prepared_count;
            total_acknowledged += acknowledged_count;
            total_finished += finished_count;
            previous_members = members;
            previous_targets = new_targets;
        }
        assert_eq!(total_prepared, frontier_count);
        assert_eq!(total_acknowledged, frontier_count);
        assert_eq!(total_finished, frontier_count);
        let author = state.authoring.as_ref().unwrap();
        assert_eq!(author.session_id(), author_session);
        assert_eq!(
            author.author_generation().get(),
            starting_author_generation
                .get()
                .checked_add(u64::try_from(frontier_count).unwrap())
                .unwrap()
        );
        assert_eq!(
            author.history().diagnostics().undo_entries,
            starting_history.undo_entries + frontier_count
        );
        assert!(!author.has_pending_native_authoring());
        assert_eq!(state.audio_playback_snapshot().generation, generation);
        assert!(state.audio_playback.matches_source_weak(&erased));
        assert!(Instant::now() < deadline);
    }));
    let cleanup = state.shutdown_for_endurance(Instant::now() + Duration::from_secs(2));
    let clean = cleanup.all_resources_released()
        && weak.upgrade().is_none()
        && installed_verifier.as_ref().is_none_or(|v| {
            matches!(
                v.current_claim(),
                Err(mondrian_core::AudioOwnerInstallationError::NotInstalled)
            )
        });
    if let Err(payload) = result {
        if !clean {
            eprintln!("joint VST3 author cleanup incomplete: {cleanup:?}");
        }
        std::panic::resume_unwind(payload);
    }
    assert!(clean, "JOINT_VST3_AUTHOR_CLEANUP_HOLD: {cleanup:?}");
}
