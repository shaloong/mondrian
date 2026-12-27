//! A finite public consumer of actual GUI value rescans, using the canonical
//! Sequence edit, Plan/Source installation and only then native acknowledgement.
use mondrian_audio::{
    compile_audio_program, AudioCompileRequest, AudioContinuityEvidenceVisitor,
    AudioExecutionError, AudioProcessorCursorEvidence, AudioProgramRuntime,
    AudioSessionCursorEvidence, NativeAudioAuthorProgram, NativeAudioObjectObservation,
    NativeAudioParameterHandoffContinuity,
};
use mondrian_core::{
    AudioOwnerInstallationSource, ExecutionCancellationToken, NativeAudioAuthorCallback,
    NativeAudioAuthorCompletion, NativeAudioEditorLocator, NativeAudioEditorOccurrenceOwner,
    NativeAudioEditorTarget, NativeAudioParameterCallbackPhase, ParameterId,
};
use mondrian_timeline::{
    apply_audio_processor_rack_edit, audio::AudioChannelStripOwner, AudioChannelStripRack,
    AudioProcessorRackAddress, AudioProcessorRackEdit, AudioProcessorRackEditRequest,
    NativeAudioAuthorUpdate, NativeAudioParameterOperation, NativeAudioParameterWrite,
    NativeAudioParameterWriteMode, Sequence,
};
use std::sync::Arc;

#[derive(Default, Debug, PartialEq)]
pub(super) struct Cursors {
    sessions: Vec<AudioSessionCursorEvidence>,
    processors: Vec<AudioProcessorCursorEvidence>,
}
impl AudioContinuityEvidenceVisitor for Cursors {
    fn session(&mut self, value: AudioSessionCursorEvidence) -> Result<(), AudioExecutionError> {
        self.sessions.push(value);
        Ok(())
    }
    fn processor(
        &mut self,
        value: AudioProcessorCursorEvidence,
    ) -> Result<(), AudioExecutionError> {
        self.processors.push(value);
        Ok(())
    }
}
impl Cursors {
    pub(super) fn observe(runtime: &AudioProgramRuntime) -> Self {
        let mut value = Self::default();
        runtime.visit_continuity_evidence(&mut value).unwrap();
        value
    }
    fn assert_same_progress(&self, after: &Self) {
        assert_eq!(self.sessions.len(), after.sessions.len());
        assert_eq!(self.processors.len(), after.processors.len());
        for (before, after) in self.sessions.iter().zip(&after.sessions) {
            assert_eq!(
                before.state, after.state,
                "handoff cannot enter or advance a Session"
            );
            assert_eq!(before.sample_rate, after.sample_rate);
            assert_eq!(
                before.public_output_lookahead_frames,
                after.public_output_lookahead_frames
            );
        }
        for (before, after) in self.processors.iter().zip(&after.processors) {
            assert_eq!(before.occurrence, after.occurrence);
            assert_eq!(
                before.state, after.state,
                "handoff cannot replay native input"
            );
        }
    }
}

