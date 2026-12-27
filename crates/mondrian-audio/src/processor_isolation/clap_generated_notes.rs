//! Translation of concrete CLAP producer events to the Session's Note domain.

use super::clap_output_events::ClapOutputRefusal as Refusal;
use crate::{
    AudioChannelEvent, AudioChannelPayload, AudioGeneratedEvent, AudioGeneratedNote,
    AudioGeneratedNotePayload, AudioMidiValue,
};
use clack_host::events::event_types::{
    Midi2Event, MidiEvent, NoteChokeEvent, NoteExpressionEvent, NoteOffEvent, NoteOnEvent,
};
use clack_host::events::{Event, UnknownEvent};

pub(super) const NATIVE_DIALECT: u32 = clap_sys::ext::note_ports::CLAP_NOTE_DIALECT_CLAP as u32;
pub(super) const MIDI1_DIALECT: u32 = clap_sys::ext::note_ports::CLAP_NOTE_DIALECT_MIDI as u32;

pub(super) const MIDI2_DIALECT: u32 = clap_sys::ext::note_ports::CLAP_NOTE_DIALECT_MIDI2 as u32;

pub(super) const ROUTABLE_DIALECTS: u32 = NATIVE_DIALECT | MIDI1_DIALECT | MIDI2_DIALECT;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ClapGeneratedOutputPort {
    pub(super) native_id: u32,
    pub(super) native_index: u16,
    pub(super) dialects: u32,
}

pub(super) fn output_contract(
    ports: &[ClapGeneratedOutputPort],
    capacity: usize,
) -> Result<crate::AudioProcessorGeneratedNoteContract, crate::AudioProcessorHostError> {
    use super::clap_discovery::invalid;
    if ports.len() > crate::AUDIO_GENERATED_NOTE_OUTPUT_PORTS {
        return Err(invalid("CLAP generated Note port count exceeds the limit"));
    }
    for (index, port) in ports.iter().enumerate() {
        if port.native_id == u32::MAX
            || port.dialects == 0
            || port.dialects & !ROUTABLE_DIALECTS != 0
            || ports[..index].iter().any(|previous| previous.native_id == port.native_id)
        {
            return Err(invalid(
                "CLAP generated Note port identity or dialect is invalid",
            ));
        }
    }
    let contract = crate::AudioProcessorGeneratedNoteContract {
        ports: ports
            .iter()
            .map(|port| crate::AudioProcessorGeneratedNotePort {
                port_key: format!("clap.note-output.{}", port.native_id),
                native_index: port.native_index,
                channel_count: 16,
                ump_groups: port.dialects & MIDI2_DIALECT != 0,
                tuning: port.dialects & NATIVE_DIALECT != 0,
                pressure: true,
                release_selectors: port.dialects & NATIVE_DIALECT != 0,
                choke_selectors: port.dialects & NATIVE_DIALECT != 0,
                channel_controls: port.dialects & (MIDI1_DIALECT | MIDI2_DIALECT) != 0,
                onset_pitch: port.dialects & MIDI2_DIALECT != 0,
            })
            .collect(),
        capacity,
    };
    contract.port_extents()?;
    Ok(contract)
}

pub(super) type GeneratedOutputRoster =
    [Option<ClapGeneratedOutputPort>; crate::AUDIO_GENERATED_NOTE_OUTPUT_PORTS];

pub(super) fn output_roster(ports: &[ClapGeneratedOutputPort]) -> GeneratedOutputRoster {
    let mut roster = [None; crate::AUDIO_GENERATED_NOTE_OUTPUT_PORTS];
    for &port in ports {
        roster[usize::from(port.native_index)] = Some(port);
    }
    roster
}

pub(super) fn scan_outputs(
    instance: &mut clack_host::prelude::PluginInstance<super::clap_worker::ClapHost>,
) -> Result<GeneratedOutputRoster, crate::AudioProcessorHostError> {
    observe_outputs(instance, None, false)
}

pub(super) fn revalidate_outputs(
    instance: &mut clack_host::prelude::PluginInstance<super::clap_worker::ClapHost>,
    expected: &GeneratedOutputRoster,
    admitted_restart: Option<super::native_request_cohort::RecordedRequestCohort>,
    names_only: bool,
) -> Result<(), crate::AudioProcessorHostError> {
    if observe_outputs(instance, admitted_restart, names_only)? != *expected {
        return Err(super::clap_discovery::unavailable(
            "CLAP Note output IDs/order/dialects changed; new prepared route required",
        ));
    }
    Ok(())
}

