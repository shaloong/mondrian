//! Bounded generated Note storage in the existing shared audio block.

use super::invalid_contract;
use crate::{AudioGeneratedNote, AudioGeneratedNotePayload, AudioProcessorHostError};

#[repr(C)]
#[derive(Debug, Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub(super) struct SharedGeneratedNote {
    value: f64,
    sample_offset: u32,
    native_note_id: i32,
    port_index: u16,
    channel: u8,
    key: u8,
    kind: u8,
    ump_group: u8,
    reserved: [u8; 2],
    onset_semitones: f64,
}

impl SharedGeneratedNote {
    pub(super) fn capture_event(
        event: crate::AudioGeneratedEvent,
        frames: usize,
    ) -> Result<Self, AudioProcessorHostError> {
        use crate::AudioGeneratedEvent;
        if !event.valid(frames) {
            return Err(invalid_contract("invalid generated performance event"));
        }
        match event {
            AudioGeneratedEvent::Note(note) => Self::capture(note, frames),
            AudioGeneratedEvent::Channel(event) => {
                let (kind, key, value) = super::channel_event_wire::encode(event.payload)?;
                Ok(Self {
                    value,
                    sample_offset: event.sample_offset,
                    native_note_id: -1,
                    port_index: event.port_index,
                    channel: event.channel,
                    key,
                    kind,
                    ump_group: event.ump_group,
                    reserved: [0; 2],
                    onset_semitones: 0.0,
                })
            }
        }
    }

    pub(super) fn capture(
        note: AudioGeneratedNote,
        frames: usize,
    ) -> Result<Self, AudioProcessorHostError> {
        if !note.valid(frames) {
            return Err(invalid_contract("invalid generated Note"));
        }
        let (kind, value, onset_semitones) = match note.payload {
            AudioGeneratedNotePayload::Off(value) => (0, value, 0.0),
            AudioGeneratedNotePayload::On(value) => (1, value, 0.0),
            AudioGeneratedNotePayload::Tuning(value) => (2, value, 0.0),
            AudioGeneratedNotePayload::OnTuned { velocity, semitones } => (3, velocity, semitones),
            AudioGeneratedNotePayload::ReleaseMatching(value) => (4, value, 0.0),
            AudioGeneratedNotePayload::Pressure(value) => (5, value, 0.0),
            AudioGeneratedNotePayload::ChokeMatching => (6, 0.0, 0.0),
        };
        Ok(Self {
            value,
            sample_offset: note.sample_offset,
            native_note_id: note.native_note_id,
            port_index: note.port_index,
            channel: note.channel,
            key: note.key,
            kind,
            ump_group: note.ump_group,
            reserved: [0; 2],
            onset_semitones,
        })
    }

    pub(super) fn realize(
        self,
        frames: usize,
    ) -> Result<AudioGeneratedNote, AudioProcessorHostError> {
        if self.kind != 3 && self.onset_semitones != 0.0 {
            return Err(invalid_contract(
                "generated Note carries an unused onset pitch",
            ));
        }
        if self.kind == 6 && self.value != 0.0 {
            return Err(invalid_contract(
                "generated Note Choke carries an unused value",
            ));
        }
        let note = AudioGeneratedNote {
            sample_offset: self.sample_offset,
            native_note_id: self.native_note_id,
            port_index: self.port_index,
            ump_group: self.ump_group,
            channel: self.channel,
            key: self.key,
            payload: match self.kind {
                0 => AudioGeneratedNotePayload::Off(self.value),
                1 => AudioGeneratedNotePayload::On(self.value),
                2 => AudioGeneratedNotePayload::Tuning(self.value),
                3 => AudioGeneratedNotePayload::OnTuned {
                    velocity: self.value,
                    semitones: self.onset_semitones,
                },
                4 => AudioGeneratedNotePayload::ReleaseMatching(self.value),
                5 => AudioGeneratedNotePayload::Pressure(self.value),
                6 => AudioGeneratedNotePayload::ChokeMatching,
                _ => return Err(invalid_contract("invalid generated Note kind")),
            },
        };
        if self.reserved != [0; 2] || !note.valid(frames) {
            return Err(invalid_contract("invalid generated Note"));
        }
        Ok(note)
    }

    pub(super) fn realize_event(
        self,
        frames: usize,
    ) -> Result<crate::AudioGeneratedEvent, AudioProcessorHostError> {
        use crate::AudioGeneratedEvent;
        if self.kind < 8 {
            return self.realize(frames).map(AudioGeneratedEvent::Note);
        }
        if self.reserved != [0; 2] || self.native_note_id != -1 || self.onset_semitones != 0.0 {
            return Err(invalid_contract(
                "generated channel event carries Note-only fields",
            ));
        }
        let event = crate::AudioChannelEvent {
            sample_offset: self.sample_offset,
            port_index: self.port_index,
            channel: self.channel,
            ump_group: self.ump_group,
            payload: super::channel_event_wire::decode(self.kind, self.key, self.value)?,
        };
        if !event.valid(frames) {
            return Err(invalid_contract("invalid generated channel event"));
        }
        Ok(AudioGeneratedEvent::Channel(event))
    }
}

