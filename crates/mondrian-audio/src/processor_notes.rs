//! Note input and completion facts for the existing processor block IO.
//!
//! Author IDs and time projection stay in the prepared plan/Session. These
//! borrowed events contain only admitted native delivery data. They do not own
//! a clock, author state, voice ledger or a second processor invocation path.

use crate::{AudioChannelInput, AudioGeneratedEvent, AudioProcessorEvent, AudioProcessorHostError};

/// Bounded first Note input subset. Storage is charged during preparation.
pub const AUDIO_NOTE_INPUT_PORTS: usize = 32;
/// Maximum input events in one native operation, independent of parameter lanes.
pub const AUDIO_NOTE_EVENTS_PER_BLOCK: usize = 4096;
/// Maximum copied native completions before the actual operation returns.
pub const AUDIO_NOTE_ENDS_PER_BLOCK: usize = 4096;
/// Maximum native Note output ports in one prepared occurrence.
pub const AUDIO_GENERATED_NOTE_OUTPUT_PORTS: usize = 32;
/// Maximum generated notes in one prepared processor block.
pub const AUDIO_GENERATED_NOTES_PER_BLOCK: usize = 4096;
/// Maximum retained Off-pairing records per native processor occurrence.
pub const AUDIO_NOTE_RECORDS: usize = 1024;

/// Definition-owned input key bound to one restored native instance's port.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioProcessorNoteInputPort {
    /// Stable author key; display text and port order are not identity.
    pub port_key: String,
    /// Definition-local stable unsigned ID, interpreted by its format adapter.
    pub native_id: u32,
    /// ABI index in the plugin's input census at admission.
    pub native_index: u16,
    /// Admitted concrete input channels, independently of raw format declarations.
    pub channel_count: u8,
    /// The admitted input can deliver pressure to its concrete voice address.
    pub supports_pressure: bool,
    /// The admitted input can force-stop a concrete native voice.
    pub supports_choke: bool,
    /// Actual adapter delivery capability for channel-wide controls.
    pub channel_input: AudioChannelInput,
    /// Channels that admit exact-address per-note tuning, with bit zero for channel zero.
    pub tuning_channels: u16,
    /// Completion and addressing rules of this input's selected delivery dialect.
    pub completion: AudioNoteCompletionPolicy,
}

impl AudioProcessorNoteInputPort {
    pub(crate) fn accepts_payload(&self, channel: u8, payload: AudioNoteInputPayload) -> bool {
        if channel >= self.channel_count || channel >= 16 {
            return false;
        }
        match payload {
            AudioNoteInputPayload::Pressure(_) => self.supports_pressure,
            AudioNoteInputPayload::Choke => self.supports_choke,
            AudioNoteInputPayload::Tuning(_) | AudioNoteInputPayload::TuningFromOnset { .. } => {
                self.tuning_channels & (1 << channel) != 0
            }
            AudioNoteInputPayload::ParameterModulation { .. } => {
                !self.completion.uses_key_address()
            }
            AudioNoteInputPayload::OnTuned { .. } => {
                self.completion != AudioNoteCompletionPolicy::SuccessfulKeyOffBlock
            }
            AudioNoteInputPayload::Off(_) | AudioNoteInputPayload::On(_) => true,
        }
    }
}

/// Definition-owned Note output key bound to the prepared native port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioProcessorGeneratedNotePort {
    /// Stable key authored on a source endpoint.
    pub port_key: String,
    /// Native output ordinal carried by generated events.
    pub native_index: u16,
    /// Number of channels with concrete Note addresses.
    pub channel_count: u8,
    /// The prepared output can carry a nonzero UMP group.
    pub ump_groups: bool,
    /// The prepared output can carry native per-note tuning expressions.
    pub tuning: bool,
    /// The prepared output can carry native per-note pressure expressions.
    pub pressure: bool,
    /// Can release all matching voices rather than pairing one edge at a time.
    pub release_selectors: bool,
    /// Can force-stop matching voices, including native release tails.
    pub choke_selectors: bool,
    /// The prepared output can carry channel-wide controller messages.
    pub channel_controls: bool,
    /// The prepared output can carry a pitch override on Note On.
    pub onset_pitch: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct GeneratedNotePortExtent {
    pub(crate) channels: u8,
    pub(crate) ump_groups: bool,
    pub(crate) tuning: bool,
    pub(crate) pressure: bool,
    pub(crate) release_selectors: bool,
    pub(crate) choke_selectors: bool,
    pub(crate) channel_controls: bool,
    pub(crate) onset_pitch: bool,
}

