//! Performance messages in the existing processor signal window.

use crate::{AudioGeneratedNote, AudioNoteEvent};

/// Retain the original MIDI integer precision until the receiving adapter runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioMidiValue {
    Bits7(u8),
    Bits14(u16),
    Bits32(u32),
}

impl AudioMidiValue {
    pub(crate) fn bits(self) -> u32 {
        match self {
            Self::Bits7(_) => 7,
            Self::Bits14(_) => 14,
            Self::Bits32(_) => 32,
        }
    }

    pub(crate) fn integer(self) -> u32 {
        match self {
            Self::Bits7(value) => u32::from(value),
            Self::Bits14(value) => u32::from(value),
            Self::Bits32(value) => value,
        }
    }

    pub(crate) fn valid(self) -> bool {
        match self {
            Self::Bits7(value) => value <= 127,
            Self::Bits14(value) => value <= 16383,
            Self::Bits32(_) => true,
        }
    }

    /// Standard MIDI resolution conversion preserves zero, midpoint and maximum.
    /// The upper half repeats its lower source bits to fill the wider word.
    pub(crate) fn scaled(self, target_bits: u32) -> u32 {
        debug_assert!(self.valid() && matches!(target_bits, 7 | 14 | 32));
        let bits = self.bits();
        let value = self.integer();
        if target_bits <= bits {
            return value >> (bits - target_bits);
        }
        let mut remaining = target_bits - bits;
        let mut result = value << remaining;
        let midpoint = 1 << (bits - 1);
        if value > midpoint {
            let pattern = value & (midpoint - 1);
            while remaining != 0 {
                let take = remaining.min(bits - 1);
                remaining -= take;
                result |= (pattern >> (bits - 1 - take)) << remaining;
            }
        }
        result
    }
}

/// Channel-wide messages have no voice ID or note key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioChannelPayload {
    ControlChange {
        controller: u8,
        value: AudioMidiValue,
    },
    ChannelPressure(AudioMidiValue),
    PitchBend(AudioMidiValue),
    ProgramChangeMidi1(u8),
    ProgramChangeMidi2 {
        program: u8,
        bank: Option<u16>,
    },
}

impl AudioChannelPayload {
    pub(crate) fn valid(self) -> bool {
        match self {
            Self::ControlChange { controller, value } => {
                controller <= 127 && value.valid() && value.bits() != 14
            }
            Self::ChannelPressure(value) => value.valid() && value.bits() != 14,
            Self::PitchBend(value) => value.valid() && value.bits() != 7,
            Self::ProgramChangeMidi1(program) => program <= 127,
            Self::ProgramChangeMidi2 { program, bank } => {
                program <= 127 && bank.is_none_or(|bank| bank <= 16383)
            }
        }
    }

    pub(crate) fn is_midi2(self) -> bool {
        match self {
            Self::ControlChange { value, .. }
            | Self::ChannelPressure(value)
            | Self::PitchBend(value) => value.bits() == 32,
            Self::ProgramChangeMidi1(_) => false,
            Self::ProgramChangeMidi2 { .. } => true,
        }
    }
}

/// A directed performance message, addressed to one native event port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioChannelEvent {
    pub sample_offset: u32,
    pub port_index: u16,
    pub ump_group: u8,
    pub channel: u8,
    pub payload: AudioChannelPayload,
}

impl AudioChannelEvent {
    pub(crate) fn valid(self, frames: usize) -> bool {
        (self.sample_offset as usize) < frames
            && self.ump_group <= 15
            && self.channel <= 15
            && self.payload.valid()
    }
}

/// Declared delivery semantics for channel-wide messages on one input.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioChannelInput {
    #[default]
    Unsupported,
    Midi1,
    Midi2,
    Midi1And2,
    Vst3Mapped,
}

impl AudioChannelInput {
    pub(crate) const fn accepts_group(self, group: u8) -> bool {
        match self {
            Self::Unsupported => false,
            Self::Midi1 | Self::Vst3Mapped => group == 0,
            Self::Midi2 | Self::Midi1And2 => group <= 15,
        }
    }
}

/// One admitted ordered input event. Voice bookkeeping applies only to Note.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AudioProcessorEvent {
    Note(AudioNoteEvent),
    Channel(AudioChannelEvent),
}

impl From<AudioNoteEvent> for AudioProcessorEvent {
    fn from(note: AudioNoteEvent) -> Self {
        Self::Note(note)
    }
}

impl AudioProcessorEvent {
    pub(crate) const fn sample_offset(self) -> u32 {
        match self {
            Self::Note(note) => note.sample_offset,
            Self::Channel(event) => event.sample_offset,
        }
    }

    pub(crate) const fn note(self) -> Option<AudioNoteEvent> {
        match self {
            Self::Note(note) => Some(note),
            Self::Channel(_) => None,
        }
    }

    pub(crate) fn valid(self, frames: usize, ports: usize) -> bool {
        match self {
            Self::Note(note) => note.valid(frames, ports),
            Self::Channel(event) => usize::from(event.port_index) < ports && event.valid(frames),
        }
    }
}

/// One emitted event in the native output timeline.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AudioGeneratedEvent {
    Note(AudioGeneratedNote),
    Channel(AudioChannelEvent),
}

impl From<AudioGeneratedNote> for AudioGeneratedEvent {
    fn from(note: AudioGeneratedNote) -> Self {
        Self::Note(note)
    }
}

impl AudioGeneratedEvent {
    pub(crate) const fn sample_offset(self) -> u32 {
        match self {
            Self::Note(note) => note.sample_offset,
            Self::Channel(event) => event.sample_offset,
        }
    }

    pub(crate) const fn port_index(self) -> u16 {
        match self {
            Self::Note(note) => note.port_index,
            Self::Channel(event) => event.port_index,
        }
    }

    pub(crate) const fn note(self) -> Option<AudioGeneratedNote> {
        match self {
            Self::Note(note) => Some(note),
            Self::Channel(_) => None,
        }
    }

    pub(crate) fn valid(self, frames: usize) -> bool {
        match self {
            Self::Note(note) => note.valid(frames),
            Self::Channel(event) => event.valid(frames),
        }
    }
}

#[test]
fn midi_scaling_preserves_standard_midpoints_and_raw_round_trips() {
    use AudioMidiValue::*;
    for value in 0..=127 {
        let wide = Bits7(value).scaled(32);
        assert_eq!(Bits32(wide).scaled(7), u32::from(value));
    }
    for value in 0..=16383 {
        let wide = Bits14(value).scaled(32);
        assert_eq!(Bits32(wide).scaled(14), u32::from(value));
    }
    assert_eq!(Bits7(0).scaled(32), 0);
    assert_eq!(Bits7(64).scaled(32), 0x8000_0000);
    assert_eq!(Bits7(80).scaled(32), 0xa082_0820);
    assert_eq!(Bits7(100).scaled(32), 0xc924_9249);
    assert_eq!(Bits7(127).scaled(32), u32::MAX);
    assert_eq!(Bits14(8192).scaled(32), 0x8000_0000);
    assert_eq!(Bits14(16383).scaled(32), u32::MAX);
}
