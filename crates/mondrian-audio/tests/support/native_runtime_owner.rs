//! Read-only Runtime owner observations shared by finite native-plugin tests.

use super::audio::{self, AudioProgramRuntime};

#[derive(Default)]
pub(crate) struct Cursors {
    pub(crate) sessions: Vec<audio::AudioSessionCursorEvidence>,
    pub(crate) processors: Vec<audio::AudioProcessorCursorEvidence>,
}
impl audio::AudioContinuityEvidenceVisitor for Cursors {
    fn session(
        &mut self,
        evidence: audio::AudioSessionCursorEvidence,
    ) -> Result<(), audio::AudioExecutionError> {
        self.sessions.push(evidence);
        Ok(())
    }
    fn processor(
        &mut self,
        evidence: audio::AudioProcessorCursorEvidence,
    ) -> Result<(), audio::AudioExecutionError> {
        self.processors.push(evidence);
        Ok(())
    }
}

pub(crate) fn owner(runtime: &AudioProgramRuntime) -> audio::AudioNativeProcessorOwnerLease {
    owner_with_session_count(runtime, 1)
}

pub(crate) fn owner_with_session_count(
    runtime: &AudioProgramRuntime,
    sessions: usize,
) -> audio::AudioNativeProcessorOwnerLease {
    let mut cursors = Cursors::default();
    runtime.visit_continuity_evidence(&mut cursors).expect("actual Runtime cursors");
    assert_eq!(
        (cursors.sessions.len(), cursors.processors.len()),
        (sessions, 1)
    );
    lease_for_processor(runtime, &cursors, cursors.processors[0])
}

pub(crate) fn lease_for_processor(
    runtime: &AudioProgramRuntime,
    cursors: &Cursors,
    processor: audio::AudioProcessorCursorEvidence,
) -> audio::AudioNativeProcessorOwnerLease {
    let epoch = match processor.state {
        audio::AudioProcessorCursorState::Unentered => None,
        audio::AudioProcessorCursorState::Active { epoch, .. } => Some(epoch),
        _ => panic!("actual native occurrence has no usable cold/active owner"),
    };
    runtime
        .native_owner_lease(audio::AudioNativeProcessorAddress {
            root: cursors.sessions[0].identity,
            local: processor.identity,
            occurrence: processor.occurrence,
            epoch,
        })
        .expect("actual installed Runtime-issued native lease")
}
