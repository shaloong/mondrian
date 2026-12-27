//! Canonical rescan/install/Ack acceptance for a single native audio occurrence.
use super::audio;
use super::native_runtime_owner::{owner, Cursors};
use audio::{
    AudioCompileRequest, AudioProgramRuntime, NativeAudioAuthorProgram,
    NativeAudioParameterHandoffContinuity,
};
use mondrian_core::{
    AudioOwnerInstallationSource, ExecutionCancellationToken, NativeAudioAuthorCallback,
    NativeAudioAuthorCompletion, NativeAudioDiagnosticInsertion, NativeAudioDiagnosticLocation,
    NativeAudioEditorInsertion, NativeAudioEditorOccurrenceOwner,
};
use mondrian_timeline::audio::AudioChannelStripOwner;
use mondrian_timeline::{
    apply_audio_processor_rack_edit, audio_processor_rack, AudioChannelStripRack,
    AudioProcessorRackAddress, AudioProcessorRackEdit, AudioProcessorRackEditRequest,
    NativeAudioAuthorUpdate, NativeAudioParameterWrite, NativeAudioParameterWriteMode, Sequence,
};
use std::sync::Arc;

#[derive(Clone, Copy)]
pub(crate) struct RescanPolicy {
    pub(crate) max_values: usize,
    pub(crate) max_state_bytes: usize,
    pub(crate) allow_nonterminal: bool,
    pub(crate) max_handoffs: usize,
}

// The App's Rescan policy, applied through the original canonical transaction
// and Source installation. A copied proposal never supplies its own Ack.
pub(crate) fn accept_actual_rescans(
    runtime: &mut AudioProgramRuntime,
    sequence: &mut Sequence,
    source: &AudioOwnerInstallationSource,
    expected_object: audio::NativeAudioObjectObservation,
    policy: RescanPolicy,
) -> (usize, usize) {
    accept_actual_rescans_for_owner(runtime, sequence, source, expected_object, policy, owner)
}