pub(super) struct AuthorConsumer {
    sequence: Sequence,
    source: AudioOwnerInstallationSource,
    locator: NativeAudioEditorLocator,
    pub(super) target: Option<NativeAudioEditorTarget>,
    object: Option<NativeAudioObjectObservation>,
    pub(super) accepts_rescans: bool,
    pub(super) handoffs: usize,
    pub(super) scanned_values: usize,
    editable: Option<ParameterId>,
    pub(super) value_callbacks: usize,
    #[cfg(target_os = "linux")]
    last_value_revision: u64,
    #[cfg(target_os = "linux")]
    coherent_revision: u64,
}
impl AuthorConsumer {
    pub(super) fn new(
        sequence: &Sequence,
        source: AudioOwnerInstallationSource,
        locator: NativeAudioEditorLocator,
        accepts_rescans: bool,
    ) -> Self {
        Self {
            sequence: sequence.clone(),
            source,
            locator,
            target: None,
            object: None,
            accepts_rescans,
            handoffs: 0,
            scanned_values: 0,
            editable: None,
            value_callbacks: 0,
            #[cfg(target_os = "linux")]
            last_value_revision: 0,
            #[cfg(target_os = "linux")]
            coherent_revision: 0,
        }
    }
    pub(super) fn accepts_updates(&self) -> bool {
        self.accepts_rescans || self.editable.is_some()
    }
    pub(super) fn source_closed(
        &mut self,
        runtime: &mut AudioProgramRuntime,
        cancel: &ExecutionCancellationToken,
    ) -> bool {
        match runtime.validate_native_author_source_closed(cancel) {
            Ok(()) => true,
            Err(mondrian_audio::NativeAudioAuthorAdmissionError::Pending { target, reason })
                if self.editable.is_some()
                    && matches!(reason,
                    mondrian_audio::NativeAudioAuthorHoldReason::DspFeedbackPending
                    | mondrian_audio::NativeAudioAuthorHoldReason::PendingCallbacks
                    | mondrian_audio::NativeAudioAuthorHoldReason::PendingParameterObservations
                    | mondrian_audio::NativeAudioAuthorHoldReason::OutstandingDelivery
                    | mondrian_audio::NativeAudioAuthorHoldReason::OpenBoundary) =>
            {
                assert_eq!(
                    Some(*target),
                    self.target,
                    "pending feedback retains the exact owner"
                );
                // Match the App's nonblocking source protocol: keep the exact
                // owner and drive only its original dispatcher/DrainAuthor.
                // Only a later actual Ok proves closure; no PCM is consumed.
                false
            }
            Err(error) => panic!("native GUI source did not close: {error:?}"),
        }
    }
    #[cfg(target_os = "linux")]
    pub(super) fn has_coherent_value(&self) -> bool {
        self.last_value_revision > 0 && self.coherent_revision >= self.last_value_revision
    }
    #[cfg(target_os = "linux")]
    pub(super) fn allow_static_edit(&mut self, parameter: ParameterId) {
        assert!(self.editable.replace(parameter.clone()).is_none());
        let current = &self.sequence.audio_program.outputs[0].strip.pre_fader.processors[0];
        let curve = current.parameters[&parameter].automation.as_ref().unwrap();
        assert!(
            curve.keyframes.is_empty(),
            "this finite GUI case edits an unkeyed reference"
        );
    }
    #[cfg(target_os = "linux")]
    pub(super) fn assert_static_value(&self, parameter: &ParameterId, expected: f64) {
        let current = &self.sequence.audio_program.outputs[0].strip.pre_fader.processors[0];
        let curve = current.parameters[parameter].automation.as_ref().unwrap();
        assert!(curve.keyframes.is_empty());
        assert!(
            (curve.default_value - expected).abs() <= f64::from(f32::EPSILON) * 2.0,
            "actual canonical GUI value {} vs {expected}",
            curve.default_value
        );
    }
    pub(super) fn observe(
        &mut self,
        runtime: &mut AudioProgramRuntime,
        target: NativeAudioEditorTarget,
    ) -> NativeAudioObjectObservation {
        if let Some(current) = self.target {
            assert_eq!(
                current, target,
                "only an installed handoff can change the target"
            );
        }
        let lease = runtime.native_owner_lease(super::address(target)).unwrap();
        let object = runtime.observe_native_owner_object(lease).unwrap();
        assert_ne!(object.process_id().get(), std::process::id());
        assert_eq!(*self.object.get_or_insert(object), object);
        self.target = Some(target);
        object
    }
    pub(super) fn poll(
        &mut self,
        runtime: &mut AudioProgramRuntime,
        cancel: &ExecutionCancellationToken,
    ) -> usize {
        let initial = self.handoffs;
        for _ in 0..4 {
            let batch = runtime.poll_native_observations(cancel).unwrap();
            if let Some(logs) = batch.as_ref().and_then(|batch| batch.diagnostics.as_ref()) {
                assert!(
                    !logs.loss().incomplete(),
                    "native diagnostic loss is not a closed Source"
                );
            }
            let Some(proposal) = batch.and_then(|batch| batch.author) else {
                self.source_closed(runtime, cancel);
                return self.handoffs - initial;
            };
            assert!(
                self.accepts_updates(),
                "this case requires unchanged native author state"
            );
            let old = proposal.target();
            let object = self.observe(runtime, old);
            assert_eq!(proposal.sequence(), self.sequence.id);
            assert_eq!(old.instance, self.locator.instance);
            assert_eq!(old.owner, self.locator.owner);
            assert_eq!(old.insertion, self.locator.insertion);
            assert!(proposal.revision() > 0);
            match proposal.completion() {
                NativeAudioAuthorCompletion::Nonterminal if self.editable.is_some() => {
                    assert!(
                        proposal.state().is_none(),
                        "an open prefix cannot invent opaque state"
                    );
                }
                NativeAudioAuthorCompletion::CoherentConfiguration => {
                    assert_eq!(proposal.open_parameter_edits(), 0);
                    assert_eq!(proposal.group_depth(), 0);
                    assert!(
                        proposal.state().is_some(),
                        "SDK reference has coherent native state"
                    );
                }
                other => panic!("unexpected GUI author completion: {other:?}"),
            }
            assert!(!proposal.callbacks().is_empty());
            let NativeAudioEditorOccurrenceOwner::Output(output_id) = old.owner else {
                panic!("this fixture authors one Output pre-fader occurrence")
            };
            let current = &self.sequence.audio_program.outputs[0].strip.pre_fader.processors[0];
            assert_eq!(current.id, self.locator.instance);
            // This finite consumer supports either native-owned None rescan
            // values or one explicitly selected unkeyed GUI parameter. Keyed
            // recording and execution-time callbacks need their own cases.
            for (id, parameter) in current.parameters.iter() {
                if self.editable.as_ref() == Some(id) {
                    assert!(parameter.automation.as_ref().unwrap().keyframes.is_empty());
                } else if self.editable.is_none() {
                    assert!(parameter.automation.is_none());
                }
            }
            // A selected edit may coexist with other authored references
            // (for example bypass). The full expected-Sequence comparison
            // below requires those other curves to remain exactly unchanged.
            let mut scanned = 0usize;
            let mut parameters: Vec<NativeAudioParameterOperation> = Vec::new();
            for callback in proposal.callbacks() {
                match callback {
                    NativeAudioAuthorCallback::ParameterValuesRescanned { kind, values } => {
                        scanned = scanned.checked_add(values.len()).unwrap();
                        assert!(scanned <= mondrian_core::NATIVE_AUDIO_AUTHOR_RESCAN_VALUES);
                        assert!(kind.refreshes_values() || values.is_empty());
                        for (id, bits) in values {
                            assert!(current.parameters.contains_key(id), "unknown rescan schema");
                            let value = f64::from_bits(*bits);
                            assert!(value.is_finite());
                            // Product policy refreshes an existing unkeyed
                            // reference; it never manufactures a missing one.
                            if kind.refreshes_values() && self.editable.as_ref() == Some(id) {
                                parameters.push(
                                    NativeAudioParameterWrite {
                                        schema: Box::new(current.parameters[id].schema.clone()),
                                        value,
                                        mode: NativeAudioParameterWriteMode::Unkeyed,
                                    }
                                    .into(),
                                );
                            }
                        }
                    }
                    NativeAudioAuthorCallback::Parameter { parameter, phase, value_bits } => {
                        assert_eq!(self.editable.as_ref(), Some(parameter));
                        if *phase == NativeAudioParameterCallbackPhase::Value {
                            let value = value_bits.map(f64::from_bits).unwrap();
                            assert!(value.is_finite());
                            parameters.push(
                                NativeAudioParameterWrite {
                                    schema: Box::new(current.parameters[parameter].schema.clone()),
                                    value,
                                    mode: NativeAudioParameterWriteMode::Unkeyed,
                                }
                                .into(),
                            );
                            self.value_callbacks += 1;
                            #[cfg(target_os = "linux")]
                            {
                                self.last_value_revision = proposal.revision();
                            }
                        } else {
                            assert!(value_bits.is_none());
                        }
                    }
                    NativeAudioAuthorCallback::GroupStarted
                    | NativeAudioAuthorCallback::GroupFinished
                        if self.editable.is_some() => {}
                    NativeAudioAuthorCallback::DirtyChanged(_) => {}
                    other => panic!("no author policy for this GUI stimulus: {other:?}"),
                }
            }
            let state = proposal.state().cloned();
            if let Some(state) = &state {
                assert!(
                    !state.is_empty()
                        && state.len() <= mondrian_core::NATIVE_AUDIO_AUTHOR_STATE_BYTES
                );
            }
            let mut expected = self.sequence.clone();
            let expected_processor =
                &mut expected.audio_program.outputs[0].strip.pre_fader.processors[0];
            for operation in &parameters {
                let NativeAudioParameterOperation::Value { write } = operation else {
                    panic!("this case does not clear parameter references");
                };
                expected_processor
                    .parameters
                    .get_mut(&write.schema.parameter_id)
                    .unwrap()
                    .automation
                    .as_mut()
                    .unwrap()
                    .default_value = write.value;
            }
            if let Some(state) = &state {
                expected_processor.opaque_state = Some(state.clone());
            }
            let request = AudioProcessorRackEditRequest {
                address: AudioProcessorRackAddress::ChannelStrip {
                    owner: AudioChannelStripOwner::ProgramOutput { output_id },
                    rack: AudioChannelStripRack::PreFader,
                },
                edit: AudioProcessorRackEdit::SetNativeAuthorState {
                    processor_id: current.id,
                    expected_definition: current.definition.clone(),
                    update: NativeAudioAuthorUpdate { parameters, opaque_state: state },
                },
            };
            apply_audio_processor_rack_edit(&mut self.sequence, &request).unwrap();
            assert_eq!(serde_json::to_value(&self.sequence).unwrap(), serde_json::to_value(expected).unwrap(),
                "only observed static values and opaque state may change; other author data stays canonical");
            let programs = [NativeAudioAuthorProgram {
                sequence: self.sequence.id,
                program: Arc::new(
                    compile_audio_program(&self.sequence, AudioCompileRequest::program(output_id))
                        .unwrap(),
                ),
            }];
            let before = Cursors::observe(runtime);
            let old_lease = runtime.native_owner_lease(super::address(old)).unwrap();
            let current_claim = self.source.current_claim().unwrap().unwrap();
            let (registration, destination) = self.source.register().unwrap();
            let reservation =
                self.source.reserve_install(&registration, Some(&current_claim)).unwrap();
            let mut authorization =
                self.source.authorize_runtime_installation(reservation).unwrap();
            let mut prepared = runtime
                .prepare_native_author_parameter_handoff(&programs, &proposal, destination, cancel)
                .unwrap();
            let installed = runtime
                .install_native_author_parameter_handoff(&mut prepared, &mut authorization, cancel)
                .unwrap();
            assert_eq!(
                installed.continuity,
                NativeAudioParameterHandoffContinuity::Preserved
            );
            assert!(installed.claim.generation() > current_claim.generation());
            assert_eq!(
                self.source.current_claim().unwrap().unwrap().generation(),
                installed.claim.generation()
            );
            drop(prepared);
            let acknowledged =
                runtime.acknowledge_native_author_parameter_handoff(&proposal, cancel).unwrap();
            assert_eq!(
                acknowledged.continuity,
                NativeAudioParameterHandoffContinuity::Preserved
            );
            assert_eq!(acknowledged.target, installed.target);
            assert_eq!(
                acknowledged.claim.generation(),
                installed.claim.generation()
            );
            assert_eq!(acknowledged.target.continuity_epoch, old.continuity_epoch);
            assert!(
                runtime.observe_native_owner_object(old_lease).is_err(),
                "old installation lease must retire"
            );
            self.target = Some(acknowledged.target);
            assert_eq!(self.observe(runtime, acknowledged.target), object);
            before.assert_same_progress(&Cursors::observe(runtime));
            #[cfg(target_os = "linux")]
            if proposal.completion() == NativeAudioAuthorCompletion::CoherentConfiguration {
                self.coherent_revision = proposal.revision();
            }
            self.handoffs += 1;
            self.scanned_values = self.scanned_values.checked_add(scanned).unwrap();
        }
        panic!("native Source did not close within four actual proposal polls");
    }
}