fn observe_outputs(
    instance: &mut clack_host::prelude::PluginInstance<super::clap_worker::ClapHost>,
    admitted_restart: Option<super::native_request_cohort::RecordedRequestCohort>,
    names_only: bool,
) -> Result<GeneratedOutputRoster, crate::AudioProcessorHostError> {
    use super::clap_discovery::{invalid, unavailable};
    use super::clap_note_port_metadata::{visit_ports, NotePortDirection};
    use clack_extensions::thread_check::HostThreadCheckImpl;
    if !names_only && instance.is_active() {
        return Err(invalid(
            "CLAP Note output census requires a deactivated instance",
        ));
    }
    let (control, before) = instance.access_shared_handler(|host| {
        host.services.note_ports.check()?;
        if !host.is_main_thread() || host.is_audio_thread() {
            return Err(unavailable(
                "CLAP Note output census requires the current main role",
            ));
        }
        Ok((host.control.clone(), host.services.note_ports.snapshot()))
    })?;
    let restart_is_current = || match admitted_restart {
        Some(expected) => control.restart_cohort() == expected,
        None => !control.restart_requested(),
    };
    if !restart_is_current()
        || names_only
            && before.flags() & !clap_sys::ext::note_ports::CLAP_NOTE_PORTS_RESCAN_NAMES as u32 != 0
    {
        return Err(unavailable(
            "CLAP Note output census has a pending configuration change",
        ));
    }
    let mut ports = [None; crate::AUDIO_GENERATED_NOTE_OUTPUT_PORTS];
    visit_ports(
        &instance.plugin_handle(),
        NotePortDirection::Output,
        restart_is_current,
        |index, _, port, _| {
            let dialects = port.supported & ROUTABLE_DIALECTS;
            if dialects != 0 {
                ports[index as usize] = Some(ClapGeneratedOutputPort {
                    native_id: port.id,
                    native_index: index as u16,
                    dialects,
                });
            }
        },
    )?;
    instance.access_shared_handler(|host| {
        if before != host.services.note_ports.snapshot() || !restart_is_current() {
            return Err(unavailable(
                "CLAP Note output ports changed during their census",
            ));
        }
        host.services.note_ports.check()
    })?;
    if ports.iter().all(Option::is_none) {
        return Err(unavailable("CLAP has no routable Note output ports"));
    }
    Ok(ports)
}

pub(super) fn push_selector(
    event: &UnknownEvent,
    outputs: &GeneratedOutputRoster,
    frames: usize,
    push: &mut dyn FnMut(AudioGeneratedEvent) -> bool,
) -> Result<(), Refusal> {
    let header = event.header().as_raw();
    let (port_index, channel, key, note_id, payload) = match header.type_ {
        NoteOffEvent::TYPE_ID => {
            let off = event.as_event::<NoteOffEvent>().ok_or(Refusal::InvalidExtent)?;
            let raw = off.as_raw();
            (
                raw.port_index,
                raw.channel,
                raw.key,
                raw.note_id,
                AudioGeneratedNotePayload::ReleaseMatching(raw.velocity),
            )
        }
        NoteChokeEvent::TYPE_ID => {
            let choke = event.as_event::<NoteChokeEvent>().ok_or(Refusal::InvalidExtent)?;
            let raw = choke.as_raw();
            (
                raw.port_index,
                raw.channel,
                raw.key,
                raw.note_id,
                AudioGeneratedNotePayload::ChokeMatching,
            )
        }
        NoteExpressionEvent::TYPE_ID => {
            let expression =
                event.as_event::<NoteExpressionEvent>().ok_or(Refusal::InvalidExtent)?;
            let raw = expression.as_raw();
            let payload = match raw.expression_id {
                clap_sys::events::CLAP_NOTE_EXPRESSION_TUNING => {
                    AudioGeneratedNotePayload::Tuning(raw.value)
                }
                clap_sys::events::CLAP_NOTE_EXPRESSION_PRESSURE => {
                    AudioGeneratedNotePayload::Pressure(raw.value)
                }
                _ => return Err(Refusal::UnsupportedEvent),
            };
            (raw.port_index, raw.channel, raw.key, raw.note_id, payload)
        }
        _ => return Err(Refusal::UnsupportedEvent),
    };
    if note_id < -1
        || port_index < -1
        || !(-1..=15).contains(&channel)
        || !(-1..=127).contains(&key)
    {
        return Err(Refusal::InvalidNoteAddress);
    }
    if header.flags & !clack_host::events::EventFlags::all().bits() != 0 {
        return Err(Refusal::InvalidNoteFlags);
    }
    // Expand only the port here. The receiving Session owns the live voices
    // at the delayed delivery sample, including notes started in prior blocks.
    let selector = AudioGeneratedNote {
        sample_offset: header.time,
        port_index: 0,
        ump_group: 0,
        channel: u8::try_from(channel).unwrap_or(AudioGeneratedNote::WILDCARD),
        key: u8::try_from(key).unwrap_or(AudioGeneratedNote::WILDCARD),
        native_note_id: note_id,
        payload,
    };
    if !selector.valid(frames) {
        return Err(Refusal::InvalidValue);
    }
    let ports = outputs.iter().flatten().filter(|port| {
        port.dialects & NATIVE_DIALECT != 0
            && (port_index == -1 || port.native_index == port_index as u16)
    });
    let mut found = false;
    for port in ports {
        found = true;
        if !push(AudioGeneratedNote { port_index: port.native_index, ..selector }.into()) {
            return Err(Refusal::Capacity);
        }
    }
    if !found {
        return Err(Refusal::InvalidNoteAddress);
    }
    Ok(())
}

