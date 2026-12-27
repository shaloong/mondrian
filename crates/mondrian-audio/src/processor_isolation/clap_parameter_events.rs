//! Bounded typed parameter, Note and transport events for one native call.

#[cfg(test)]
use super::clap_note_input_contract::ClapNoteRoute;
use super::clap_note_input_contract::{ClapNoteDialect, ClapNotePorts};
#[cfg(test)]
use crate::processor_notes::TEST_NOTE_INPUT_PORTS;
use crate::{AudioChannelEvent, AudioChannelInput, AudioChannelPayload};
use crate::{AudioNoteEvent, AudioNoteInputPayload, AudioProcessorHostError};
#[cfg(test)]
use crate::{AudioNoteEventKind, AudioProcessorNoteInputPort};
use clack_host::events::event_types::{
    Midi2Event, MidiEvent, NoteChokeEvent, NoteExpressionEvent, NoteExpressionType, NoteOffEvent,
    NoteOnEvent, ParamModEvent, ParamValueEvent, TransportEvent,
};
use clack_host::events::io::InputEventBuffer;
use clack_host::events::{Event, UnknownEvent};
use clack_host::prelude::{ClapId, InputEvents, Pckn};
use std::alloc::Layout;

use super::{protocol::SharedParameterEvent, IsolatedAudioProcessorWorkerBlock};

#[cfg(test)]
const TEST_PORTS: ClapNotePorts<'static> = ClapNotePorts {
    prepared: &TEST_NOTE_INPUT_PORTS,
    routes: &[
        ClapNoteRoute { index: 0, dialect: ClapNoteDialect::Native },
        ClapNoteRoute { index: 1, dialect: ClapNoteDialect::Native },
    ],
};

const TRANSPORT_PHASE: u8 = 0;
const PARAMETER_PHASE: u8 = 1;
const NOTE_PHASE: u8 = 2;
const CLAP_PARAMETER_INPUT_EVENTS: usize = 1_048_576;

#[derive(Clone, Copy)]
pub(super) struct ClapParameterLane {
    pub(super) id: ClapId,
    pub(super) min: f64,
    pub(super) max: f64,
    pub(super) stepped: bool,
    pub(super) per_note_modulation: bool,
}

#[cfg(test)]
impl ClapParameterLane {
    pub(super) const fn unmodulated(id: ClapId, min: f64, max: f64, stepped: bool) -> Self {
        Self { id, min, max, stepped, per_note_modulation: false }
    }
}

/// Explicit 12-byte representation; never charge an assumed usize ordinal.
#[derive(Clone, Copy)]
#[repr(C)]
struct InputOrdinal {
    stream_index: u32,
    stream_ordinal: u32,
    phase: u8,
    sub_event: u8,
    reserved: [u8; 2],
}
const _: () = assert!(size_of::<InputOrdinal>() == 12);

#[derive(Clone, Copy, Default)]
struct ParameterLane {
    start: usize,
    count: usize,
    written: usize,
}

// Raw-frame indices temporarily occupy the existing ordinal backing. Exclusive
// staging exposes only fully converted SDK events, including after unwinding.
struct ParameterStage<'a> {
    events: &'a mut Vec<ParamValueEvent>,
    ordinals: &'a mut Vec<InputOrdinal>,
    converted: usize,
}

impl Drop for ParameterStage<'_> {
    fn drop(&mut self) {
        self.events.truncate(self.converted);
        self.ordinals.truncate(self.converted);
    }
}

/// SDK owners retain actual concrete type/size, without an untyped byte arena.
enum OwnedNoteEvent {
    Midi1(MidiEvent),
    Midi1BankProgram([MidiEvent; 3]),
    Midi2(Midi2Event),
    Off(NoteOffEvent),
    Choke(NoteChokeEvent),
    On(NoteOnEvent, Option<NoteExpressionEvent>),
    Expression(NoteExpressionEvent),
    Modulation(ParamModEvent),
}

impl OwnedNoteEvent {
    fn as_unknown(&self, sub_event: u8) -> Option<&UnknownEvent> {
        match (self, sub_event) {
            (Self::Midi1(event), 0) => Some(event.as_unknown()),
            (Self::Midi1BankProgram(events), index) => {
                events.as_slice().get(usize::from(index)).map(Event::as_unknown)
            }
            (Self::Midi2(event), 0) => Some(event.as_unknown()),
            (Self::Off(event), 0) => Some(event.as_unknown()),
            (Self::Choke(event), 0) => Some(event.as_unknown()),
            (Self::On(event, _), 0) => Some(event.as_unknown()),
            (Self::On(_, Some(expression)), 1) => Some(expression.as_unknown()),
            (Self::Expression(event), 0) => Some(event.as_unknown()),
            (Self::Modulation(event), 0) => Some(event.as_unknown()),
            _ => None,
        }
    }

    fn time(&self) -> u32 {
        self.as_unknown(0)
            .expect("every typed event has a first message")
            .header()
            .time()
    }

    fn native_count(&self) -> u8 {
        match self {
            Self::Midi1BankProgram(_) => 3,
            Self::On(_, Some(_)) => 2,
            _ => 1,
        }
    }
}

/// Own the typed streams and their sorted ordinals for the current block.
pub(super) struct ClapInputEvents {
    events: Vec<ParamValueEvent>,
    notes: Vec<OwnedNoteEvent>,
    transport: Vec<TransportEvent>,
    ordinals: Vec<InputOrdinal>,
    parameter_index: Vec<ParameterLane>,
    parameter_limit: usize,
    note_limit: usize,
}

// SAFETY: parameter admission rejects every nonnull native cookie. The note
// modulator constructor uses a null cookie and the other note/transport events
// contain only owned numeric SDK data. Ordinals and lane spans hold numeric
// indices/counts, never borrowed references or native pointers.
// This grants Send only to this specific owned carrier, never generic SDK events.
unsafe impl Send for ClapInputEvents {}

fn invalid(detail: &'static str) -> AudioProcessorHostError {
    AudioProcessorHostError::InvalidContract(detail.to_owned())
}

fn owner_bytes<P, N, O>(
    parameters: usize,
    notes: usize,
    ordinals: usize,
) -> Result<usize, AudioProcessorHostError> {
    let p = Layout::array::<P>(parameters)
        .map_err(|_| invalid("CLAP typed parameter reservation overflowed"))?;
    let n =
        Layout::array::<N>(notes).map_err(|_| invalid("CLAP typed note reservation overflowed"))?;
    let o = Layout::array::<O>(ordinals)
        .map_err(|_| invalid("CLAP typed ordinal reservation overflowed"))?;
    p.size()
        .checked_add(n.size())
        .and_then(|bytes| bytes.checked_add(o.size()))
        .ok_or_else(|| invalid("CLAP typed input reservation overflowed"))
}

impl ClapInputEvents {
    /// The original parameter-only constructor explicitly admits zero notes.
    #[cfg(test)]
    pub(super) fn with_capacity(limit: usize) -> Self {
        Self::try_with_note_capacity(limit, 0)
            .expect("CLAP parameter input storage must be admitted before processing")
    }