pub(super) const HEADER_BYTES: usize = size_of::<u64>();

pub(super) fn read(
    region: &[u8],
    capacity: usize,
) -> Result<&[SharedGeneratedNote], AudioProcessorHostError> {
    if capacity == 0 {
        return Ok(&[]);
    }
    let (header, body) = region
        .split_at_checked(HEADER_BYTES)
        .ok_or_else(|| invalid_contract("missing generated Note header"))?;
    let count = u64::from_le_bytes(header.try_into().unwrap());
    let count = usize::try_from(count)
        .ok()
        .filter(|count| *count <= capacity)
        .ok_or_else(|| invalid_contract("generated Note count exceeds prepared capacity"))?;
    bytemuck::try_cast_slice(
        body.get(..count * size_of::<SharedGeneratedNote>())
            .ok_or_else(|| invalid_contract("generated Note range is unavailable"))?,
    )
    .map_err(|_| invalid_contract("generated Note storage is not aligned"))
}

#[test]
fn release_selector_preserves_address_and_requires_an_admitted_port() {
    let note = AudioGeneratedNote {
        sample_offset: 7,
        native_note_id: -1,
        port_index: 2,
        channel: AudioGeneratedNote::WILDCARD,
        key: 60,
        ump_group: 0,
        payload: AudioGeneratedNotePayload::ReleaseMatching(0.25),
    };
    let wire = SharedGeneratedNote::capture(note, 8).unwrap();
    assert_eq!(wire.realize(8).unwrap(), note);
    let mut port =
        crate::processor_notes::GeneratedNotePortExtent { channels: 16, ..Default::default() };
    assert!(!port.accepts(note.into()));
    port.release_selectors = true;
    assert!(port.accepts(note.into()));
    let pressure = AudioGeneratedNote {
        payload: AudioGeneratedNotePayload::Pressure(0.75),
        ..note
    };
    let pressure_wire = SharedGeneratedNote::capture(pressure, 8).unwrap();
    assert_eq!(pressure_wire.realize(8).unwrap(), pressure);
    assert!(!port.accepts(pressure.into()));
    port.pressure = true;
    assert!(port.accepts(pressure.into()));
    assert!(SharedGeneratedNote { value: 1.01, ..pressure_wire }.realize(8).is_err());
    let signed_pressure = AudioGeneratedNote { native_note_id: -1000, channel: 3, ..pressure };
    let signed_wire = SharedGeneratedNote::capture(signed_pressure, 8).unwrap();
    assert_eq!(signed_wire.realize(8).unwrap(), signed_pressure);
    assert!(port.accepts(signed_pressure.into()));
    assert!(
        SharedGeneratedNote { native_note_id: -1000, ..pressure_wire }
            .realize(8)
            .is_err()
    );
    let grouped_pressure = AudioGeneratedNote { ump_group: 11, channel: 3, ..pressure };
    let grouped_wire = SharedGeneratedNote::capture(grouped_pressure, 8).unwrap();
    assert_eq!(grouped_wire.realize(8).unwrap(), grouped_pressure);
    assert!(!port.accepts(grouped_pressure.into()));
    port.ump_groups = true;
    assert!(port.accepts(grouped_pressure.into()));
    assert!(SharedGeneratedNote { native_note_id: 1, ..grouped_wire }.realize(8).is_err());
    assert!(
        SharedGeneratedNote { key: AudioGeneratedNote::WILDCARD, ..grouped_wire }
            .realize(8)
            .is_err()
    );
    let choke = AudioGeneratedNote {
        payload: AudioGeneratedNotePayload::ChokeMatching,
        ..note
    };
    let choke_wire = SharedGeneratedNote::capture(choke, 8).unwrap();
    assert_eq!(choke_wire.realize(8).unwrap(), choke);
    assert!(!port.accepts(choke.into()));
    port.choke_selectors = true;
    assert!(port.accepts(choke.into()));
    assert!(SharedGeneratedNote { value: 1.0, ..choke_wire }.realize(8).is_err());
    assert!(SharedGeneratedNote { native_note_id: -2, ..choke_wire }.realize(8).is_err());
    for malformed in [
        SharedGeneratedNote { native_note_id: -2, ..wire },
        SharedGeneratedNote { ump_group: 1, ..wire },
        SharedGeneratedNote { kind: 0, ..wire },
        SharedGeneratedNote { value: f64::NAN, ..wire },
        SharedGeneratedNote { onset_semitones: 1.0, ..wire },
    ] {
        assert!(malformed.realize(8).is_err());
    }
}