pub(super) fn generated_event(
    event: &UnknownEvent,
    outputs: &GeneratedOutputRoster,
    frames: usize,
) -> Result<AudioGeneratedEvent, Refusal> {
    let header = event.header().as_raw();
    let (note, dialect) = match header.type_ {
        NoteOnEvent::TYPE_ID => {
            let event = event.as_event::<NoteOnEvent>().ok_or(Refusal::InvalidExtent)?;
            (native_on(event.as_raw())?.into(), NATIVE_DIALECT)
        }
        MidiEvent::TYPE_ID => {
            let event = event.as_event::<MidiEvent>().ok_or(Refusal::InvalidExtent)?;
            (
                midi1_performance(header.time, event.port_index(), 0, event.data())?,
                MIDI1_DIALECT,
            )
        }
        Midi2Event::TYPE_ID => {
            let event = event.as_event::<Midi2Event>().ok_or(Refusal::InvalidExtent)?;
            (ump_performance(event)?, MIDI2_DIALECT)
        }
        _ => return Err(Refusal::UnsupportedEvent),
    };
    if outputs
        .get(usize::from(note.port_index()))
        .copied()
        .flatten()
        .is_none_or(|port| port.dialects & dialect == 0)
    {
        return Err(Refusal::InvalidNoteAddress);
    }
    if header.flags & !clack_host::events::EventFlags::all().bits() != 0 {
        return Err(Refusal::InvalidNoteFlags);
    }
    if (note.sample_offset() as usize) >= frames {
        return Err(Refusal::InvalidTime);
    }
    if !note.valid(frames) {
        return Err(Refusal::InvalidValue);
    }
    Ok(note)
}

fn native_on(raw: &clap_sys::events::clap_event_note) -> Result<AudioGeneratedNote, Refusal> {
    if raw.note_id < -1
        || !(0..=15).contains(&raw.channel)
        || !(0..=127).contains(&raw.key)
        || raw.port_index < 0
    {
        return Err(Refusal::InvalidNoteAddress);
    }
    Ok(AudioGeneratedNote {
        ump_group: 0,
        sample_offset: raw.header.time,
        payload: AudioGeneratedNotePayload::On(raw.velocity),
        port_index: raw.port_index as u16,
        channel: raw.channel as u8,
        key: raw.key as u8,
        native_note_id: raw.note_id,
    })
}

fn midi1_note(
    sample_offset: u32,
    port_index: u16,
    ump_group: u8,
    [status, key, velocity]: [u8; 3],
) -> Result<AudioGeneratedNote, Refusal> {
    let value = f64::from(velocity) / 127.0;
    let payload = match (status & 0xf0, velocity) {
        (0x80, _) | (0x90, 0) => AudioGeneratedNotePayload::Off(value),
        (0x90, _) => AudioGeneratedNotePayload::On(value),
        (0xa0, _) => AudioGeneratedNotePayload::Pressure(value),
        _ => return Err(Refusal::UnsupportedEvent),
    };
    if key > 127 || velocity > 127 {
        return Err(Refusal::InvalidValue);
    }
    Ok(AudioGeneratedNote {
        ump_group,
        sample_offset,
        payload,
        port_index,
        channel: status & 0x0f,
        key,
        native_note_id: -1,
    })
}