impl GeneratedNotePortExtent {
    pub(crate) fn accepts(self, event: AudioGeneratedEvent) -> bool {
        let note = match event {
            AudioGeneratedEvent::Note(note) => note,
            AudioGeneratedEvent::Channel(event) => {
                return self.channel_controls
                    && event.channel < self.channels
                    && (event.ump_group == 0 || self.ump_groups);
            }
        };
        self.channels != 0
            && note.matches_channel_extent(self.channels)
            && (note.ump_group == 0 || self.ump_groups)
            && (!matches!(note.payload, AudioGeneratedNotePayload::Tuning(_)) || self.tuning)
            && (!matches!(note.payload, AudioGeneratedNotePayload::Pressure(_)) || self.pressure)
            && (!matches!(note.payload, AudioGeneratedNotePayload::ReleaseMatching(_))
                || self.release_selectors)
            && (!matches!(note.payload, AudioGeneratedNotePayload::ChokeMatching)
                || self.choke_selectors)
            && (!matches!(note.payload, AudioGeneratedNotePayload::OnTuned { .. })
                || self.onset_pitch)
    }
}

/// Prepared producer ports and maximum atomic batch size.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AudioProcessorGeneratedNoteContract {
    /// Active output ports in native order, including gaps for inactive ports.
    pub ports: Vec<AudioProcessorGeneratedNotePort>,
    /// Maximum events in each successful process block.
    pub capacity: usize,
}

impl AudioProcessorGeneratedNoteContract {
    pub(crate) fn port_extents(
        &self,
    ) -> Result<[GeneratedNotePortExtent; AUDIO_GENERATED_NOTE_OUTPUT_PORTS], AudioProcessorHostError>
    {
        let invalid = || {
            AudioProcessorHostError::InvalidContract(
                "invalid generated Note output contract".to_owned(),
            )
        };
        if self.capacity > AUDIO_GENERATED_NOTES_PER_BLOCK
            || (self.capacity == 0) != self.ports.is_empty()
            || self.ports.len() > AUDIO_GENERATED_NOTE_OUTPUT_PORTS
        {
            return Err(invalid());
        }
        let mut extents = [GeneratedNotePortExtent::default(); AUDIO_GENERATED_NOTE_OUTPUT_PORTS];
        let mut previous = None;
        for (index, port) in self.ports.iter().enumerate() {
            if port.port_key.is_empty()
                || port.port_key.len() > 128
                || port.port_key.chars().any(char::is_control)
                || previous.is_some_and(|ordinal| ordinal >= port.native_index)
                || !(1..=16).contains(&port.channel_count)
                || self.ports[..index].iter().any(|prior| prior.port_key == port.port_key)
            {
                return Err(invalid());
            }
            *extents.get_mut(usize::from(port.native_index)).ok_or_else(invalid)? =
                GeneratedNotePortExtent {
                    channels: port.channel_count,
                    ump_groups: port.ump_groups,
                    tuning: port.tuning,
                    pressure: port.pressure,
                    release_selectors: port.release_selectors,
                    choke_selectors: port.choke_selectors,
                    channel_controls: port.channel_controls,
                    onset_pitch: port.onset_pitch,
                };
            previous = Some(port.native_index);
        }
        Ok(extents)
    }
}

/// Immutable completion rule for one exact prepared native Note contract.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioNoteCompletionPolicy {
    /// Capacity returns only after an actual matching native End callback.
    #[default]
    NativeEnd,
    /// Pairing records retire after the actual Off or supported Choke block succeeds. This makes
    /// no claim that a native DSP voice or release envelope has ended.
    SuccessfulOffBlock,
    /// Retire after Off succeeds when the native event addresses a port, channel
    /// and key without a note ID. Overlapping notes on that address are ambiguous.
    SuccessfulKeyOffBlock,
    /// A MIDI 2.0 input retains the UMP group as part of its key address.
    SuccessfulUmpKeyOffBlock,
}

