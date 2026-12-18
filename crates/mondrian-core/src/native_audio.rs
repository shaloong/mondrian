//! Typed native audio lifecycle notices shared across execution adapters.

use crate::AudioProcessorInstanceId;

/// Native lifecycle request or observed processing-contract change.
///
/// Raw flags retain their normative meaning. They are not interpreted by media
/// playback and are not an arbitrary control RPC or persisted project state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeAudioReprepareRequest {
    /// Recorded VST3 IComponentHandler::restartComponent flags.
    Vst3Restart {
        /// Exact nonzero coalesced standard bitmask, including unknown bits.
        flags: u32,
    },
    /// Different latency observed on the VST3 main thread after an author edit.
    Vst3ObservedLatencyChange,
    /// CLAP core host request_restart; extension flags are distinct contracts.
    ClapRestart,
}

impl NativeAudioReprepareRequest {
    /// VST3 `kNoteExpressionChanged` when the installed Note capability changed.
    pub const VST3_NOTE_EXPRESSION_CHANGED: u32 = 1 << 6;
    /// VST3 `kMidiCCAssignmentChanged` invalidates the controller assignment table.
    pub const VST3_MIDI_ASSIGNMENT_CHANGED: u32 = 1 << 5;

    /// Whether the VST3 restart must carry an activated tuning-channel census.
    pub const fn includes_vst3_note_expression_change(self) -> bool {
        matches!(self, Self::Vst3Restart { flags }
            if flags & Self::VST3_NOTE_EXPRESSION_CHANGED != 0)
    }

    pub const fn includes_vst3_midi_assignment_change(self) -> bool {
        matches!(self, Self::Vst3Restart { flags }
            if flags & Self::VST3_MIDI_ASSIGNMENT_CHANGED != 0)
    }
}

/// Diagnostic identity of a native request retained by the canonical audio owner.
///
/// This identifies an author instance for product evidence. The audio owner
/// retains the exact generated nested occurrence; this notice is not authority
/// to mutate a selected instance or to choose another playback materialization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeAudioReprepareNotice {
    /// Stable accepted author instance requiring nonRT owner service.
    pub instance_id: AudioProcessorInstanceId,
    /// Recorded request or verified execution-contract change.
    pub request: NativeAudioReprepareRequest,
}

impl std::fmt::Display for NativeAudioReprepareNotice {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "native audio instance {} requires reprepare ({:?})",
            self.instance_id, self.request
        )
    }
}