fn midi1_performance(
    sample_offset: u32,
    port_index: u16,
    ump_group: u8,
    data: [u8; 3],
) -> Result<AudioGeneratedEvent, Refusal> {
    let [status, first, second] = data;
    let payload = match status & 0xf0 {
        0xb0 => AudioChannelPayload::ControlChange {
            controller: first,
            value: AudioMidiValue::Bits7(second),
        },
        0xc0 => AudioChannelPayload::ProgramChangeMidi1(first),
        0xd0 => AudioChannelPayload::ChannelPressure(AudioMidiValue::Bits7(first)),
        0xe0 if first <= 127 && second <= 127 => AudioChannelPayload::PitchBend(
            AudioMidiValue::Bits14(u16::from(first) | (u16::from(second) << 7)),
        ),
        0xe0 => return Err(Refusal::InvalidValue),
        _ => return midi1_note(sample_offset, port_index, ump_group, data).map(Into::into),
    };
    if !payload.valid() {
        return Err(Refusal::InvalidValue);
    }
    Ok(AudioGeneratedEvent::Channel(AudioChannelEvent {
        sample_offset,
        port_index,
        ump_group,
        channel: status & 15,
        payload,
    }))
}

fn ump_performance(event: &Midi2Event) -> Result<AudioGeneratedEvent, Refusal> {
    let [header, data, ..] = event.data();
    let [packet, status, first, second] = header.to_be_bytes();
    let group = packet & 15;
    let sample_offset = event.time();
    if packet >> 4 == 2 {
        return midi1_performance(
            sample_offset,
            event.port_index(),
            group,
            [status, first, second],
        );
    }
    if packet >> 4 != 4 {
        return Err(Refusal::UnsupportedEvent);
    }
    let payload = match status & 0xf0 {
        0xb0 if second == 0 => AudioChannelPayload::ControlChange {
            controller: first,
            value: AudioMidiValue::Bits32(data),
        },
        0xc0 if first == 0 && second <= 1 => {
            let [program, reserved, msb, lsb] = data.to_be_bytes();
            if reserved != 0 || second == 1 && (msb > 127 || lsb > 127) {
                return Err(Refusal::InvalidValue);
            }
            AudioChannelPayload::ProgramChangeMidi2 {
                program,
                bank: (second == 1).then_some((u16::from(msb) << 7) | u16::from(lsb)),
            }
        }
        0xd0 if first == 0 && second == 0 => {
            AudioChannelPayload::ChannelPressure(AudioMidiValue::Bits32(data))
        }
        0xe0 if first == 0 && second == 0 => {
            AudioChannelPayload::PitchBend(AudioMidiValue::Bits32(data))
        }
        0xb0..=0xe0 => return Err(Refusal::UnsupportedNoteRepresentation),
        _ => return ump_note(event).map(Into::into),
    };
    if !payload.valid() {
        return Err(Refusal::InvalidValue);
    }
    Ok(AudioGeneratedEvent::Channel(AudioChannelEvent {
        sample_offset,
        port_index: event.port_index(),
        ump_group: group,
        channel: status & 15,
        payload,
    }))
}