impl AudioNoteCompletionPolicy {
    pub(crate) const fn completes_on_off_block(self) -> bool {
        !matches!(self, Self::NativeEnd)
    }

    pub(crate) const fn uses_key_address(self) -> bool {
        matches!(
            self,
            Self::SuccessfulKeyOffBlock | Self::SuccessfulUmpKeyOffBlock
        )
    }

    pub(crate) const fn accepts_ump_group(self, group: u8) -> bool {
        group == 0 || group <= 15 && matches!(self, Self::SuccessfulUmpKeyOffBlock)
    }
}

/// Finite event and voice extents offered by the prepared adapter.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioNoteExecutionLimits {
    /// Input events in each operation, including edges and expressions.
    pub input_events: usize,
    /// Copied completion callbacks in each operation, including duplicates.
    pub output_ends: usize,
    /// Retained pairing records, including early-ended notes awaiting Off.
    pub retained_records: usize,
    /// NativeEnd pressed/releasing voices; zero for Off-block completion.
    pub live_voices: usize,
}

/// Exact port/capacity contract. Its default explicitly admits no Note input.
///
/// Each port admits concrete Note On/Off and defines its own completion policy.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioProcessorNoteInputContract {
    /// Ports ordered by ABI index at admission. Event indices address slots in
    /// this list. The format adapter translates slots to current ABI indices.
    pub ports: Vec<AudioProcessorNoteInputPort>,
    /// Exact admitted storage extents; all zero when unsupported.
    pub limits: AudioNoteExecutionLimits,
}

impl AudioProcessorNoteInputContract {
    pub(crate) fn allocated_bytes(&self) -> Result<usize, AudioProcessorHostError> {
        let overflow = || {
            AudioProcessorHostError::InvalidContract("Note input allocation overflowed".to_owned())
        };
        let ports = std::alloc::Layout::array::<AudioProcessorNoteInputPort>(self.ports.capacity())
            .map_err(|_| overflow())?
            .size();
        self.ports.iter().try_fold(ports, |bytes, port| {
            bytes.checked_add(port.port_key.capacity()).ok_or_else(&overflow)
        })
    }

    /// Validate immutable factory metadata outside processing.
    pub fn validate(&self) -> Result<(), AudioProcessorHostError> {
        let invalid =
            || AudioProcessorHostError::InvalidContract("invalid Note input contract".to_owned());
        if self.ports.is_empty() {
            return if self.limits == AudioNoteExecutionLimits::default() {
                Ok(())
            } else {
                Err(invalid())
            };
        }
        let limits = self.limits;
        if self.ports.len() > AUDIO_NOTE_INPUT_PORTS
            || !(1..=AUDIO_NOTE_EVENTS_PER_BLOCK).contains(&limits.input_events)
            || !(1..=AUDIO_NOTE_RECORDS).contains(&limits.retained_records)
            || if self
                .ports
                .iter()
                .any(|port| port.completion == AudioNoteCompletionPolicy::NativeEnd)
            {
                !(1..=AUDIO_NOTE_ENDS_PER_BLOCK).contains(&limits.output_ends)
                    || !(1..=limits.retained_records).contains(&limits.live_voices)
            } else {
                limits.output_ends != 0 || limits.live_voices != 0
            }
        {
            return Err(invalid());
        }
        // The roster is already bounded above. Keep validation allocation-free
        // for the same contract used at startup and during stopped admission.
        let mut previous_index = None;
        for (index, port) in self.ports.iter().enumerate() {
            if port.port_key.is_empty()
                || port.port_key.len() > 128
                || port.port_key.chars().any(char::is_control)
                || port.native_id == u32::MAX
                || usize::from(port.native_index) >= AUDIO_NOTE_INPUT_PORTS
                || previous_index.is_some_and(|previous| previous >= port.native_index)
                || !(1..=16).contains(&port.channel_count)
                || u32::from(port.tuning_channels) >> port.channel_count != 0
                || ((port.supports_choke || port.tuning_channels != 0)
                    && port.completion.uses_key_address())
                || self.ports[..index].iter().any(|prior| {
                    prior.port_key == port.port_key || prior.native_id == port.native_id
                })
            {
                return Err(invalid());
            }
            previous_index = Some(port.native_index);
        }
        Ok(())
    }