/// The same handoff for a selected occurrence in a graph with other
/// processors. The caller identifies the actual current Runtime lease.
pub(crate) fn accept_actual_rescans_for_owner(
    runtime: &mut AudioProgramRuntime,
    sequence: &mut Sequence,
    source: &AudioOwnerInstallationSource,
    expected_object: audio::NativeAudioObjectObservation,
    policy: RescanPolicy,
    current_owner: impl Fn(&AudioProgramRuntime) -> audio::AudioNativeProcessorOwnerLease,
) -> (usize, usize) {
    let cancel = ExecutionCancellationToken::new();
    let timeline = sequence.audio_program.musical_timeline.clone();
    assert_eq!(
        runtime
            .find_resource_session(runtime.resource_root_identity())
            .unwrap()
            .resource_plan()
            .program()
            .musical_timeline(),
        timeline.as_ref()
    );
    let output = sequence.audio_program.outputs[0].id;
    let score = sequence.audio_program.note_lanes.clone();
    let routes = sequence.audio_program.routes.clone();
    let media_window_bytes = runtime.resource_footprint().media_window_bytes;
    let mut rescan_handoffs = 0;
    for handoffs in 0..=policy.max_handoffs {
        let lease = current_owner(runtime);
        let target = lease.editor_target();
        let (address, diagnostic_location, diagnostic_insertion) =
            match (target.owner, target.insertion) {
                (
                    NativeAudioEditorOccurrenceOwner::Track(track_id),
                    NativeAudioEditorInsertion::PreFader,
                ) => (
                    AudioProcessorRackAddress::ChannelStrip {
                        owner: AudioChannelStripOwner::Track { track_id },
                        rack: AudioChannelStripRack::PreFader,
                    },
                    NativeAudioDiagnosticLocation::Track(track_id),
                    NativeAudioDiagnosticInsertion::PreFader,
                ),
                (
                    NativeAudioEditorOccurrenceOwner::Output(output_id),
                    NativeAudioEditorInsertion::PreFader,
                ) => (
                    AudioProcessorRackAddress::ChannelStrip {
                        owner: AudioChannelStripOwner::ProgramOutput { output_id },
                        rack: AudioChannelStripRack::PreFader,
                    },
                    NativeAudioDiagnosticLocation::Output(output_id),
                    NativeAudioDiagnosticInsertion::PreFader,
                ),
                (
                    NativeAudioEditorOccurrenceOwner::Contribution { edit_id, scope_id },
                    NativeAudioEditorInsertion::Scope,
                ) => (
                    AudioProcessorRackAddress::ProcessingScope { scope_id },
                    NativeAudioDiagnosticLocation::Contribution { edit_id, scope_id },
                    NativeAudioDiagnosticInsertion::Scope,
                ),
                other => panic!("unexpected test rack owner or insertion {other:?}"),
            };
        assert_eq!(
            runtime.observe_native_owner_object(lease).unwrap(),
            expected_object
        );
        let batch = runtime
            .poll_native_observations_with_priority(Some(&target), &cancel)
            .expect("actual bounded native poll");
        let [current] = audio_processor_rack(sequence, &address).unwrap().processors.as_ref()
        else {
            panic!("expected a single processor in the observed rack");
        };
        assert_eq!(target.instance, current.id);
        if let Some(batch) = &batch {
            if let Some(parameters) = &batch.parameters {
                assert_eq!(parameters.target(), target);
                assert_eq!(parameters.process_id(), expected_object.process_id());
                assert_eq!(parameters.object_serial(), expected_object.object_serial());
                assert!(parameters.facts().len() <= mondrian_core::NATIVE_AUDIO_PARAMETER_FACTS);
                for fact in parameters.facts() {
                    fact.validate().expect("bounded actual parameter presentation");
                    assert!(fact.revision <= parameters.source_revision());
                    if !current.parameters.contains_key(&fact.parameter) {
                        use clack_extensions::params::ParamInfoFlags;
                        assert!(
                            matches!(
                                current.definition,
                                mondrian_timeline::AudioProcessorDefinitionRef::Clap { .. }
                            ) && fact.author_value_bits.is_none()
                                && fact.info_flags.is_some_and(|flags| {
                                    ParamInfoFlags::from_bits_retain(flags)
                                        .contains(ParamInfoFlags::IS_READONLY)
                                }),
                            "unrecognized native parameter fact: {fact:?}",
                        );
                    }
                }
            }
            if let Some(logs) = &batch.diagnostics {
                assert!(
                    !logs.loss().incomplete(),
                    "native diagnostic loss cannot be ignored"
                );
                let actual = logs.source();
                assert_eq!(actual.process_id, expected_object.process_id());
                assert_eq!(
                    (actual.root_plan, actual.root_session),
                    (target.root_plan, target.root_session)
                );
                assert_eq!(
                    (actual.local_plan, actual.local_session),
                    (target.local_plan, target.local_session)
                );
                assert_eq!(actual.instance, target.instance);
                assert_eq!(actual.location, diagnostic_location);
                assert_eq!(actual.insertion, diagnostic_insertion);
                for record in logs.records() {
                    assert_eq!(
                        record.facts(),
                        mondrian_core::NativeAudioDiagnosticMessageFacts::default(),
                        "incomplete diagnostic record"
                    );
                }
            }
        }
        let Some(proposal) = batch.and_then(|batch| batch.author) else {
            runtime
                .validate_native_author_source_closed(&cancel)
                .expect("no proposal is not proof of a closed Source");
            assert_eq!(
                runtime.observe_native_owner_object(current_owner(runtime)).unwrap(),
                expected_object
            );
            return (handoffs, rescan_handoffs);
        };
        assert!(
            handoffs < policy.max_handoffs,
            "source still has revision {} ({:?}) after {} acknowledged handoffs",
            proposal.revision(),
            proposal.completion(),
            handoffs
        );
        assert_eq!(proposal.target(), target);
        assert_eq!(proposal.sequence(), sequence.id);
        assert!(proposal.revision() > 0);
        assert!(!proposal.callbacks().is_empty());
        assert!(proposal.callbacks().len() <= mondrian_core::NATIVE_AUDIO_AUTHOR_CALLBACKS);
        assert_eq!(proposal.open_parameter_edits(), 0);
        assert_eq!(proposal.group_depth(), 0);
        let state = proposal.state();
        match proposal.completion() {
            NativeAudioAuthorCompletion::Nonterminal if policy.allow_nonterminal => {
                assert!(state.is_none());
            }
            NativeAudioAuthorCompletion::CoherentConfiguration => {
                let state = state.expect("closed actual rescan requires coherent state");
                assert!(!state.is_empty() && state.len() <= policy.max_state_bytes);
            }
            other => panic!("unexpected rescan completion {other:?}"),
        }
        let mut writes = Vec::new();
        let mut scanned = 0usize;
        for callback in proposal.callbacks() {
            match callback {
                NativeAudioAuthorCallback::ParameterValuesRescanned { kind, values } => {
                    scanned = scanned.checked_add(values.len()).expect("bounded rescan sum");
                    assert!(
                        scanned <= policy.max_values,
                        "explicit actual rescan value bound"
                    );
                    assert!(kind.refreshes_values() || values.is_empty());
                    for (id, bits) in values {
                        let parameter = current.parameters.get(id).expect("unknown rescan schema");
                        let value = f64::from_bits(*bits);
                        assert!(value.is_finite());
                        // Match the App: absent references stay absent; keyed
                        // automation stays sole authority. Unknown IDs refuse.
                        if kind.refreshes_values()
                            && parameter
                                .automation
                                .as_ref()
                                .is_some_and(|curve| curve.keyframes.is_empty())
                        {
                            writes.push(
                                NativeAudioParameterWrite {
                                    schema: Box::new(parameter.schema.clone()),
                                    value,
                                    mode: NativeAudioParameterWriteMode::Unkeyed,
                                }
                                .into(),
                            );
                        }
                    }
                }
                NativeAudioAuthorCallback::DirtyChanged(_) => {}
                other => panic!("no canonical policy for actual callback: {other:?}"),
            }
        }
        let request = AudioProcessorRackEditRequest {
            address,
            edit: AudioProcessorRackEdit::SetNativeAuthorState {
                processor_id: current.id,
                expected_definition: current.definition.clone(),
                update: NativeAudioAuthorUpdate {
                    parameters: writes,
                    opaque_state: state.cloned(),
                },
            },
        };
        apply_audio_processor_rack_edit(sequence, &request)
            .expect("atomic actual native-author transaction");
        assert_eq!(sequence.audio_program.musical_timeline, timeline);
        assert_eq!(sequence.audio_program.note_lanes, score);
        assert_eq!(sequence.audio_program.routes, routes);
        assert!(sequence.audio_program.sidechain_routes.is_empty());
        let programs = [NativeAudioAuthorProgram {
            sequence: sequence.id,
            program: Arc::new(
                audio::compile_audio_program(sequence, AudioCompileRequest::program(output))
                    .expect("same canonical output and Note score"),
            ),
        }];
        assert_eq!(programs[0].program.musical_timeline(), timeline.as_ref());
        let mut before = Cursors::default();
        runtime.visit_continuity_evidence(&mut before).unwrap();
        let (registration, destination) = source.register().expect("same Source registration");
        let current_claim = source.current_claim().unwrap().expect("actual installed Source claim");
        let reservation = source.reserve_install(&registration, Some(&current_claim)).unwrap();
        let mut authorization = source.authorize_runtime_installation(reservation).unwrap();
        let mut prepared = runtime
            .prepare_native_author_parameter_handoff(&programs, &proposal, destination, &cancel)
            .expect("original grant and exact native-author handoff");
        let installed = runtime
            .install_native_author_parameter_handoff(&mut prepared, &mut authorization, &cancel)
            .expect("actual Plan/Source installation");
        assert_eq!(
            runtime
                .find_resource_session(runtime.resource_root_identity())
                .unwrap()
                .resource_plan()
                .program()
                .musical_timeline(),
            timeline.as_ref()
        );
        assert_eq!(
            installed.continuity,
            NativeAudioParameterHandoffContinuity::Preserved
        );
        assert_eq!(installed.target.continuity_epoch, target.continuity_epoch);
        assert!(installed.claim.generation() > current_claim.generation());
        assert_eq!(
            source.current_claim().unwrap().unwrap().generation(),
            installed.claim.generation()
        );
        drop(prepared);
        let acknowledged = runtime
            .acknowledge_native_author_parameter_handoff(&proposal, &cancel)
            .expect("Ack only after actual canonical installation");
        assert_eq!(
            acknowledged.continuity,
            NativeAudioParameterHandoffContinuity::Preserved
        );
        assert_eq!(acknowledged.target, installed.target);
        assert_eq!(
            runtime
                .find_resource_session(runtime.resource_root_identity())
                .unwrap()
                .resource_plan()
                .program()
                .musical_timeline(),
            timeline.as_ref()
        );
        assert_eq!(
            acknowledged.claim.generation(),
            installed.claim.generation()
        );
        let fresh = current_owner(runtime);
        assert_eq!(fresh.editor_target(), acknowledged.target);
        assert_eq!(
            acknowledged.target.continuity_epoch,
            target.continuity_epoch
        );
        assert_eq!(
            runtime.observe_native_owner_object(fresh).unwrap(),
            expected_object
        );
        let mut after = Cursors::default();
        runtime.visit_continuity_evidence(&mut after).unwrap();
        assert_eq!(before.sessions.len(), after.sessions.len());
        assert_eq!(before.processors.len(), after.processors.len());
        for (before, after) in before.sessions.iter().zip(&after.sessions) {
            assert_eq!(
                before.state, after.state,
                "handoff must not Enter or advance Session"
            );
            assert_eq!(before.sample_rate, after.sample_rate);
            assert_eq!(
                before.public_output_lookahead_frames,
                after.public_output_lookahead_frames
            );
        }
        for (before, after) in before.processors.iter().zip(&after.processors) {
            assert_eq!(before.occurrence, after.occurrence);
            assert_eq!(
                before.state, after.state,
                "handoff must preserve the actual native input prefix"
            );
        }
        assert_eq!(
            runtime.resource_footprint().media_window_bytes,
            media_window_bytes
        );
        if scanned > 0 {
            rescan_handoffs += 1;
        }
    }
    unreachable!("the final poll returns closed or identifies a pending revision");
}