    /// Reserve all concrete owners before activation, never inside DSP callbacks.
    #[cfg(test)]
    pub(super) fn try_with_note_capacity(
        parameter_limit: usize,
        note_limit: usize,
    ) -> Result<Self, AudioProcessorHostError> {
        Self::try_with_parameter_lanes(parameter_limit, note_limit, 0)
    }

    #[cfg(test)]
    pub(super) fn try_with_parameter_lanes(
        parameter_limit: usize,
        note_limit: usize,
        parameter_lanes: usize,
    ) -> Result<Self, AudioProcessorHostError> {
        Self::try_with_transport_capacity(parameter_limit, note_limit, parameter_lanes, 0)
    }

    /// Prepare typed events and the canonical lane index before native activation.
    pub(super) fn try_with_transport_capacity(
        parameter_limit: usize,
        note_limit: usize,
        parameter_lanes: usize,
        transport_limit: usize,
    ) -> Result<Self, AudioProcessorHostError> {
        if parameter_limit > CLAP_PARAMETER_INPUT_EVENTS {
            return Err(invalid(
                "CLAP typed parameter input exceeds its worker bound",
            ));
        }
        if parameter_lanes > CLAP_PARAMETER_INPUT_EVENTS {
            return Err(invalid(
                "CLAP parameter lane index exceeds its worker bound",
            ));
        }
        let ordinal_limit = Self::note_and_parameter_ordinals(parameter_limit, note_limit)?
            .checked_add(transport_limit)
            .filter(|count| *count <= u32::MAX as usize)
            .ok_or_else(|| invalid("CLAP typed input count exceeds u32"))?;
        if note_limit > crate::AUDIO_NOTE_EVENTS_PER_BLOCK {
            return Err(invalid("CLAP typed note input exceeds its bounded subset"));
        }
        let mut events = Vec::new();
        let mut notes = Vec::new();
        let mut transport = Vec::new();
        let mut ordinals = Vec::new();
        let mut parameter_index = Vec::new();
        events
            .try_reserve_exact(parameter_limit)
            .map_err(|_| invalid("CLAP typed parameter storage unavailable"))?;
        notes
            .try_reserve_exact(note_limit)
            .map_err(|_| invalid("CLAP typed note storage unavailable"))?;
        transport
            .try_reserve_exact(transport_limit)
            .map_err(|_| invalid("CLAP transport event storage unavailable"))?;
        ordinals
            .try_reserve_exact(ordinal_limit)
            .map_err(|_| invalid("CLAP typed ordinal storage unavailable"))?;
        parameter_index
            .try_reserve_exact(parameter_lanes)
            .map_err(|_| invalid("CLAP parameter lane index unavailable"))?;
        parameter_index.resize(parameter_lanes, ParameterLane::default());
        if events.capacity() > parameter_limit
            || notes.capacity() > note_limit
            || transport.capacity() > transport_limit
            || ordinals.capacity() > ordinal_limit
            || parameter_index.capacity() > parameter_lanes
        {
            return Err(invalid("CLAP typed input owner exceeds admitted capacity"));
        }
        let owner = Self {
            events,
            notes,
            transport,
            ordinals,
            parameter_index,
            parameter_limit,
            note_limit,
        };
        if owner.allocated_bytes()?
            > Self::reservation_with_transport(
                parameter_limit,
                note_limit,
                parameter_lanes,
                transport_limit,
            )?
        {
            return Err(invalid("CLAP typed input allocation exceeds reservation"));
        }
        Ok(owner)
    }

    pub(super) fn reservation_bytes(
        parameters: usize,
        notes: usize,
    ) -> Result<usize, AudioProcessorHostError> {
        let ordinals = Self::note_and_parameter_ordinals(parameters, notes)?;
        owner_bytes::<ParamValueEvent, OwnedNoteEvent, InputOrdinal>(parameters, notes, ordinals)
    }

    fn note_and_parameter_ordinals(
        parameters: usize,
        notes: usize,
    ) -> Result<usize, AudioProcessorHostError> {
        // A banked MIDI 2 program can lower to two bank selects and a program.
        notes
            .checked_mul(3)
            .and_then(|count| count.checked_add(parameters))
            .ok_or_else(|| invalid("CLAP typed input ordinal count overflowed"))
    }

    pub(super) fn allocated_bytes(&self) -> Result<usize, AudioProcessorHostError> {
        owner_bytes::<ParamValueEvent, OwnedNoteEvent, InputOrdinal>(
            self.events.capacity(),
            self.notes.capacity(),
            self.ordinals.capacity(),
        )?
        .checked_add(Self::parameter_index_bytes(
            self.parameter_index.capacity(),
        )?)
        .and_then(|bytes| {
            bytes.checked_add(
                Layout::array::<TransportEvent>(self.transport.capacity()).ok()?.size(),
            )
        })
        .ok_or_else(|| invalid("CLAP typed input and lane index sum overflowed"))
    }

    fn parameter_index_bytes(lanes: usize) -> Result<usize, AudioProcessorHostError> {
        Layout::array::<ParameterLane>(lanes)
            .map(|layout| layout.size())
            .map_err(|_| invalid("CLAP parameter lane index reservation overflowed"))
    }

    #[cfg(test)]
    pub(super) fn prepared_reservation_bytes(
        parameters: usize,
        notes: usize,
        lanes: usize,
    ) -> Result<usize, AudioProcessorHostError> {
        Self::reservation_with_transport(parameters, notes, lanes, 0)
    }

    pub(super) fn reservation_with_transport(
        parameters: usize,
        notes: usize,
        lanes: usize,
        changes: usize,
    ) -> Result<usize, AudioProcessorHostError> {
        Self::reservation_bytes(parameters, notes)?
            .checked_add(Self::parameter_index_bytes(lanes)?)
            .and_then(|bytes| {
                bytes.checked_add(Layout::array::<TransportEvent>(changes).ok()?.size())
            })
            .and_then(|bytes| {
                bytes.checked_add(Layout::array::<InputOrdinal>(changes).ok()?.size())
            })
            .ok_or_else(|| invalid("CLAP prepared typed input reservation overflowed"))
    }