    pub(crate) fn accepts_event(&self, event: AudioNoteEvent, frames: usize) -> bool {
        event.valid(frames, self.ports.len())
            && self.ports.get(usize::from(event.port_index)).is_some_and(|port| {
                port.completion.accepts_ump_group(event.ump_group)
                    && port.accepts_payload(event.channel, event.payload)
            })
    }

    pub(crate) fn accepts_processor_event(
        &self,
        event: AudioProcessorEvent,
        frames: usize,
    ) -> bool {
        match event {
            AudioProcessorEvent::Note(note) => self.accepts_event(note, frames),
            AudioProcessorEvent::Channel(event) => {
                event.valid(frames)
                    && self.ports.get(usize::from(event.port_index)).is_some_and(|port| {
                        event.channel < port.channel_count
                            && port.channel_input.accepts_group(event.ump_group)
                    })
            }
        }
    }
}

/// A note edge. Authored releases precede authored onsets at a shared sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioNoteEventKind {
    /// Deliver the original On tuple once; this does not prove native termination.
    Off,
    /// Start a concrete voice, including when velocity is zero.
    On,
}

/// Input for a concrete voice. Its expression values are independent of
/// velocity and never change the life cycle of the voice.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AudioNoteInputPayload {
    /// Release velocity in [0, 1].
    Off(f64),
    /// Immediately stop the addressed voice, including a native release tail.
    Choke,
    /// Onset velocity in [0, 1]. Zero still starts a note.
    On(f64),
    /// Start at a pitch relative to the original note key, in semitones.
    OnTuned { velocity: f64, semitones: f64 },
    /// Per-note pressure in [0, 1].
    Pressure(f64),
    /// Relative equal-tempered tuning in semitones in [-120, 120].
    Tuning(f64),
    /// Relative expression on a voice whose Note On set an independent pitch.
    TuningFromOnset {
        semitones: f64,
        onset_semitones: f64,
    },
    /// A finite plain-value delta for a prepared parameter lane of this processor.
    ParameterModulation { lane: u16, amount: f64 },
}

impl AudioNoteInputPayload {
    pub(crate) const fn from_expression(
        kind: mondrian_timeline::audio::AudioNoteExpressionKind,
        value: f64,
    ) -> Self {
        use mondrian_timeline::audio::AudioNoteExpressionKind;
        match kind {
            AudioNoteExpressionKind::Pressure => Self::Pressure(value),
            AudioNoteExpressionKind::Tuning => Self::Tuning(value),
        }
    }

    #[cfg(test)]
    pub(crate) const fn from_edge(kind: AudioNoteEventKind, velocity: f64) -> Self {
        match kind {
            AudioNoteEventKind::Off => Self::Off(velocity),
            AudioNoteEventKind::On => Self::On(velocity),
        }
    }

    pub(crate) const fn value(self) -> f64 {
        match self {
            Self::Off(value) | Self::On(value) | Self::Pressure(value) | Self::Tuning(value) => {
                value
            }
            Self::OnTuned { velocity, .. } => velocity,
            Self::TuningFromOnset { semitones, .. } => semitones,
            Self::ParameterModulation { amount, .. } => amount,
            Self::Choke => 0.0,
        }
    }

    pub(crate) const fn terminates_voice(self) -> bool {
        matches!(self, Self::Off(_) | Self::Choke)
    }

    #[cfg(test)]
    pub(crate) const fn edge_kind(self) -> Option<AudioNoteEventKind> {
        match self {
            Self::Off(_) => Some(AudioNoteEventKind::Off),
            Self::On(_) | Self::OnTuned { .. } => Some(AudioNoteEventKind::On),
            Self::Choke
            | Self::Pressure(_)
            | Self::Tuning(_)
            | Self::TuningFromOnset { .. }
            | Self::ParameterModulation { .. } => None,
        }
    }

