//! Bounded names carried by the exact installed native processor binding.

use crate::{
    AudioProcessorAuxiliaryInputContract, AudioProcessorAuxiliaryOutputContract,
    AudioProcessorHostError, AudioProcessorPortName,
};
use std::io::{self, Read, Write};
use std::num::NonZeroU64;

const MAX_PORTS: usize = 32;
// A VST3 String128 can require three UTF-8 bytes per UTF-16 code unit.
pub(super) const NAME_BYTES: usize = 128 * 3;

/// Bounded presentation metadata in native index order.
/// Geometry comes from the exact existing or proposed port contract.
/// A zero length represents a name the host cannot present.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeAudioPortNameRows {
    bytes: [u8; Self::MAX_WIRE_BYTES],
    used: u16,
}

impl NativeAudioPortNameRows {
    const MAX_WIRE_BYTES: usize = Self::max_wire_bytes(NAME_BYTES);

    pub(super) const fn max_wire_bytes(name_bytes: usize) -> usize {
        1 + MAX_PORTS * (2 + name_bytes)
    }

    pub(super) fn new() -> Self {
        Self { bytes: [0; Self::MAX_WIRE_BYTES], used: 1 }
    }

    pub(super) fn push_native_name(&mut self, raw: &[u8]) {
        if usize::from(self.bytes[0]) >= MAX_PORTS {
            // The enclosing ABI scan rejects the excess geometry.
            return;
        }
        let name = std::str::from_utf8(raw)
            .ok()
            .and_then(AudioProcessorPortName::normalized_name)
            .filter(|name| name.len() <= NAME_BYTES)
            .unwrap_or_default();
        // The validated native scan visits at most MAX_PORTS rows.
        let start = usize::from(self.used);
        self.bytes[start..start + 2].copy_from_slice(&(name.len() as u16).to_le_bytes());
        self.bytes[start + 2..start + 2 + name.len()].copy_from_slice(name.as_bytes());
        self.used += 2 + name.len() as u16;
        self.bytes[0] += 1;
    }

    pub(super) fn push_utf16_name(&mut self, raw: &[u16; 128]) {
        let mut buffer = [0; NAME_BYTES];
        let mut used = 0;
        let units = raw.iter().copied().take_while(|&unit| unit != 0);
        for character in char::decode_utf16(units) {
            used += character
                .unwrap_or(char::REPLACEMENT_CHARACTER)
                .encode_utf8(&mut buffer[used..])
                .len();
        }
        self.push_native_name(&buffer[..used]);
    }

    pub(super) fn encoded(&self) -> &[u8] {
        &self.bytes[..usize::from(self.used)]
    }

    pub(super) fn read(
        reader: &mut impl Read,
        extent: usize,
        name_bytes: usize,
    ) -> io::Result<Self> {
        fn invalid() -> io::Error {
            io::Error::new(io::ErrorKind::InvalidData, "invalid native port names")
        }
        let name_bytes = name_bytes.min(NAME_BYTES);
        if !(1..=Self::max_wire_bytes(name_bytes)).contains(&extent) {
            return Err(invalid());
        }
        let mut names = Self::new();
        names.used = extent as u16;
        reader.read_exact(&mut names.bytes[..extent])?;
        let count = usize::from(names.bytes[0]);
        if count > MAX_PORTS {
            return Err(invalid());
        }
        let mut rows = &names.encoded()[1..];
        for _ in 0..count {
            let (length, rest) = rows.split_at_checked(2).ok_or_else(invalid)?;
            let length = usize::from(u16::from_le_bytes([length[0], length[1]]));
            let (raw, rest) = rest.split_at_checked(length).ok_or_else(invalid)?;
            let name = std::str::from_utf8(raw).map_err(|_| invalid())?;
            if length > name_bytes
                || (!name.is_empty() && AudioProcessorPortName::normalized_name(name) != Some(name))
            {
                return Err(invalid());
            }
            rows = rest;
        }
        if !rows.is_empty() {
            return Err(invalid());
        }
        Ok(names)
    }

    pub(super) fn realize_for_inputs(
        &self,
        contract: &AudioProcessorAuxiliaryInputContract,
    ) -> Result<Vec<AudioProcessorPortName>, AudioProcessorHostError> {
        Self::realize_rows(self.rows(), contract.buses.iter(), |bus| {
            Ok(bus.bus_key.clone())
        })
    }