    /// Stage original records in canonical lane order using the existing ordinal
    /// backing. No values, frame references or independent automation state persist.
    pub(super) fn stage_parameters(
        &mut self,
        parameters: &[ClapParameterLane],
        block: &IsolatedAudioProcessorWorkerBlock<'_>,
    ) -> Result<(), AudioProcessorHostError> {
        if block.parameter_lane_count() != parameters.len() {
            return Err(AudioProcessorHostError::Process(
                "CLAP parameter lane count changed during processing".to_owned(),
            ));
        }
        if self.parameter_index.len() != parameters.len() {
            return Err(invalid("CLAP parameter index differs from prepared lanes"));
        }
        let records = block.parameter_event_records();
        if u32::try_from(records.len()).is_err() {
            return Err(invalid(
                "CLAP raw record index exceeds the ordinal representation",
            ));
        }
        self.clear();
        if records.is_empty() || parameters.is_empty() {
            return Ok(());
        }
        let limit = self.parameter_limit;
        // Retain one extra logical point without an extra event-sized backing.
        // Its scalar/offset must be checked before the original capacity refusal.
        let witness_limit = limit + 1;
        for lane in &mut self.parameter_index {
            lane.count = 0;
            lane.written = 0;
        }
        for event in records {
            if let Some(lane) = self.parameter_index.get_mut(event.lane as usize) {
                lane.count = lane.count.saturating_add(1).min(witness_limit);
            }
        }
        let mut count = 0;
        for lane in &mut self.parameter_index {
            lane.start = count;
            count = count.saturating_add(lane.count).min(witness_limit);
        }
        let prefix = count.min(limit);
        self.ordinals.resize(
            prefix,
            InputOrdinal {
                stream_index: 0,
                stream_ordinal: 0,
                phase: PARAMETER_PHASE,
                sub_event: 0,
                reserved: [0; 2],
            },
        );
        let mut stage = ParameterStage {
            events: &mut self.events,
            ordinals: &mut self.ordinals,
            converted: 0,
        };
        let mut witness = None;
        for (index, event) in records.iter().enumerate() {
            // Canonical Worker admission rejects unknown lanes. Bare inline
            // controls retain the original parameter_events lane filtering.
            if let Some(lane) = self.parameter_index.get_mut(event.lane as usize) {
                let destination = lane.start + lane.written;
                if destination < limit {
                    stage.ordinals[destination].stream_index = index as u32;
                    lane.written += 1;
                } else if destination == limit {
                    witness = Some(index);
                    lane.written += 1;
                }
            }
        }
        for index in 0..prefix {
            let raw = &records[stage.ordinals[index].stream_index as usize];
            let event = Self::parameter_event(parameters, raw, block.frames())?;
            // The prepared prefix cannot exceed either typed backing. Do not
            // append another ordinal: this slot is the admitted original one.
            stage.events.push(event);
            stage.ordinals[index] = InputOrdinal {
                stream_index: index as u32,
                stream_ordinal: index as u32,
                phase: PARAMETER_PHASE,
                sub_event: 0,
                reserved: [0; 2],
            };
            stage.converted += 1;
        }
        if let Some(index) = witness {
            Self::parameter_event(parameters, &records[index], block.frames())?;
            return Err(AudioProcessorHostError::Process(
                "CLAP parameter events exceed the prepared storage".to_owned(),
            ));
        }
        Ok(())
    }

    fn parameter_event(
        parameters: &[ClapParameterLane],
        event: &SharedParameterEvent,
        frames: usize,
    ) -> Result<ParamValueEvent, AudioProcessorHostError> {
        let ClapParameterLane { id, min, max, stepped, .. } = parameters[event.lane as usize];
        if event.sample_offset as usize >= frames
            || !event.value.is_finite()
            || event.value < min
            || event.value > max
            || (stepped && event.value.fract() != 0.0)
        {
            return Err(AudioProcessorHostError::Process(
                "CLAP parameter event violates its admitted contract".to_owned(),
            ));
        }
        Ok(ParamValueEvent::new(
            event.sample_offset,
            id,
            Pckn::match_all(),
            event.value,
        ))
    }

    /// Clears contents without releasing or growing any admitted owner.
    pub(super) fn clear(&mut self) {
        self.events.clear();
        self.notes.clear();
        self.transport.clear();
        self.ordinals.clear();
    }

    pub(super) fn push_transport(
        &mut self,
        event: TransportEvent,
    ) -> Result<(), AudioProcessorHostError> {
        if self.transport.len() >= self.transport.capacity()
            || self.ordinals.len() >= self.ordinals.capacity()
        {
            return Err(invalid("CLAP tempo changes exceed prepared capacity"));
        }
        let index = self.transport.len() as u32;
        self.ordinals.push(InputOrdinal {
            stream_index: index,
            stream_ordinal: index,
            phase: TRANSPORT_PHASE,
            sub_event: 0,
            reserved: [0; 2],
        });
        self.transport.push(event);
        Ok(())
    }

    /// Parameter insertion order remains its original flattened parameter stream.
    pub(super) fn try_push(&mut self, event: ParamValueEvent) -> bool {
        if !event.cookie().as_raw().is_null()
            || self.events.len() >= self.parameter_limit
            || self.ordinals.len() >= self.ordinals.capacity()
        {
            return false;
        }
        let ordinal = self.events.len() as u32;
        self.ordinals.push(InputOrdinal {
            stream_index: ordinal,
            stream_ordinal: ordinal,
            phase: PARAMETER_PHASE,
            sub_event: 0,
            reserved: [0; 2],
        });
        self.events.push(event);
        true
    }