    pub(crate) const fn onset_semitones(self) -> f64 {
        match self {
            Self::OnTuned { semitones, .. } => semitones,
            Self::TuningFromOnset { onset_semitones, .. } => onset_semitones,
            _ => 0.0,
        }
    }

    fn valid_value(self) -> bool {
        use mondrian_timeline::audio::AudioNoteExpressionKind;
        match self {
            Self::Pressure(value) => AudioNoteExpressionKind::Pressure.accepts(value),
            Self::Tuning(value) => AudioNoteExpressionKind::Tuning.accepts(value),
            Self::TuningFromOnset { semitones, onset_semitones } => {
                AudioNoteExpressionKind::Tuning.accepts(semitones) && onset_semitones.is_finite()
            }
            Self::ParameterModulation { amount, .. } => amount.is_finite(),
            Self::OnTuned { velocity, semitones } => {
                (0.0..=1.0).contains(&velocity) && semitones.is_finite()
            }
            Self::Off(velocity) | Self::On(velocity) => (0.0..=1.0).contains(&velocity),
            Self::Choke => true,
        }
    }
}

/// One exact event in the same signal window as the processor's parameters.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AudioNoteEvent {
    /// Offset in this operation's half-open sample window.
    pub sample_offset: u32,
    /// Index in the admitted input list of the exact prepared contract.
    pub port_index: u16,
    /// Group 0..15. Nonzero groups require a prepared UMP input.
    pub ump_group: u8,
    /// MIDI-style channel 0..15; no input wildcard is admitted.
    pub channel: u8,
    /// Pitch 0..127; no input wildcard is admitted.
    pub key: u8,
    /// Nonnegative occurrence-local ID, not reused while the producer is alive.
    pub native_note_id: i32,
    /// Exact event payload, independently ordered from the parameter stream.
    pub payload: AudioNoteInputPayload,
}

impl AudioNoteEvent {
    /// Read-only scalar/extent check before any native delivery.
    pub(crate) fn valid(self, frames: usize, ports: usize) -> bool {
        (self.sample_offset as usize) < frames
            && usize::from(self.port_index) < ports
            && self.ump_group <= 15
            && self.channel <= 15
            && self.key <= 127
            && self.native_note_id >= 0
            && self.payload.valid_value()
    }
}

/// Payload emitted by a processor in the current signal window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AudioGeneratedNotePayload {
    /// Release velocity in [0, 1].
    Off(f64),
    /// Onset velocity in [0, 1].
    On(f64),
    /// Start at a pitch relative to the original note key, in semitones.
    OnTuned { velocity: f64, semitones: f64 },
    /// Relative equal-tempered tuning in semitones in [-120, 120].
    Tuning(f64),
    /// A normalized per-note pressure expression in [0, 1].
    Pressure(f64),
    /// Release velocity for all matching voices on this route. Unlike Off,
    /// a missing source ID matches even voices started with explicit IDs.
    ReleaseMatching(f64),
    /// Immediately stop all matching voices on this route.
    ChokeMatching,
}

impl AudioGeneratedNotePayload {
    pub(crate) const fn expression_kind(
        self,
    ) -> Option<mondrian_timeline::audio::AudioNoteExpressionKind> {
        use mondrian_timeline::audio::AudioNoteExpressionKind;
        match self {
            Self::Pressure(_) => Some(AudioNoteExpressionKind::Pressure),
            Self::Tuning(_) => Some(AudioNoteExpressionKind::Tuning),
            _ => None,
        }
    }

    pub(crate) const fn into_input(self) -> AudioNoteInputPayload {
        match self {
            Self::Off(value) | Self::ReleaseMatching(value) => AudioNoteInputPayload::Off(value),
            Self::ChokeMatching => AudioNoteInputPayload::Choke,
            Self::On(value) => AudioNoteInputPayload::On(value),
            Self::OnTuned { velocity, semitones } => {
                AudioNoteInputPayload::OnTuned { velocity, semitones }
            }
            Self::Tuning(value) => AudioNoteInputPayload::Tuning(value),
            Self::Pressure(value) => AudioNoteInputPayload::Pressure(value),
        }
    }
}