fn ump_note(event: &Midi2Event) -> Result<AudioGeneratedNote, Refusal> {
    let [header, payload, ..] = event.data();
    let [packet, status, key, attribute] = header.to_be_bytes();
    let message_type = packet >> 4;
    let ump_group = packet & 0x0f;
    let sample_offset = event.header().as_raw().time;
    let port_index = event.port_index();
    if message_type == 0x2 {
        // This 32-bit UMP carries MIDI 1.0 velocity and its zero-on convention.
        return midi1_note(
            sample_offset,
            port_index,
            ump_group,
            [status, key, attribute],
        );
    }
    if message_type != 0x4 || !matches!(status & 0xf0, 0x80 | 0x90 | 0xa0) {
        return Err(Refusal::UnsupportedEvent);
    }
    if key > 127 {
        return Err(Refusal::InvalidValue);
    }
    let velocity = (payload >> 16) as u16;
    let velocity = f64::from(velocity) / f64::from(u16::MAX);
    let note_payload = match (status & 0xf0, attribute) {
        (0x80, 0) => AudioGeneratedNotePayload::Off(velocity),
        (0x90, 0) => AudioGeneratedNotePayload::On(velocity),
        (0xa0, 0) => AudioGeneratedNotePayload::Pressure(f64::from(payload) / f64::from(u32::MAX)),
        (0x90, 0x03) => AudioGeneratedNotePayload::OnTuned {
            velocity,
            semitones: f64::from(payload as u16) / 512.0 - f64::from(key),
        },
        _ => return Err(Refusal::UnsupportedNoteRepresentation),
    };
    Ok(AudioGeneratedNote {
        ump_group,
        sample_offset,
        payload: note_payload,
        port_index,
        channel: status & 0x0f,
        key,
        native_note_id: -1,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use clack_host::events::Pckn;

    fn generated_note(
        event: &UnknownEvent,
        ports: &GeneratedOutputRoster,
        frames: usize,
    ) -> Result<AudioGeneratedNote, Refusal> {
        generated_event(event, ports, frames)?.note().ok_or(Refusal::UnsupportedEvent)
    }

    fn ports(mask: u32) -> GeneratedOutputRoster {
        output_roster(&[ClapGeneratedOutputPort { native_id: 8, native_index: 2, dialects: mask }])
    }

    #[test]
    fn midi_zero_velocity_note_on_is_a_key_addressed_off() {
        let note = MidiEvent::new(7, 2, [0x93, 60, 0]);
        assert_eq!(
            generated_note(note.as_unknown(), &ports(MIDI1_DIALECT), 8),
            Ok(AudioGeneratedNote {
                ump_group: 0,
                sample_offset: 7,
                payload: AudioGeneratedNotePayload::Off(0.0),
                port_index: 2,
                channel: 3,
                key: 60,
                native_note_id: -1,
            }),
        );
        assert_eq!(
            generated_note(note.as_unknown(), &ports(NATIVE_DIALECT), 8),
            Err(Refusal::InvalidNoteAddress),
        );
        assert_eq!(
            generated_note(note.as_unknown(), &ports(MIDI1_DIALECT), 7),
            Err(Refusal::InvalidTime),
        );
        let cc = MidiEvent::new(7, 2, [0xb3, 64, 127]);
        assert_eq!(
            generated_event(cc.as_unknown(), &ports(MIDI1_DIALECT), 8),
            Ok(AudioGeneratedEvent::Channel(AudioChannelEvent {
                sample_offset: 7,
                port_index: 2,
                ump_group: 0,
                channel: 3,
                payload: AudioChannelPayload::ControlChange {
                    controller: 64,
                    value: AudioMidiValue::Bits7(127)
                },
            })),
        );
    }

    #[test]
    fn midi_pressure_preserves_the_address_and_protocol_resolution() {
        let midi1 = MidiEvent::new(7, 2, [0xa3, 60, 91]);
        let expected = AudioGeneratedNote {
            ump_group: 0,
            sample_offset: 7,
            port_index: 2,
            channel: 3,
            key: 60,
            native_note_id: -1,
            payload: AudioGeneratedNotePayload::Pressure(91.0 / 127.0),
        };
        assert_eq!(
            generated_note(midi1.as_unknown(), &ports(MIDI1_DIALECT), 8),
            Ok(expected)
        );
        let ump = Midi2Event::new(7, 2, [0x2ba3_3c5b, 0, 0, 0]);
        assert_eq!(
            generated_note(ump.as_unknown(), &ports(MIDI2_DIALECT), 8),
            Ok(AudioGeneratedNote { ump_group: 11, ..expected })
        );
        let pressure = Midi2Event::new(7, 2, [0x4ba3_3c00, 0x8123_4567, 0, 0]);
        assert_eq!(
            generated_note(pressure.as_unknown(), &ports(MIDI2_DIALECT), 8),
            Ok(AudioGeneratedNote {
                ump_group: 11,
                payload: AudioGeneratedNotePayload::Pressure(
                    f64::from(0x8123_4567_u32) / f64::from(u32::MAX)
                ),
                ..expected
            })
        );
        let reserved = Midi2Event::new(7, 2, [0x4ba3_3c01, 0x8123_4567, 0, 0]);
        assert_eq!(
            generated_note(reserved.as_unknown(), &ports(MIDI2_DIALECT), 8),
            Err(Refusal::UnsupportedNoteRepresentation)
        );
    }

    #[test]
    fn midi2_notes_keep_zero_on_and_sixteen_bit_velocity() {
        let on = Midi2Event::new(7, 2, [0x4093_3c00, 0, 0, 0]);
        let expected = AudioGeneratedNote {
            ump_group: 0,
            sample_offset: 7,
            payload: AudioGeneratedNotePayload::On(0.0),
            port_index: 2,
            channel: 3,
            key: 60,
            native_note_id: -1,
        };
        let roster = ports(MIDI2_DIALECT);
        assert_eq!(generated_note(on.as_unknown(), &roster, 8), Ok(expected));
        let off = Midi2Event::new(7, 2, [0x4083_3c00, 0x8123_0000, 0, 0]);
        assert_eq!(
            generated_note(off.as_unknown(), &roster, 8),
            Ok(AudioGeneratedNote {
                payload: AudioGeneratedNotePayload::Off(
                    f64::from(0x8123_u16) / f64::from(u16::MAX)
                ),
                ..expected
            }),
        );
        let midi1 = Midi2Event::new(7, 2, [0x2093_3c00, 0, 0, 0]);
        assert_eq!(
            generated_note(midi1.as_unknown(), &roster, 8),
            Ok(AudioGeneratedNote {
                payload: AudioGeneratedNotePayload::Off(0.0),
                ..expected
            })
        );
        assert_eq!(
            generated_note(on.as_unknown(), &ports(MIDI1_DIALECT), 8),
            Err(Refusal::InvalidNoteAddress),
        );
    }

    #[test]
    fn ump_attributes_are_refused_while_group_addresses_are_preserved() {
        let roster = ports(MIDI2_DIALECT);
        for header in [0x4193_3c00, 0x2193_3c01] {
            let event = Midi2Event::new(0, 2, [header, 0xffff_0000, 0, 0]);
            assert_eq!(
                generated_note(event.as_unknown(), &roster, 8).unwrap().ump_group,
                1
            );
        }
        let attributed = Midi2Event::new(0, 2, [0x4193_3c01, 0xffff_0000, 0, 0]);
        assert_eq!(
            generated_note(attributed.as_unknown(), &roster, 8),
            Err(Refusal::UnsupportedNoteRepresentation),
        );
        let reserved_key_bit = Midi2Event::new(0, 2, [0x4093_bc00, 0, 0, 0]);
        assert_eq!(
            generated_note(reserved_key_bit.as_unknown(), &ports(MIDI2_DIALECT), 8),
            Err(Refusal::InvalidValue),
        );
    }

    #[test]
    fn ump_fractional_pitch_keeps_the_original_group_and_release_key() {
        let roster = ports(MIDI2_DIALECT);
        let on = Midi2Event::new(0, 2, [0x4b93_3c03, 0xb100_7943, 0, 0]);
        let off = Midi2Event::new(1, 2, [0x4b83_3c00, 0x4a00_0000, 0, 0]);
        let on = generated_note(on.as_unknown(), &roster, 2).unwrap();
        let off = generated_note(off.as_unknown(), &roster, 2).unwrap();
        assert_eq!(
            (on.port_index, on.ump_group, on.channel, on.key),
            (2, 11, 3, 60)
        );
        assert_eq!(
            (off.port_index, off.ump_group, off.channel, off.key),
            (2, 11, 3, 60)
        );
        assert_eq!(
            on.payload,
            AudioGeneratedNotePayload::OnTuned {
                velocity: f64::from(0xb100_u16) / f64::from(u16::MAX),
                semitones: 323.0 / 512.0,
            }
        );
        assert!(matches!(off.payload, AudioGeneratedNotePayload::Off(_)));
    }

    #[test]
    fn native_zero_velocity_note_on_preserves_its_type_id_and_tuple() {
        let address = Pckn::new(2_u16, 3_u16, 60_u16, 17_u32);
        let native = NoteOnEvent::new(7, address, 0.0);
        let decoded = generated_note(native.as_unknown(), &ports(NATIVE_DIALECT), 8).unwrap();
        assert_eq!(decoded.payload, AudioGeneratedNotePayload::On(0.0));
        assert_eq!(
            (
                decoded.port_index,
                decoded.channel,
                decoded.key,
                decoded.native_note_id
            ),
            (2, 3, 60, 17)
        );
        let invalid = NoteOnEvent::new(7, address, f64::NAN);
        assert_eq!(
            generated_note(invalid.as_unknown(), &ports(NATIVE_DIALECT), 8),
            Err(Refusal::InvalidValue),
        );
    }
}