    /// Scalar/extent rejection precedes every mutation. Native On velocity zero
    /// remains On; no wildcard input or inferred termination is manufactured.
    pub(super) fn try_push_note(
        &mut self,
        event: AudioNoteEvent,
        frames: usize,
        ports: ClapNotePorts<'_>,
        parameters: &[ClapParameterLane],
    ) -> bool {
        let index = usize::from(event.port_index);
        let Some(port) = ports.prepared.get(index) else {
            return false;
        };
        let Some(route) = ports.routes.get(index) else {
            return false;
        };
        if ports.prepared.len() > crate::AUDIO_NOTE_INPUT_PORTS
            || !event.valid(frames, ports.prepared.len())
            || !port.completion.accepts_ump_group(event.ump_group)
            || (event.ump_group != 0 && route.dialect != ClapNoteDialect::Midi2)
            || !port.accepts_payload(event.channel, event.payload)
            || self.notes.len() >= self.note_limit
            || self.ordinals.len() >= self.ordinals.capacity()
        {
            return false;
        }
        let note = match route.dialect {
            ClapNoteDialect::Midi1 => {
                let value = (event.payload.value() * 127.0).round() as u8;
                let (status, value) = match event.payload {
                    AudioNoteInputPayload::Off(_) => (0x80, value),
                    // MIDI 1 treats zero-velocity Note On as Note Off.
                    AudioNoteInputPayload::On(_) => (0x90, value.max(1)),
                    AudioNoteInputPayload::Pressure(_) => (0xa0, value),
                    _ => return false,
                };
                OwnedNoteEvent::Midi1(MidiEvent::new(
                    event.sample_offset,
                    route.index,
                    [status | event.channel, event.key, value],
                ))
            }
            ClapNoteDialect::Midi2 => {
                let velocity_word = |velocity: f64| {
                    u32::from((velocity * f64::from(u16::MAX)).round() as u16) << 16
                };
                let (status, attribute, word) = match event.payload {
                    AudioNoteInputPayload::Off(velocity) => (0x80, 0, velocity_word(velocity)),
                    AudioNoteInputPayload::On(velocity) => (0x90, 0, velocity_word(velocity)),
                    AudioNoteInputPayload::OnTuned { velocity, semitones } => {
                        let pitch = ((f64::from(event.key) + semitones) * 512.0).round();
                        if !(0.0..=f64::from(u16::MAX)).contains(&pitch)
                            || pitch / 512.0 - f64::from(event.key) != semitones
                        {
                            return false;
                        }
                        (
                            0x90,
                            0x03,
                            velocity_word(velocity) | u32::from(pitch as u16),
                        )
                    }
                    AudioNoteInputPayload::Pressure(value) => {
                        (0xa0, 0, (value * f64::from(u32::MAX)).round() as u32)
                    }
                    _ => return false,
                };
                let header = u32::from_be_bytes([
                    0x40 | event.ump_group,
                    status | event.channel,
                    event.key,
                    attribute,
                ]);
                OwnedNoteEvent::Midi2(Midi2Event::new(
                    event.sample_offset,
                    route.index,
                    [header, word, 0, 0],
                ))
            }
            ClapNoteDialect::Native => {
                let pckn = Pckn::new(
                    route.index,
                    u16::from(event.channel),
                    u16::from(event.key),
                    event.native_note_id as u32,
                );
                match event.payload {
                    AudioNoteInputPayload::Off(velocity) => {
                        OwnedNoteEvent::Off(NoteOffEvent::new(event.sample_offset, pckn, velocity))
                    }
                    AudioNoteInputPayload::Choke => {
                        OwnedNoteEvent::Choke(NoteChokeEvent::new(event.sample_offset, pckn))
                    }
                    AudioNoteInputPayload::On(velocity) => OwnedNoteEvent::On(
                        NoteOnEvent::new(event.sample_offset, pckn, velocity),
                        None,
                    ),
                    AudioNoteInputPayload::OnTuned { velocity, semitones } => {
                        if !port.accepts_payload(
                            event.channel,
                            AudioNoteInputPayload::Tuning(semitones),
                        ) || !mondrian_timeline::audio::AudioNoteExpressionKind::Tuning
                            .accepts(semitones)
                        {
                            return false;
                        }
                        OwnedNoteEvent::On(
                            NoteOnEvent::new(event.sample_offset, pckn, velocity),
                            Some(NoteExpressionEvent::new(
                                event.sample_offset,
                                pckn,
                                NoteExpressionType::Tuning,
                                semitones,
                            )),
                        )
                    }
                    AudioNoteInputPayload::Pressure(value) => {
                        OwnedNoteEvent::Expression(NoteExpressionEvent::new(
                            event.sample_offset,
                            pckn,
                            NoteExpressionType::Pressure,
                            value,
                        ))
                    }
                    AudioNoteInputPayload::Tuning(semitones) => {
                        OwnedNoteEvent::Expression(NoteExpressionEvent::new(
                            event.sample_offset,
                            pckn,
                            NoteExpressionType::Tuning,
                            semitones,
                        ))
                    }
                    AudioNoteInputPayload::TuningFromOnset { semitones, onset_semitones } => {
                        let semitones_from_key = onset_semitones + semitones;
                        if !mondrian_timeline::audio::AudioNoteExpressionKind::Tuning
                            .accepts(semitones_from_key)
                        {
                            return false;
                        }
                        OwnedNoteEvent::Expression(NoteExpressionEvent::new(
                            event.sample_offset,
                            pckn,
                            NoteExpressionType::Tuning,
                            semitones_from_key,
                        ))
                    }
                    AudioNoteInputPayload::ParameterModulation { lane, amount } => {
                        let Some(parameter) = parameters.get(usize::from(lane)) else {
                            return false;
                        };
                        if !parameter.per_note_modulation {
                            return false;
                        }
                        OwnedNoteEvent::Modulation(ParamModEvent::new(
                            event.sample_offset,
                            parameter.id,
                            pckn,
                            amount,
                        ))
                    }
                }
            }
        };
        self.push_owned_note(note)
    }

    fn push_owned_note(&mut self, note: OwnedNoteEvent) -> bool {
        let count = note.native_count();
        if self.notes.len() >= self.note_limit
            || self.ordinals.capacity() - self.ordinals.len() < usize::from(count)
        {
            return false;
        }
        let index = self.notes.len() as u32;
        let ordinal = InputOrdinal {
            stream_index: index,
            stream_ordinal: index,
            phase: NOTE_PHASE,
            sub_event: 0,
            reserved: [0; 2],
        };
        for sub_event in 0..count {
            self.ordinals.push(InputOrdinal { sub_event, ..ordinal });
        }
        self.notes.push(note);
        true
    }

    pub(super) fn try_push_channel(
        &mut self,
        event: AudioChannelEvent,
        frames: usize,
        ports: ClapNotePorts<'_>,
    ) -> bool {
        let index = usize::from(event.port_index);
        let Some(port) = ports.prepared.get(index) else {
            return false;
        };
        let Some(route) = ports.routes.get(index) else {
            return false;
        };
        if !event.valid(frames)
            || event.channel >= port.channel_count
            || !port.channel_input.accepts_group(event.ump_group)
        {
            return false;
        }
        let use_ump = match port.channel_input {
            AudioChannelInput::Midi2 => true,
            AudioChannelInput::Midi1And2 => event.ump_group != 0 || event.payload.is_midi2(),
            AudioChannelInput::Midi1 => false,
            _ => return false,
        };
        let note = if use_ump {
            OwnedNoteEvent::Midi2(Midi2Event::new(
                event.sample_offset,
                route.index,
                channel_ump(event),
            ))
        } else {
            let message = channel_midi1(event.payload, event.channel);
            let midi = |data| MidiEvent::new(event.sample_offset, route.index, data);
            if let AudioChannelPayload::ProgramChangeMidi2 { bank: Some(bank), .. } = event.payload
            {
                OwnedNoteEvent::Midi1BankProgram([
                    midi([0xb0 | event.channel, 0, (bank >> 7) as u8]),
                    midi([0xb0 | event.channel, 32, (bank & 127) as u8]),
                    midi(message),
                ])
            } else {
                OwnedNoteEvent::Midi1(midi(message))
            }
        };
        self.push_owned_note(note)
    }

    /// Merge the transport, parameter and Note streams by sample without
    /// altering order within any stream at that sample. A generated voice can
    /// start and release at one sample, so Note payload kind is not a sort key.
    pub(super) fn sort(&mut self) {
        let events = &self.events;
        let notes = &self.notes;
        let transport = &self.transport;
        self.ordinals.sort_unstable_by_key(|ordinal| {
            let index = ordinal.stream_index as usize;
            let time = match ordinal.phase {
                TRANSPORT_PHASE => transport[index].time(),
                PARAMETER_PHASE => events[index].time(),
                _ => notes[index].time(),
            };
            (
                time,
                ordinal.phase,
                ordinal.stream_ordinal,
                ordinal.sub_event,
            )
        });
    }

    pub(super) fn as_input(&self) -> InputEvents<'_> {
        InputEvents::from_buffer(self)
    }
}

impl InputEventBuffer for ClapInputEvents {
    fn len(&self) -> u32 {
        self.ordinals.len() as u32
    }

    fn get(&self, index: u32) -> Option<&UnknownEvent> {
        let ordinal = self.ordinals.get(index as usize)?;
        let index = ordinal.stream_index as usize;
        match ordinal.phase {
            TRANSPORT_PHASE => self.transport.as_slice().get(index).map(Event::as_unknown),
            PARAMETER_PHASE => self.events.as_slice().get(index).map(Event::as_unknown),
            _ => self.notes.get(index)?.as_unknown(ordinal.sub_event),
        }
    }
}