/// Note edge or expression emitted in the current signal window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AudioGeneratedNote {
    /// Offset relative to the start of the same process block's PCM.
    pub sample_offset: u32,
    pub payload: AudioGeneratedNotePayload,
    /// Original native output port ordinal.
    pub port_index: u16,
    /// Group 0..15. Other note formats use group zero.
    pub ump_group: u8,
    /// Zero-based channel, or `WILDCARD` for a selector.
    pub channel: u8,
    /// MIDI key, or `WILDCARD` for a selector.
    pub key: u8,
    /// Opaque signed processor-local ID. -1 denotes a key-addressed edge or
    /// a selector without an ID constraint.
    /// VST3 permits a reserved negative range for plugin-generated IDs.
    pub native_note_id: i32,
}

impl AudioGeneratedNote {
    pub const WILDCARD: u8 = u8::MAX;

    fn is_selector(self) -> bool {
        self.payload.expression_kind().is_some()
            || matches!(
                self.payload,
                AudioGeneratedNotePayload::ReleaseMatching(_)
                    | AudioGeneratedNotePayload::ChokeMatching
            )
    }

    pub(crate) fn matches_channel_extent(self, channels: u8) -> bool {
        self.channel < channels || (self.channel == Self::WILDCARD && self.is_selector())
    }

    pub(crate) fn valid(self, frames: usize) -> bool {
        // Native selectors are group zero; VST3 can carry signed source IDs.
        // UMP pressure instead identifies a concrete group/channel/key tuple.
        let addressed_pressure = matches!(self.payload, AudioGeneratedNotePayload::Pressure(_))
            && self.channel < 16
            && self.key <= 127
            && (self.ump_group == 0 || self.native_note_id == -1);
        (self.sample_offset as usize) < frames
            && self.ump_group <= 15
            && self.matches_channel_extent(16)
            && (self.key <= 127 || (self.key == Self::WILDCARD && self.is_selector()))
            && (!self.is_selector()
                || (self.ump_group == 0 && self.native_note_id >= -1)
                || addressed_pressure)
            && self.payload.into_input().valid_value()
    }
}

/// Copied completion address from the actual native operation.
///
/// CLAP End has no usable sample timestamp or velocity. These fields preserve
/// its input tuple with the port translated to the prepared list index.
/// A value of -1 is a P/C/K wildcard with a concrete Note ID.
/// A wildcard Note ID is standard-valid but unsupported by this first subset.
/// The parent derives operation/object/epoch origin from its retained command,
/// never from an event payload, and applies completions only after native return.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioNoteEndEvent {
    /// Concrete nonnegative native ID; wildcard IDs are refused by this subset.
    pub native_note_id: i32,
    /// Prepared input list index or -1.
    pub port_index: i16,
    /// Original channel or -1.
    pub channel: i16,
    /// Original pitch or -1.
    pub key: i16,
    /// Raw native flags, without truncation of future bits.
    pub flags: u32,
}

impl AudioNoteEndEvent {
    /// Scalar subset check; native extent/type and actual origin are separate.
    pub(crate) fn valid(self, ports: usize) -> bool {
        self.native_note_id >= 0
            && (self.port_index == -1 || self.port_index >= 0 && (self.port_index as usize) < ports)
            && (-1..=15).contains(&self.channel)
            && (-1..=127).contains(&self.key)
            && self.flags & !3 == 0
    }
}

#[cfg(test)]
pub(crate) static TEST_NOTE_INPUT_PORTS: [AudioProcessorNoteInputPort; 2] = [
    AudioProcessorNoteInputPort {
        completion: AudioNoteCompletionPolicy::NativeEnd,
        supports_pressure: true,
        supports_choke: true,
        channel_input: crate::AudioChannelInput::Unsupported,
        tuning_channels: u16::MAX,
        port_key: String::new(),
        native_id: 0,
        native_index: 0,
        channel_count: 16,
    },
    AudioProcessorNoteInputPort {
        completion: AudioNoteCompletionPolicy::NativeEnd,
        supports_pressure: true,
        supports_choke: true,
        channel_input: crate::AudioChannelInput::Unsupported,
        tuning_channels: u16::MAX,
        port_key: String::new(),
        native_id: 1,
        native_index: 1,
        channel_count: 16,
    },
];

