//! Compact common encoding of channel messages in the fixed event carriers.

use super::invalid_contract;
use crate::{AudioChannelPayload, AudioMidiValue, AudioProcessorHostError};

pub(super) fn encode(
    payload: AudioChannelPayload,
) -> Result<(u8, u8, f64), AudioProcessorHostError> {
    use AudioChannelPayload::*;
    use AudioMidiValue::*;
    if !payload.valid() {
        return Err(invalid_contract("invalid channel message"));
    }
    Ok(match payload {
        ControlChange { controller, value: Bits7(value) } => (8, controller, f64::from(value)),
        ControlChange { controller, value: Bits32(value) } => (9, controller, f64::from(value)),
        ChannelPressure(Bits7(value)) => (10, 0, f64::from(value)),
        ChannelPressure(Bits32(value)) => (11, 0, f64::from(value)),
        PitchBend(Bits14(value)) => (12, 0, f64::from(value)),
        PitchBend(Bits32(value)) => (13, 0, f64::from(value)),
        ProgramChangeMidi1(program) => (14, program, 0.0),
        ProgramChangeMidi2 { program, bank: None } => (15, program, 0.0),
        ProgramChangeMidi2 { program, bank: Some(bank) } => (16, program, f64::from(bank)),
        _ => return Err(invalid_contract("invalid channel message precision")),
    })
}

pub(super) fn decode(
    kind: u8,
    selector: u8,
    value: f64,
) -> Result<AudioChannelPayload, AudioProcessorHostError> {
    use AudioChannelPayload::*;
    use AudioMidiValue::*;
    let invalid = || invalid_contract("invalid encoded channel message");
    let integer = value as u32;
    if value != f64::from(integer) {
        return Err(invalid());
    }
    let payload = match kind {
        8 => ControlChange {
            controller: selector,
            value: Bits7(u8::try_from(integer).map_err(|_| invalid())?),
        },
        9 => ControlChange { controller: selector, value: Bits32(integer) },
        10 if selector == 0 => {
            ChannelPressure(Bits7(u8::try_from(integer).map_err(|_| invalid())?))
        }
        11 if selector == 0 => ChannelPressure(Bits32(integer)),
        12 if selector == 0 => PitchBend(Bits14(u16::try_from(integer).map_err(|_| invalid())?)),
        13 if selector == 0 => PitchBend(Bits32(integer)),
        14 if integer == 0 => ProgramChangeMidi1(selector),
        15 if integer == 0 => ProgramChangeMidi2 { program: selector, bank: None },
        16 => ProgramChangeMidi2 {
            program: selector,
            bank: Some(u16::try_from(integer).map_err(|_| invalid())?),
        },
        _ => return Err(invalid()),
    };
    payload.valid().then_some(payload).ok_or_else(invalid)
}

#[test]
fn channel_wire_retains_integer_precision_and_has_no_note_identity() {
    use crate::{AudioChannelEvent, AudioGeneratedEvent, AudioProcessorEvent};
    use AudioChannelPayload::*;
    use AudioMidiValue::*;
    for payload in [
        ControlChange { controller: 7, value: Bits7(100) },
        ControlChange { controller: 7, value: Bits32(0xc924_9249) },
        ChannelPressure(Bits7(80)),
        ChannelPressure(Bits32(0xa082_0820)),
        PitchBend(Bits14(8192)),
        PitchBend(Bits32(0x8000_0000)),
        ProgramChangeMidi1(5),
        ProgramChangeMidi2 { program: 5, bank: None },
        ProgramChangeMidi2 { program: 5, bank: Some(0x0080) },
    ] {
        let channel = AudioChannelEvent {
            sample_offset: 7,
            port_index: 1,
            ump_group: 11,
            channel: 3,
            payload,
        };
        let input = AudioProcessorEvent::Channel(channel);
        let packed = super::protocol::SharedNoteEvent::capture_event(input, 8, 2).unwrap();
        assert_eq!(packed.realize_event(8, 2).unwrap(), input);
        assert!(super::protocol::SharedNoteEvent { native_id: 1, ..packed }
            .realize_event(8, 2)
            .is_err());
        let output = AudioGeneratedEvent::Channel(channel);
        let packed =
            super::generated_note_wire::SharedGeneratedNote::capture_event(output, 8).unwrap();
        assert_eq!(packed.realize_event(8).unwrap(), output);
    }
    for (kind, selector, value) in [
        (8, 128, 1.0),
        (10, 1, 0.0),
        (12, 0, 16384.0),
        (9, 1, f64::NAN),
        (9, 1, 1.5),
        (14, 3, 1.0),
        (16, 2, 16384.0),
    ] {
        assert!(decode(kind, selector, value).is_err());
    }
}