fn channel_midi1(payload: AudioChannelPayload, channel: u8) -> [u8; 3] {
    match payload {
        AudioChannelPayload::ControlChange { controller, value } => {
            [0xb0 | channel, controller, value.scaled(7) as u8]
        }
        AudioChannelPayload::ChannelPressure(value) => [0xd0 | channel, value.scaled(7) as u8, 0],
        AudioChannelPayload::PitchBend(value) => {
            let value = value.scaled(14) as u16;
            [0xe0 | channel, (value & 127) as u8, (value >> 7) as u8]
        }
        AudioChannelPayload::ProgramChangeMidi1(program)
        | AudioChannelPayload::ProgramChangeMidi2 { program, .. } => [0xc0 | channel, program, 0],
    }
}

fn channel_ump(event: AudioChannelEvent) -> [u32; 4] {
    let group = u32::from(event.ump_group) << 24;
    if !event.payload.is_midi2() {
        // Preserve MIDI 1.0 controller/bank sequences as type-2 UMP.
        let [status, first, second] = channel_midi1(event.payload, event.channel);
        return [
            u32::from_be_bytes([0x20 | event.ump_group, status, first, second]),
            0,
            0,
            0,
        ];
    }
    let address = 0x4000_0000 | group | (u32::from(event.channel) << 16);
    let (message, data) = match event.payload {
        AudioChannelPayload::ControlChange { controller, value } => {
            (0xb0_0000 | (u32::from(controller) << 8), value.integer())
        }
        AudioChannelPayload::ChannelPressure(value) => (0xd0_0000, value.integer()),
        AudioChannelPayload::PitchBend(value) => (0xe0_0000, value.integer()),
        AudioChannelPayload::ProgramChangeMidi2 { program, bank } => {
            let mut data = u32::from(program) << 24;
            if let Some(bank) = bank {
                data |= (u32::from(bank >> 7) << 8) | u32::from(bank & 127);
            }
            (0xc0_0000 | u32::from(bank.is_some()), data)
        }
        AudioChannelPayload::ProgramChangeMidi1(_) => {
            unreachable!("MIDI 1.0 program uses type-2 UMP")
        }
    };
    [address | message, data, 0, 0]
}

#[cfg(test)]
mod staging_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_voice_modulation_uses_the_same_bounded_note_stream() {
        let base = ClapParameterLane::unmodulated(ClapId::new(29), 0.0, 1.0, false);
        let lanes = [
            base,
            ClapParameterLane {
                id: ClapId::new(71),
                per_note_modulation: true,
                ..base
            },
        ];
        let first = AudioNoteEvent {
            ump_group: 0,
            sample_offset: 0,
            port_index: 0,
            channel: 1,
            key: 60,
            native_note_id: 20,
            payload: AudioNoteInputPayload::On(0.5),
        };
        let second = AudioNoteEvent { native_note_id: 21, ..first };
        // The delta is independent of the parameter's base-value range.
        let onset = AudioNoteEvent {
            payload: AudioNoteInputPayload::ParameterModulation { lane: 1, amount: -0.25 },
            ..second
        };
        let step = AudioNoteEvent {
            sample_offset: 2,
            payload: AudioNoteInputPayload::ParameterModulation { lane: 1, amount: 0.0 },
            ..second
        };
        let invalid = [
            AudioNoteInputPayload::ParameterModulation { lane: 0, amount: 0.125 },
            AudioNoteInputPayload::ParameterModulation { lane: 2, amount: 0.125 },
            AudioNoteInputPayload::ParameterModulation { lane: 1, amount: f64::NAN },
        ];
        let mut owner = ClapInputEvents::try_with_note_capacity(0, 4).unwrap();
        crate::processor_isolation::clap_worker::parameter_allocation_tests::assert_no_host_allocations(|| {
            for payload in invalid {
                assert!(!owner.try_push_note(AudioNoteEvent { payload, ..onset }, 4, TEST_PORTS, &lanes));
            }
            assert!(owner.try_push_note(first, 4, TEST_PORTS, &lanes));
            assert!(owner.try_push_note(second, 4, TEST_PORTS, &lanes));
            assert!(owner.try_push_note(onset, 4, TEST_PORTS, &lanes));
            assert!(owner.try_push_note(step, 4, TEST_PORTS, &lanes));
            assert!(!owner.try_push_note(step, 4, TEST_PORTS, &lanes));
            owner.sort();
            let input = owner.as_input();
            assert_eq!(input.len(), 4);
            let first = input.get(0).unwrap().as_event::<NoteOnEvent>().unwrap();
            let second = input.get(1).unwrap().as_event::<NoteOnEvent>().unwrap();
            assert_ne!(first.pckn().raw_note_id(), second.pckn().raw_note_id());
            for (index, offset, amount) in [(2, 0, -0.25), (3, 2, 0.0)] {
                let event = input.get(index).unwrap().as_event::<ParamModEvent>().unwrap();
                assert_eq!(event.time(), offset);
                assert_eq!(event.param_id(), Some(lanes[1].id));
                assert_eq!(event.amount(), amount);
                assert_eq!(event.pckn(), second.pckn());
                assert!(event.cookie().as_raw().is_null());
            }
        });
    }
    use clack_host::prelude::{ClapId, Pckn};

    #[test]
    fn typed_parameter_storage_preserves_equal_time_order_and_exact_capacity() {
        let mut storage = ClapInputEvents::with_capacity(4);
        let event_capacity = storage.events.capacity();
        let ordinal_capacity = storage.ordinals.capacity();
        for (time, id, value) in [(3, 17, 0.5), (0, 17, 0.25), (0, 3, 0.75), (3, 3, 1.0)] {
            assert!(storage.try_push(ParamValueEvent::new(
                time,
                ClapId::new(id),
                Pckn::match_all(),
                value,
            )));
        }
        assert!(!storage.try_push(ParamValueEvent::new(
            0,
            ClapId::new(17),
            Pckn::match_all(),
            0.0,
        )));
        storage.sort();
        let observed: Vec<_> = storage
            .as_input()
            .iter()
            .map(|event| {
                let value = event.as_event::<ParamValueEvent>().expect("typed SDK event");
                (
                    value.time(),
                    value.param_id().expect("valid ID").get(),
                    value.value(),
                )
            })
            .collect();
        assert_eq!(
            observed,
            [(0, 17, 0.25), (0, 3, 0.75), (3, 17, 0.5), (3, 3, 1.0)]
        );
        assert!(storage.as_input().get(4).is_none());
        assert_eq!(storage.events.capacity(), event_capacity);
        assert_eq!(storage.ordinals.capacity(), ordinal_capacity);
        storage.clear();
        assert!(storage.as_input().is_empty());
        assert_eq!(storage.events.capacity(), event_capacity);
        assert_eq!(storage.ordinals.capacity(), ordinal_capacity);
        assert_eq!(
            event_capacity * size_of::<ParamValueEvent>()
                + ordinal_capacity * size_of::<InputOrdinal>(),
            4 * (size_of::<ParamValueEvent>() + size_of::<InputOrdinal>()),
        );
        let mut empty = ClapInputEvents::with_capacity(0);
        assert!(!empty.try_push(ParamValueEvent::new(
            0,
            ClapId::new(17),
            Pckn::match_all(),
            0.0,
        )));
        assert!(empty.as_input().is_empty());
    }
}