#[cfg(test)]
mod completion_contract_tests {
    use super::*;

    #[test]
    fn tuning_capability_is_channel_specific_and_does_not_admit_key_addressed_ports() {
        let mut input = contract();
        let port = &mut input.ports[0];
        port.channel_count = 3;
        port.tuning_channels = 1 << 2;
        assert!(input.validate().is_ok());
        let event = AudioNoteEvent {
            ump_group: 0,
            sample_offset: 0,
            port_index: 0,
            channel: 2,
            key: 64,
            native_note_id: 7,
            payload: AudioNoteInputPayload::Tuning(-0.25),
        };
        assert!(input.accepts_event(event, 1));
        assert!(!input.accepts_event(AudioNoteEvent { channel: 1, ..event }, 1));
        assert!(!input.accepts_event(
            AudioNoteEvent {
                payload: AudioNoteInputPayload::Tuning(f64::INFINITY),
                ..event
            },
            1
        ));

        input.ports[0].completion = AudioNoteCompletionPolicy::SuccessfulKeyOffBlock;
        assert!(input.validate().is_err());
        input.ports[0].completion = AudioNoteCompletionPolicy::SuccessfulOffBlock;
        input.ports[0].tuning_channels = 1 << 3;
        assert!(input.validate().is_err());
    }

    fn contract() -> AudioProcessorNoteInputContract {
        AudioProcessorNoteInputContract {
            ports: vec![AudioProcessorNoteInputPort {
                completion: AudioNoteCompletionPolicy::SuccessfulOffBlock,
                supports_pressure: false,
                supports_choke: false,
                channel_input: crate::AudioChannelInput::Unsupported,
                tuning_channels: 0,
                port_key: "event.main".to_owned(),
                native_id: 0,
                native_index: 0,
                channel_count: 1,
            }],
            limits: AudioNoteExecutionLimits {
                input_events: 2,
                output_ends: 0,
                retained_records: 1,
                live_voices: 0,
            },
        }
    }

    #[test]
    fn completion_and_channel_are_required_and_policy_limits_are_exact() {
        let contract = contract();
        assert_eq!(contract.validate(), Ok(()));
        let value = serde_json::to_value(&contract).unwrap();
        for key in [
            "completion",
            "channel_count",
            "supports_pressure",
            "supports_choke",
            "channel_input",
            "tuning_channels",
        ] {
            let mut invalid = value.clone();
            invalid["ports"][0].as_object_mut().unwrap().remove(key);
            assert!(serde_json::from_value::<AudioProcessorNoteInputContract>(invalid).is_err());
        }
        let mut unknown = value;
        unknown["ports"][0]["completion"] = serde_json::json!("future_completion");
        assert!(serde_json::from_value::<AudioProcessorNoteInputContract>(unknown).is_err());
        for width in [0, 17] {
            let mut invalid = contract.clone();
            invalid.ports[0].channel_count = width;
            assert!(invalid.validate().is_err());
        }
        for voices in [false, true] {
            let mut invalid = contract.clone();
            if voices {
                invalid.limits.live_voices = 1;
            } else {
                invalid.limits.output_ends = 1;
            }
            assert!(invalid.validate().is_err());
        }
        let mut native = contract.clone();
        native.ports[0].completion = AudioNoteCompletionPolicy::NativeEnd;
        assert!(native.validate().is_err());
        native.limits.output_ends = 1;
        native.limits.live_voices = 1;
        assert_eq!(native.validate(), Ok(()));
        let mut empty = AudioProcessorNoteInputContract::default();
        assert_eq!(empty.validate(), Ok(()));
        empty.limits.input_events = 1;
        assert!(empty.validate().is_err());
        let event = AudioNoteEvent {
            ump_group: 0,
            sample_offset: 0,
            payload: crate::AudioNoteInputPayload::On(1.0),
            port_index: 0,
            channel: 0,
            key: 60,
            native_note_id: 0,
        };
        assert!(contract.accepts_event(event, 1));
        assert!(!contract.accepts_event(AudioNoteEvent { channel: 1, ..event }, 1));
    }
}