    pub(super) fn realize_for_outputs(
        &self,
        contract: &AudioProcessorAuxiliaryOutputContract,
    ) -> Result<(Option<String>, Vec<AudioProcessorPortName>), AudioProcessorHostError> {
        let mut names = self.rows();
        let main = names
            .next()
            .ok_or_else(|| super::invalid_contract("Main output name row is missing"))?;
        let auxiliary =
            Self::realize_rows(names, contract.buses.iter(), |bus| Ok(bus.bus_key.clone()))?;
        Ok(((!main.is_empty()).then(|| main.to_owned()), auxiliary))
    }

    pub(super) fn rows(&self) -> impl ExactSizeIterator<Item = &str> {
        let mut rows = &self.encoded()[1..];
        (0..self.bytes[0]).map(move |_| {
            let length = usize::from(u16::from_le_bytes([rows[0], rows[1]]));
            let (raw, rest) = rows[2..].split_at(length);
            rows = rest;
            std::str::from_utf8(raw).expect("native scan and wire decoder normalize UTF-8")
        })
    }

    pub(super) fn realize_rows<'a, Row>(
        names: impl ExactSizeIterator<Item = &'a str>,
        keys: impl ExactSizeIterator<Item = Row>,
        mut key_for: impl FnMut(Row) -> Result<String, AudioProcessorHostError>,
    ) -> Result<Vec<AudioProcessorPortName>, AudioProcessorHostError> {
        if names.len() != keys.len() {
            return Err(super::invalid_contract(
                "Native names do not match the admitted port rows",
            ));
        }
        let mut projected = Vec::new();
        projected
            .try_reserve_exact(keys.len())
            .map_err(|_| super::invalid_contract("native port presentation allocation failed"))?;
        for (name, key) in names.zip(keys) {
            if !name.is_empty() {
                projected
                    .push(AudioProcessorPortName { bus_key: key_for(key)?, name: name.to_owned() });
            }
        }
        Ok(projected)
    }
}

/// An observation made on the already bound native owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativePortNameUpdate {
    pub(super) revision: NonZeroU64,
    main_input: [u8; NAME_BYTES],
    /// Auxiliary inputs in installed order.
    pub(super) inputs: NativeAudioPortNameRows,
    /// The Main output row followed by all auxiliary outputs, even unnamed ones.
    pub(super) outputs: NativeAudioPortNameRows,
}

impl NativePortNameUpdate {
    pub(super) fn new(revision: NonZeroU64) -> Self {
        Self {
            revision,
            main_input: [0; NAME_BYTES],
            inputs: NativeAudioPortNameRows::new(),
            outputs: NativeAudioPortNameRows::new(),
        }
    }

    pub(super) fn main_input(&self) -> Option<&str> {
        let len = self.main_input.iter().position(|&byte| byte == 0).unwrap_or(NAME_BYTES);
        if len == 0 {
            return None;
        }
        Some(std::str::from_utf8(&self.main_input[..len]).expect("validated main input label"))
    }

    pub(super) fn capture_main_input(&mut self, raw: &[u8]) {
        self.main_input.fill(0);
        if let Some(name) =
            std::str::from_utf8(raw).ok().and_then(AudioProcessorPortName::normalized_name)
            && name.len() <= NAME_BYTES
        {
            self.main_input[..name.len()].copy_from_slice(name.as_bytes());
        }
    }
}

pub(super) mod query_wire {
    use super::super::native_audio_object_wire::{read_bind_request, write_bind_request};
    use super::*;
    use crate::NativeAudioObjectBindRequest;

    const MAGIC: [u8; 4] = *b"MAP2";