#[cfg(test)]
mod cross_thread_contract_tests {
    use super::*;
    use clack_host::prelude::{ClapId, Pckn};
    use clack_host::utils::Cookie;
    #[test]
    fn null_cookie_typed_carrier_moves_only_owned_events_and_refuses_native_cookie() {
        fn require_send<T: Send>() {}
        require_send::<ClapInputEvents>();
        let mut storage = ClapInputEvents::with_capacity(2);
        let mut borrowed_cookie = 3_u8;
        let event = ParamValueEvent::new(0, ClapId::new(17), Pckn::match_all(), 0.25);
        // SAFETY: this never leaves the test or reaches a plugin. The specific
        // carrier must reject this live nonnull cookie before owning the event.
        let borrowed = unsafe {
            event.with_cookie(Cookie::from_raw((&mut borrowed_cookie as *mut u8).cast()))
        };
        assert!(!storage.try_push(borrowed));
        assert!(storage.as_input().is_empty());
        assert!(storage.try_push(event));
        storage.sort();
        std::thread::spawn(move || {
            let input = storage.as_input();
            let event = input
                .get(0)
                .expect("owned event")
                .as_event::<ParamValueEvent>()
                .expect("SDK value");
            assert!(event.cookie().as_raw().is_null());
            assert_eq!(event.value(), 0.25);
        })
        .join()
        .expect("typed carrier actual move");
        assert_eq!(borrowed_cookie, 3);
    }
}

#[cfg(test)]
mod note_input_contract_tests {
    use super::*;
    use clack_host::prelude::ClapId;

    fn note(time: u32, kind: AudioNoteEventKind, id: i32, velocity: f64) -> AudioNoteEvent {
        AudioNoteEvent {
            ump_group: 0,
            sample_offset: time,
            payload: crate::AudioNoteInputPayload::from_edge(kind, velocity),
            port_index: 1,
            channel: 3,
            key: 60,
            native_note_id: id,
        }
    }

    #[test]
    fn native_pressure_targets_one_of_two_same_pitch_voices_without_allocating() {
        let offset = 2;
        let first = note(offset, AudioNoteEventKind::On, 17, 0.5);
        let second = AudioNoteEvent { native_note_id: 18, ..first };
        let pressure_value = f64::from_bits(0x3fd5_5555_5555_5556);
        let pressure = AudioNoteEvent {
            payload: AudioNoteInputPayload::Pressure(pressure_value),
            ..second
        };
        let choke = AudioNoteEvent {
            sample_offset: 3,
            payload: AudioNoteInputPayload::Choke,
            ..second
        };
        let mut owner = ClapInputEvents::try_with_note_capacity(0, 4).unwrap();
        crate::processor_isolation::clap_worker::parameter_allocation_tests::assert_no_host_allocations(|| {
            assert!(owner.try_push_note(first, 4, TEST_PORTS, &[]));
            assert!(owner.try_push_note(second, 4, TEST_PORTS, &[]));
            assert!(owner.try_push_note(pressure, 4, TEST_PORTS, &[]));
            assert!(owner.try_push_note(choke, 4, TEST_PORTS, &[]));
            assert!(!owner.try_push_note(pressure, 4, TEST_PORTS, &[]));
            owner.sort();
        });
        let input = owner.as_input();
        for (i, id) in [17, 18].into_iter().enumerate() {
            let raw = input.get(i as u32).unwrap().as_event::<NoteOnEvent>().unwrap().as_raw();
            assert_eq!(
                (raw.header.time, raw.key, raw.note_id),
                (offset, i16::from(first.key), id)
            );
        }
        let event = input.get(2).unwrap().as_event::<NoteExpressionEvent>().unwrap();
        let raw = event.as_raw();
        assert_eq!(event.expression_type(), Some(NoteExpressionType::Pressure));
        assert_eq!(event.value().to_bits(), pressure_value.to_bits());
        assert_eq!(
            (
                raw.header.time,
                raw.port_index,
                raw.channel,
                raw.key,
                raw.note_id
            ),
            (
                offset,
                TEST_PORTS.routes[1].index as i16,
                i16::from(second.channel),
                i16::from(second.key),
                second.native_note_id,
            )
        );
        let raw_choke = input.get(3).unwrap().as_event::<NoteChokeEvent>().unwrap().as_raw();
        assert_eq!(
            (
                raw_choke.header.time,
                raw_choke.port_index,
                raw_choke.channel,
                raw_choke.key,
                raw_choke.note_id
            ),
            (
                choke.sample_offset,
                TEST_PORTS.routes[1].index as i16,
                i16::from(choke.channel),
                i16::from(choke.key),
                choke.native_note_id
            )
        );

        owner.clear();
        for dialect in [ClapNoteDialect::Midi1, ClapNoteDialect::Midi2] {
            let routes = [TEST_PORTS.routes[0], ClapNoteRoute { index: 1, dialect }];
            let ports = ClapNotePorts { routes: &routes, ..TEST_PORTS };
            assert!(!owner.try_push_note(choke, 4, ports, &[]));
            assert!(owner.as_input().is_empty());
        }
    }

    #[test]
    fn typed_mixed_input_orders_samples_and_keeps_each_streams_ties_and_zero_on() {
        let mut owner = ClapInputEvents::try_with_note_capacity(3, 4).expect("fixed owners");
        let bytes = owner.allocated_bytes().expect("actual layouts");
        assert_eq!(
            bytes,
            ClapInputEvents::reservation_bytes(3, 4).expect("reservation")
        );
        assert_eq!(size_of::<InputOrdinal>(), 12);
        assert!(owner.try_push_note(note(2, AudioNoteEventKind::On, 30, 0.0), 4, TEST_PORTS, &[]));
        assert!(owner.try_push_note(
            note(2, AudioNoteEventKind::Off, 31, 0.25),
            4,
            TEST_PORTS,
            &[]
        ));
        assert!(owner.try_push(ParamValueEvent::new(
            2,
            ClapId::new(17),
            Pckn::match_all(),
            0.25
        )));
        assert!(owner.try_push_note(note(2, AudioNoteEventKind::On, 32, 0.5), 4, TEST_PORTS, &[]));
        assert!(owner.try_push(ParamValueEvent::new(
            0,
            ClapId::new(17),
            Pckn::match_all(),
            0.75
        )));
        assert!(owner.try_push_note(
            note(2, AudioNoteEventKind::Off, 33, 0.75),
            4,
            TEST_PORTS,
            &[]
        ));
        assert!(owner.try_push(ParamValueEvent::new(
            2,
            ClapId::new(3),
            Pckn::match_all(),
            1.0
        )));
        assert!(!owner.try_push_note(note(0, AudioNoteEventKind::On, 34, 1.0), 4, TEST_PORTS, &[]));
        assert!(!owner.try_push(ParamValueEvent::new(
            0,
            ClapId::new(17),
            Pckn::match_all(),
            0.0
        )));
        owner.sort();
        let observed: Vec<_> = owner
            .as_input()
            .iter()
            .map(|event| {
                if let Some(parameter) = event.as_event::<ParamValueEvent>() {
                    (
                        parameter.time(),
                        0,
                        parameter.param_id().expect("ID").get() as i32,
                        parameter.value(),
                    )
                } else if let Some(off) = event.as_event::<NoteOffEvent>() {
                    let raw = off.as_raw();
                    assert_eq!((raw.port_index, raw.channel, raw.key), (1, 3, 60));
                    (raw.header.time, 1, raw.note_id, raw.velocity)
                } else {
                    let on = event.as_event::<NoteOnEvent>().expect("actual On owner");
                    let raw = on.as_raw();
                    assert_eq!((raw.port_index, raw.channel, raw.key), (1, 3, 60));
                    (raw.header.time, 2, raw.note_id, raw.velocity)
                }
            })
            .collect();
        assert_eq!(
            observed,
            [
                (0, 0, 17, 0.75),
                (2, 0, 17, 0.25),
                (2, 0, 3, 1.0),
                (2, 2, 30, 0.0),
                (2, 1, 31, 0.25),
                (2, 2, 32, 0.5),
                (2, 1, 33, 0.75),
            ]
        );
        assert!(owner.as_input().get(7).is_none());
        assert_eq!(
            owner.allocated_bytes().expect("no growth on full/sort"),
            bytes
        );
        owner.clear();
        assert!(owner.as_input().is_empty());
        assert_eq!(
            owner.allocated_bytes().expect("empty owners still charged"),
            bytes
        );
    }

    #[test]
    fn note_input_lowers_the_prepared_port_index_to_the_native_index() {
        let mut owner = ClapInputEvents::try_with_note_capacity(0, 1).unwrap();
        let ports = ClapNotePorts {
            prepared: &TEST_NOTE_INPUT_PORTS[1..],
            routes: &[ClapNoteRoute { index: 1, dialect: ClapNoteDialect::Native }],
        };
        let event = note(0, AudioNoteEventKind::On, 10, 0.5);
        assert!(!owner.try_push_note(event, 4, ports, &[]));
        assert!(owner.try_push_note(AudioNoteEvent { port_index: 0, ..event }, 4, ports, &[]));
        let input = owner.as_input();
        let event = input.get(0).unwrap().as_event::<NoteOnEvent>().unwrap();
        assert_eq!(event.as_raw().port_index, 1);
    }

    #[test]
    fn midi1_lowering_keeps_original_port_offset_and_off_before_zero_velocity_on() {
        use crate::AudioNoteCompletionPolicy::SuccessfulKeyOffBlock;

        let mut owner = ClapInputEvents::try_with_note_capacity(0, 3).unwrap();
        let ports = [AudioProcessorNoteInputPort {
            completion: SuccessfulKeyOffBlock,
            supports_pressure: true,
            supports_choke: false,
            channel_input: crate::AudioChannelInput::Unsupported,
            tuning_channels: 0,
            ..TEST_NOTE_INPUT_PORTS[1].clone()
        }];
        let on = AudioNoteEvent {
            port_index: 0,
            ..note(2, AudioNoteEventKind::On, 10, 0.0)
        };
        let off = AudioNoteEvent {
            payload: crate::AudioNoteInputPayload::Off(0.5),
            native_note_id: 9,
            ..on
        };
        let pressure = AudioNoteEvent {
            sample_offset: 3,
            payload: AudioNoteInputPayload::Pressure(91.0 / 127.0),
            ..on
        };
        crate::processor_isolation::clap_worker::parameter_allocation_tests::assert_no_host_allocations(|| {
            assert!(owner.try_push_note(off, 4, ClapNotePorts { prepared: &ports, routes: &[ClapNoteRoute { index: 1, dialect: ClapNoteDialect::Midi1 }] }, &[]));
            assert!(owner.try_push_note(on, 4, ClapNotePorts { prepared: &ports, routes: &[ClapNoteRoute { index: 1, dialect: ClapNoteDialect::Midi1 }] }, &[]));
            assert!(owner.try_push_note(pressure, 4, ClapNotePorts { prepared: &ports, routes: &[ClapNoteRoute { index: 1, dialect: ClapNoteDialect::Midi1 }] }, &[]));
            owner.sort();
        });
        let input = owner.as_input();
        let events = input.iter().map(|event| {
            let midi = event.as_event::<MidiEvent>().unwrap();
            (midi.time(), midi.port_index(), midi.data())
        });
        assert!(events.eq([
            (2, 1, [0x83, 60, 64]),
            (2, 1, [0x93, 60, 1]),
            (3, 1, [0xa3, 60, 91])
        ]));
    }

    #[test]
    fn midi2_lowering_preserves_groups_zero_on_and_full_velocity_word() {
        let mut owner = ClapInputEvents::try_with_note_capacity(0, 4).unwrap();
        let prepared = [AudioProcessorNoteInputPort {
            completion: crate::AudioNoteCompletionPolicy::SuccessfulUmpKeyOffBlock,
            supports_pressure: true,
            supports_choke: false,
            channel_input: crate::AudioChannelInput::Unsupported,
            tuning_channels: 0,
            ..TEST_NOTE_INPUT_PORTS[1].clone()
        }];
        let ports = ClapNotePorts {
            prepared: &prepared,
            routes: &[ClapNoteRoute { index: 5, dialect: ClapNoteDialect::Midi2 }],
        };
        let on = AudioNoteEvent {
            port_index: 0,
            ump_group: 3,
            ..note(2, AudioNoteEventKind::On, 10, 0.0)
        };
        let off = AudioNoteEvent {
            port_index: 0,
            ump_group: 9,
            ..note(2, AudioNoteEventKind::Off, 9, 0.5)
        };
        let pitched = AudioNoteEvent {
            ump_group: 11,
            payload: AudioNoteInputPayload::OnTuned { velocity: 0.0, semitones: 323.0 / 512.0 },
            ..on
        };
        let unrepresentable = AudioNoteEvent {
            payload: AudioNoteInputPayload::OnTuned { velocity: 0.0, semitones: 0.1 },
            ..pitched
        };
        let pressure = AudioNoteEvent {
            sample_offset: 3,
            payload: AudioNoteInputPayload::Pressure(
                f64::from(0x8123_4567_u32) / f64::from(u32::MAX),
            ),
            ..pitched
        };
        crate::processor_isolation::clap_worker::parameter_allocation_tests::assert_no_host_allocations(|| {
            assert!(owner.try_push_note(off, 4, ports, &[]));
            assert!(owner.try_push_note(on, 4, ports, &[]));
            assert!(!owner.try_push_note(unrepresentable, 4, ports, &[]));
            assert!(owner.try_push_note(pitched, 4, ports, &[]));
            assert!(owner.try_push_note(pressure, 4, ports, &[]));
            owner.sort();
        });
        let input = owner.as_input();
        let events = input.iter().map(|event| {
            let ump = event.as_event::<Midi2Event>().unwrap();
            (ump.time(), ump.port_index(), ump.data())
        });
        assert!(events.eq([
            (2, 5, [0x4983_3c00, 0x8000_0000, 0, 0]),
            (2, 5, [0x4393_3c00, 0, 0, 0]),
            (2, 5, [0x4b93_3c03, 0x7943, 0, 0]),
            (3, 5, [0x4ba3_3c00, 0x8123_4567, 0, 0]),
        ]));
    }