    fn invalid() -> io::Error {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid native port names reply",
        )
    }

    fn read_u64(reader: &mut impl Read) -> io::Result<u64> {
        let mut bytes = [0; 8];
        reader.read_exact(&mut bytes)?;
        Ok(u64::from_le_bytes(bytes))
    }

    pub(in crate::processor_isolation) fn write_request(
        writer: &mut impl Write,
        binding: NativeAudioObjectBindRequest,
        after_revision: u64,
    ) -> io::Result<()> {
        write_bind_request(writer, binding)?;
        writer.write_all(&after_revision.to_le_bytes())?;
        writer.flush()
    }

    pub(in crate::processor_isolation) fn read_request(
        reader: &mut impl Read,
    ) -> io::Result<(NativeAudioObjectBindRequest, u64)> {
        Ok((read_bind_request(reader)?, read_u64(reader)?))
    }

    pub(in crate::processor_isolation) fn write_reply(
        writer: &mut impl Write,
        binding: NativeAudioObjectBindRequest,
        reply: Result<Option<&NativePortNameUpdate>, ()>,
    ) -> io::Result<()> {
        writer.write_all(&MAGIC)?;
        writer.write_all(&super::super::protocol::PROTOCOL_VERSION.to_le_bytes())?;
        match reply {
            Ok(Some(update)) => {
                writer.write_all(&[1])?;
                write_bind_request(writer, binding)?;
                writer.write_all(&update.revision.get().to_le_bytes())?;
                let main_input = update.main_input().unwrap_or_default().as_bytes();
                writer.write_all(&(main_input.len() as u16).to_le_bytes())?;
                writer.write_all(main_input)?;
                for names in [&update.inputs, &update.outputs] {
                    writer.write_all(&(names.encoded().len() as u16).to_le_bytes())?;
                    writer.write_all(names.encoded())?;
                }
            }
            Ok(None) => writer.write_all(&[0])?,
            Err(()) => writer.write_all(&[2])?,
        }
        writer.flush()
    }

    pub(in crate::processor_isolation) fn read_reply(
        reader: &mut impl Read,
        binding: NativeAudioObjectBindRequest,
        after_revision: u64,
    ) -> io::Result<Option<NativePortNameUpdate>> {
        let mut header = [0; 9];
        reader.read_exact(&mut header)?;
        if header[..4] != MAGIC
            || header[4..8] != super::super::protocol::PROTOCOL_VERSION.to_le_bytes()
        {
            return Err(invalid());
        }
        match header[8] {
            0 => Ok(None),
            1 => {
                if read_bind_request(reader)? != binding {
                    return Err(invalid());
                }
                let revision = NonZeroU64::new(read_u64(reader)?)
                    .filter(|revision| revision.get() > after_revision)
                    .ok_or_else(invalid)?;
                let mut length = [0; 2];
                reader.read_exact(&mut length)?;
                let length = usize::from(u16::from_le_bytes(length));
                let mut main_input = [0; NAME_BYTES];
                let bytes = main_input.get_mut(..length).ok_or_else(invalid)?;
                reader.read_exact(bytes)?;
                if !bytes.is_empty() {
                    let name = std::str::from_utf8(bytes).map_err(|_| invalid())?;
                    if AudioProcessorPortName::normalized_name(name) != Some(name) {
                        return Err(invalid());
                    }
                }
                let inputs = read_table(reader)?;
                let outputs = read_table(reader)?;
                if outputs.rows().len() == 0 {
                    return Err(invalid());
                }
                Ok(Some(NativePortNameUpdate {
                    revision,
                    main_input,
                    inputs,
                    outputs,
                }))
            }
            2 => Err(io::Error::other("native port names query failed")),
            _ => Err(invalid()),
        }
    }

    fn read_table(reader: &mut impl Read) -> io::Result<NativeAudioPortNameRows> {
        let mut length = [0; 2];
        reader.read_exact(&mut length)?;
        NativeAudioPortNameRows::read(reader, u16::from_le_bytes(length).into(), NAME_BYTES)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::NativeAudioObjectObservation;
        use std::num::NonZeroU32;

        #[test]
        fn names_reply_accepts_only_newer_complete_payload_for_the_exact_binding() {
            let binding = NativeAudioObjectBindRequest {
                binding: mondrian_core::AudioProcessorBindingId::new(),
                expected_object: NativeAudioObjectObservation::new(
                    NonZeroU32::new(7).unwrap(),
                    NonZeroU64::new(11).unwrap(),
                ),
            };
            let mut inputs = NativeAudioPortNameRows::new();
            inputs.push_native_name("侧链 🔊".as_bytes());
            let mut outputs = NativeAudioPortNameRows::new();
            outputs.push_native_name("主输出".as_bytes());
            outputs.push_utf16_name(&[0x97F3; 128]);
            let encoded = outputs.encoded();
            assert!(NativeAudioPortNameRows::read(
                &mut &encoded[..],
                encoded.len(),
                super::super::super::native_audio_port_proposal::CLAP_PORT_NAME_BYTES,
            )
            .is_err());
            let mut update = NativePortNameUpdate {
                revision: NonZeroU64::new(3).unwrap(),
                main_input: [0; NAME_BYTES],
                inputs,
                outputs,
            };
            update.capture_main_input("主输入 🎙".as_bytes());
            let mut bytes = Vec::new();
            write_reply(&mut bytes, binding, Ok(Some(&update))).unwrap();
            assert_eq!(
                read_reply(&mut bytes.as_slice(), binding, 2).unwrap(),
                Some(update)
            );
            assert!(read_reply(&mut bytes.as_slice(), binding, 3).is_err());
            let wrong = NativeAudioObjectBindRequest {
                binding: mondrian_core::AudioProcessorBindingId::new(),
                ..binding
            };
            assert!(read_reply(&mut bytes.as_slice(), wrong, 0).is_err());
            assert!(read_reply(&mut &bytes[..bytes.len() - 1], binding, 0).is_err());
        }
    }
}