    #[test]
    fn channel_messages_share_order_and_expand_banked_programs_without_allocation() {
        use crate::AudioMidiValue::*;
        let event = AudioChannelEvent {
            sample_offset: 2,
            port_index: 0,
            ump_group: 0,
            channel: 3,
            payload: AudioChannelPayload::ProgramChangeMidi2 { program: 5, bank: Some(0x0080) },
        };
        let bend = AudioChannelEvent {
            payload: AudioChannelPayload::PitchBend(Bits32(0x8000_0000)),
            ..event
        };
        let prepared = [AudioProcessorNoteInputPort {
            completion: crate::AudioNoteCompletionPolicy::SuccessfulKeyOffBlock,
            supports_choke: false,
            channel_input: AudioChannelInput::Midi1,
            tuning_channels: 0,
            ..TEST_NOTE_INPUT_PORTS[0].clone()
        }];
        let ports = ClapNotePorts {
            prepared: &prepared,
            routes: &[ClapNoteRoute { index: 5, dialect: ClapNoteDialect::Midi1 }],
        };
        let mut owner = ClapInputEvents::try_with_note_capacity(0, 2).unwrap();
        crate::processor_isolation::clap_worker::parameter_allocation_tests::assert_no_host_allocations(|| {
            assert!(owner.try_push_channel(event, 4, ports));
            assert!(owner.try_push_channel(bend, 4, ports));
            assert!(!owner.try_push_channel(event, 4, ports));
            owner.sort();
        });
        assert!(owner
            .as_input()
            .iter()
            .map(|event| {
                let midi = event.as_event::<MidiEvent>().unwrap();
                (midi.time(), midi.port_index(), midi.data())
            })
            .eq([
                (2, 5, [0xb3, 0, 1]),
                (2, 5, [0xb3, 32, 0]),
                (2, 5, [0xc3, 5, 0]),
                (2, 5, [0xe3, 0, 64]),
            ]));
        owner.clear();
        let prepared = [AudioProcessorNoteInputPort {
            completion: crate::AudioNoteCompletionPolicy::SuccessfulUmpKeyOffBlock,
            channel_input: AudioChannelInput::Midi2,
            ..prepared[0].clone()
        }];
        let ports = ClapNotePorts {
            prepared: &prepared,
            routes: &[ClapNoteRoute { index: 5, dialect: ClapNoteDialect::Midi2 }],
        };
        let cc = AudioChannelEvent {
            ump_group: 11,
            payload: AudioChannelPayload::ControlChange { controller: 7, value: Bits7(100) },
            ..event
        };
        let banked = AudioChannelEvent { ump_group: 11, ..event };
        assert!(owner.try_push_channel(cc, 4, ports));
        assert!(owner.try_push_channel(banked, 4, ports));
        owner.sort();
        assert!(owner
            .as_input()
            .iter()
            .map(|event| event.as_event::<Midi2Event>().unwrap().data())
            .eq([[0x2bb3_0764, 0, 0, 0], [0x4bc3_0001, 0x0500_0100, 0, 0]]));
    }

    #[test]
    fn pitched_native_onset_keeps_its_expression_adjacent_without_allocating() {
        let mut owner = ClapInputEvents::try_with_note_capacity(0, 2).unwrap();
        let first = AudioNoteEvent {
            payload: AudioNoteInputPayload::OnTuned { velocity: 0.25, semitones: 323.0 / 512.0 },
            ..note(2, AudioNoteEventKind::On, 10, 0.25)
        };
        let second = note(2, AudioNoteEventKind::On, 11, 0.5);
        crate::processor_isolation::clap_worker::parameter_allocation_tests::assert_no_host_allocations(|| {
            assert!(owner.try_push_note(first, 4, TEST_PORTS, &[]));
            assert!(owner.try_push_note(second, 4, TEST_PORTS, &[]));
            owner.sort();
        });
        let input = owner.as_input();
        let mut events = input.iter();
        let on = events.next().unwrap().as_event::<NoteOnEvent>().unwrap().as_raw();
        let expression = events.next().unwrap().as_event::<NoteExpressionEvent>().unwrap().as_raw();
        let next = events.next().unwrap().as_event::<NoteOnEvent>().unwrap().as_raw();
        assert!(events.next().is_none());
        assert_eq!((on.header.time, on.note_id, next.note_id), (2, 10, 11));
        assert_eq!(
            (
                expression.header.time,
                expression.port_index,
                expression.channel,
                expression.key,
                expression.note_id
            ),
            (
                on.header.time,
                on.port_index,
                on.channel,
                on.key,
                on.note_id
            )
        );
        assert_eq!(expression.value, 323.0 / 512.0);
    }

    #[test]
    fn typed_note_input_refuses_bad_scalars_and_zero_note_default_without_mutation() {
        let mut owner = ClapInputEvents::try_with_note_capacity(0, 1).expect("fixed notes");
        let bytes = owner.allocated_bytes().expect("owner bytes");
        let good = note(0, AudioNoteEventKind::On, 10, 0.0);
        for bad in [
            AudioNoteEvent { sample_offset: 4, ..good },
            AudioNoteEvent { port_index: 2, ..good },
            AudioNoteEvent { channel: 16, ..good },
            AudioNoteEvent { key: 128, ..good },
            AudioNoteEvent { native_note_id: -1, ..good },
            AudioNoteEvent {
                payload: AudioNoteInputPayload::On(f64::NAN),
                ..good
            },
            AudioNoteEvent { payload: AudioNoteInputPayload::On(-0.1), ..good },
        ] {
            assert!(!owner.try_push_note(bad, 4, TEST_PORTS, &[]));
            assert!(owner.as_input().is_empty());
        }
        assert!(!owner.try_push_note(good, 4, ClapNotePorts::default(), &[]));
        assert!(owner.try_push_note(good, 4, TEST_PORTS, &[]));
        assert_eq!(
            owner.allocated_bytes().expect("no rejected-input growth"),
            bytes
        );
        let mut parameter_only = ClapInputEvents::with_capacity(1);
        assert!(!parameter_only.try_push_note(good, 4, TEST_PORTS, &[]));
        assert!(parameter_only.as_input().is_empty());
        assert!(
            ClapInputEvents::try_with_note_capacity(0, crate::AUDIO_NOTE_EVENTS_PER_BLOCK + 1)
                .is_err()
        );
        assert!(
            ClapInputEvents::try_with_note_capacity(CLAP_PARAMETER_INPUT_EVENTS + 1, 0).is_err()
        );
        assert!(ClapInputEvents::reservation_bytes(usize::MAX, 1).is_err());
    }
}
