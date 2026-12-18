//! Bounded named zero-PCM control frames, separate from realtime block transport.

use super::native_audio_port_proposal::CLAP_PORT_NAME_BYTES;
use super::native_configuration_control::*;
use super::protocol::{MAX_WORKER_DETAIL_BYTES, PROTOCOL_VERSION};
use super::NativeAudioPortNameRows;
use crate::{AudioProcessorExecutionContract, AudioProcessorTail};
use mondrian_core::audio_layout::AudioSpeakerSet;
use mondrian_core::{AudioChannelLayout, NativeAudioReprepareRequest};
use std::io::{self, Read, Write};
use std::num::NonZeroU64;

const MAGIC: u32 = u32::from_le_bytes(*b"MANC");
const MAX_LANES: usize = 4096;
const MAX_STATE: usize = crate::NATIVE_AUDIO_AUTHOR_CONFIGURATION_BYTES;
const MAX_BUFFER_GRANT: usize = 1024 * 1024;
const REQUEST_SIZE: usize = 40;
// Private tag14 requests carry one canonical (ownership tag, scalar bits) pair
// for every admitted lane. This wire extent is independent of Rust Option Layout.
const VALUE_WIRE_SIZE: usize = 16;
const READY_BASE_SIZE: usize = 112;
pub(super) const VST3_TUNING_WIRE_BYTES: usize = 2 * crate::AUDIO_NOTE_INPUT_PORTS;
const READY_SIZE: usize = READY_BASE_SIZE + VST3_TUNING_WIRE_BYTES;
// Fixed inline observation; no native metadata-sized allocation in either peer.
const PORT_ROW_SIZE: usize = 16;
const PORT_ROWS_SIZE: usize = super::native_audio_port_proposal::MAX_PORTS * PORT_ROW_SIZE;
pub(super) const PORT_PROPOSAL_SIZE: usize = 20 + 2 * (4 + PORT_ROWS_SIZE);
const NOTE_PROPOSAL_SIZE: usize = 24 + 12 * crate::AUDIO_NOTE_INPUT_PORTS;
const COMBINED_PROPOSAL_SIZE: usize = NOTE_PROPOSAL_SIZE + PORT_PROPOSAL_SIZE;
const CLAP_PORT_NAMES_WIRE_LIMIT: usize =
    NativeAudioPortNameRows::max_wire_bytes(CLAP_PORT_NAME_BYTES);

fn invalid(detail: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, detail)
}

pub(super) fn put_vst3_tuning_channels(
    bytes: &mut [u8],
    request: NativeAudioReprepareRequest,
    channels: Option<[u16; crate::AUDIO_NOTE_INPUT_PORTS]>,
) -> io::Result<()> {
    if request.includes_vst3_note_expression_change() != channels.is_some() {
        return Err(invalid("restart request and VST3 tuning census differ"));
    }
    for (target, mask) in bytes.chunks_exact_mut(2).zip(channels.unwrap_or_default()) {
        target.copy_from_slice(&mask.to_le_bytes());
    }
    Ok(())
}

pub(super) fn get_vst3_tuning_channels(
    bytes: &[u8],
    request: NativeAudioReprepareRequest,
) -> io::Result<Option<[u16; crate::AUDIO_NOTE_INPUT_PORTS]>> {
    if request.includes_vst3_note_expression_change() {
        return Ok(Some(std::array::from_fn(|index| {
            u16::from_le_bytes([bytes[2 * index], bytes[2 * index + 1]])
        })));
    }
    if bytes.iter().any(|&byte| byte != 0) {
        return Err(invalid("unexpected VST3 tuning census"));
    }
    Ok(None)
}
fn u32_at(bytes: &[u8], offset: usize) -> io::Result<u32> {
    Ok(u32::from_le_bytes(
        bytes
            .get(offset..offset + 4)
            .ok_or_else(|| invalid("short u32 field"))?
            .try_into()
            .map_err(|_| invalid("short u32 field"))?,
    ))
}
fn u64_at(bytes: &[u8], offset: usize) -> io::Result<u64> {
    Ok(u64::from_le_bytes(
        bytes
            .get(offset..offset + 8)
            .ok_or_else(|| invalid("short u64 field"))?
            .try_into()
            .map_err(|_| invalid("short u64 field"))?,
    ))
}
fn usize_at(bytes: &[u8], offset: usize) -> io::Result<usize> {
    usize::try_from(u64_at(bytes, offset)?)
        .map_err(|_| invalid("control extent exceeds address space"))
}
fn put_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}
fn put_u64(bytes: &mut [u8], offset: usize, value: u64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

// Zero is Mono. Nonzero values are complete canonical named speaker sets.
pub(super) fn encode_native_port_layout(layout: AudioChannelLayout) -> io::Result<u64> {
    match layout {
        AudioChannelLayout::Mono => Ok(0),
        AudioChannelLayout::Speakers(speakers) => Ok(speakers.bits()),
        AudioChannelLayout::Discrete(_) => Err(invalid("unsupported native port layout")),
    }
}

pub(super) fn decode_native_port_layout(bits: u64) -> io::Result<AudioChannelLayout> {
    if bits == 0 {
        return Ok(AudioChannelLayout::Mono);
    }
    AudioSpeakerSet::from_bits(bits)
        .map(AudioChannelLayout::Speakers)
        .ok_or_else(|| invalid("unknown native port proposal speaker bits"))
}

fn put_request(
    bytes: &mut [u8],
    offset: usize,
    request: NativeAudioReprepareRequest,
) -> io::Result<()> {
    let (kind, flags) = match request {
        NativeAudioReprepareRequest::Vst3Restart { flags } if flags != 0 => (1, flags),
        NativeAudioReprepareRequest::ClapRestart => (2, 0),
        NativeAudioReprepareRequest::Vst3ObservedLatencyChange => (3, 0),
        _ => return Err(invalid("empty VST3 cohort")),
    };
    put_u32(bytes, offset, kind);
    put_u32(bytes, offset + 4, flags);
    Ok(())
}

fn get_request(bytes: &[u8], offset: usize) -> io::Result<NativeAudioReprepareRequest> {
    match (u32_at(bytes, offset)?, u32_at(bytes, offset + 4)?) {
        (1, flags) if flags != 0 => Ok(NativeAudioReprepareRequest::Vst3Restart { flags }),
        (2, 0) => Ok(NativeAudioReprepareRequest::ClapRestart),
        (3, 0) => Ok(NativeAudioReprepareRequest::Vst3ObservedLatencyChange),
        _ => Err(invalid("invalid native cohort ABI/flags")),
    }
}

fn put_cohort(bytes: &mut [u8], offset: usize, cohort: NativeRequestCohort) -> io::Result<()> {
    if cohort.serial == 0 {
        return Err(invalid("empty native cohort serial"));
    }
    put_u32(bytes, offset, cohort.serial);
    put_request(bytes, offset + 4, cohort.request)
}

fn get_cohort(bytes: &[u8], offset: usize) -> io::Result<NativeRequestCohort> {
    NativeRequestCohort::new(u32_at(bytes, offset)?, get_request(bytes, offset + 4)?)
        .map_err(|_| invalid("invalid native cohort serial"))
}

pub(super) const OBSERVED_REQUEST_BYTES: usize = 16;

/// Fixed nullable carrier: form, then the existing serial/request representation.
/// RequestOnly has a zero reserved serial, not a fabricated NativeRequestCohort.
pub(super) fn encode_observed_request(
    request: Option<NativeObservedRequest>,
) -> io::Result<[u8; OBSERVED_REQUEST_BYTES]> {
    let mut bytes = [0; OBSERVED_REQUEST_BYTES];
    match request {
        None => {}
        Some(NativeObservedRequest::RequestOnly(request)) => {
            put_u32(&mut bytes, 0, 1);
            put_request(&mut bytes, 8, request)?;
        }
        Some(NativeObservedRequest::Cohort(cohort)) => {
            put_u32(&mut bytes, 0, 2);
            put_cohort(&mut bytes, 4, cohort)?;
        }
    }
    Ok(bytes)
}

pub(super) fn decode_observed_request(
    bytes: &[u8; OBSERVED_REQUEST_BYTES],
) -> io::Result<Option<NativeObservedRequest>> {
    match u32_at(bytes, 0)? {
        0 if bytes.iter().all(|byte| *byte == 0) => Ok(None),
        1 if u32_at(bytes, 4)? == 0 => {
            get_request(bytes, 8).map(|request| Some(NativeObservedRequest::RequestOnly(request)))
        }
        2 => get_cohort(bytes, 4).map(|cohort| Some(NativeObservedRequest::Cohort(cohort))),
        _ => Err(invalid("invalid observed request form/serial")),
    }
}

pub(super) fn write_observed_request(
    writer: &mut impl Write,
    request: Option<NativeObservedRequest>,
) -> io::Result<()> {
    writer.write_all(&encode_observed_request(request)?)
}

pub(super) fn read_observed_request(
    reader: &mut impl Read,
) -> io::Result<Option<NativeObservedRequest>> {
    let mut bytes = [0; OBSERVED_REQUEST_BYTES];
    reader.read_exact(&mut bytes)?;
    decode_observed_request(&bytes)
}

fn write_header(writer: &mut impl Write, status: u32, extent: usize) -> io::Result<()> {
    let mut header = [0; 16];
    put_u32(&mut header, 0, MAGIC);
    put_u32(&mut header, 4, PROTOCOL_VERSION);
    put_u32(&mut header, 8, status);
    put_u32(
        &mut header,
        12,
        u32::try_from(extent).map_err(|_| invalid("control body too large"))?,
    );
    writer.write_all(&header)
}
fn read_header(reader: &mut impl Read) -> io::Result<(u32, usize)> {
    let mut header = [0; 16];
    reader.read_exact(&mut header)?;
    if u32_at(&header, 0)? != MAGIC || u32_at(&header, 4)? != PROTOCOL_VERSION {
        return Err(invalid("invalid native control reply header"));
    }
    Ok((u32_at(&header, 8)?, u32_at(&header, 12)? as usize))
}

pub(super) fn write_cohort_reply(
    writer: &mut impl Write,
    cohort: Option<NativeRequestCohort>,
) -> io::Result<()> {
    if let Some(cohort) = cohort {
        let mut bytes = [0; 12];
        put_cohort(&mut bytes, 0, cohort)?;
        write_header(writer, 1, bytes.len())?;
        writer.write_all(&bytes)?;
    } else {
        write_header(writer, 0, 0)?;
    }
    writer.flush()
}
pub(super) fn read_cohort_reply(reader: &mut impl Read) -> io::Result<Option<NativeRequestCohort>> {
    match read_header(reader)? {
        (0, 0) => Ok(None),
        (1, 12) => {
            let mut bytes = [0; 12];
            reader.read_exact(&mut bytes)?;
            Ok(Some(get_cohort(&bytes, 0)?))
        }
        _ => Err(invalid("invalid native cohort reply extent")),
    }
}

pub(super) struct OwnedControlRequest {
    cohort: NativeRequestCohort,
    token: NonZeroU64,
    values: Vec<Option<f64>>,
    state_limit: usize,
    buffer_grant: usize,
}
impl OwnedControlRequest {
    pub(super) fn value_bytes(&self) -> io::Result<usize> {
        self.values
            .capacity()
            .checked_mul(size_of::<Option<f64>>())
            .ok_or_else(|| invalid("request capacity overflow"))
    }
    pub(super) fn borrow(&self) -> io::Result<NativeConfigurationControlRequest<'_>> {
        let buffers = self.value_bytes()?;
        Ok(NativeConfigurationControlRequest {
            expected_cohort: self.cohort,
            control_token: self.token,
            canonical_constant_values: &self.values,
            configuration_limit_bytes: self.state_limit,
            control_buffer_grant_bytes: self
                .buffer_grant
                .checked_sub(buffers)
                .ok_or_else(|| invalid("request values exceed control grant"))?,
        })
    }
}
pub(super) fn validate_request(request: &NativeConfigurationControlRequest<'_>) -> io::Result<()> {
    NativeRequestCohort::new(
        request.expected_cohort.serial,
        request.expected_cohort.request,
    )
    .map_err(|_| invalid("invalid native control cohort"))?;
    let value_bytes = request
        .canonical_constant_values
        .len()
        .checked_mul(size_of::<Option<f64>>())
        .ok_or_else(|| invalid("request value extent overflow"))?;
    if request.canonical_constant_values.len() > MAX_LANES
        || request
            .canonical_constant_values
            .iter()
            .flatten()
            .any(|value| !value.is_finite())
        || request.configuration_limit_bytes == 0
        || request.configuration_limit_bytes > MAX_STATE
        || request.control_buffer_grant_bytes < value_bytes
        || request.control_buffer_grant_bytes > MAX_BUFFER_GRANT
    {
        return Err(invalid(
            "native control request exceeds admitted wire bounds",
        ));
    }
    Ok(())
}
pub(super) fn write_request(
    writer: &mut impl Write,
    request: &NativeConfigurationControlRequest<'_>,
) -> io::Result<()> {
    validate_request(request)?;
    let mut bytes = [0; REQUEST_SIZE];
    put_u64(&mut bytes, 0, request.control_token.get());
    put_cohort(&mut bytes, 8, request.expected_cohort)?;
    put_u32(
        &mut bytes,
        20,
        request.canonical_constant_values.len() as u32,
    );
    put_u64(&mut bytes, 24, request.configuration_limit_bytes as u64);
    put_u64(&mut bytes, 32, request.control_buffer_grant_bytes as u64);
    writer.write_all(&bytes)?;
    for value in request.canonical_constant_values {
        let mut lane = [0; VALUE_WIRE_SIZE];
        if let Some(value) = value {
            put_u64(&mut lane, 0, 1);
            put_u64(&mut lane, 8, value.to_bits());
        }
        writer.write_all(&lane)?;
    }
    writer.flush()
}
pub(super) fn read_request(
    reader: &mut impl Read,
    admitted_lanes: usize,
) -> io::Result<OwnedControlRequest> {
    let mut bytes = [0; REQUEST_SIZE];
    reader.read_exact(&mut bytes)?;
    let cohort = get_cohort(&bytes, 8)?;
    let token =
        NonZeroU64::new(u64_at(&bytes, 0)?).ok_or_else(|| invalid("empty native control token"))?;
    let lanes = u32_at(&bytes, 20)? as usize;
    let state_limit = usize_at(&bytes, 24)?;
    let buffer_grant = usize_at(&bytes, 32)?;
    let value_bytes = lanes
        .checked_mul(size_of::<Option<f64>>())
        .ok_or_else(|| invalid("control values overflow"))?;
    if lanes != admitted_lanes
        || lanes > MAX_LANES
        || state_limit == 0
        || state_limit > MAX_STATE
        || buffer_grant < value_bytes
        || buffer_grant > MAX_BUFFER_GRANT
    {
        return Err(invalid(
            "native control request bounds rejected before allocation",
        ));
    }
    let mut values = Vec::new();
    values
        .try_reserve_exact(lanes)
        .map_err(|_| invalid("control values allocation failed"))?;
    if values
        .capacity()
        .checked_mul(size_of::<Option<f64>>())
        .is_none_or(|actual| actual > buffer_grant)
    {
        return Err(invalid("control values actual capacity exceeds grant"));
    }
    for _ in 0..lanes {
        let mut lane = [0; VALUE_WIRE_SIZE];
        reader.read_exact(&mut lane)?;
        let bits = u64_at(&lane, 8)?;
        let value = match u64_at(&lane, 0)? {
            0 if bits == 0 => None,
            1 => {
                let value = f64::from_bits(bits);
                if !value.is_finite() {
                    return Err(invalid("nonfinite native control scalar"));
                }
                Some(value)
            }
            _ => return Err(invalid("noncanonical native control ownership tag")),
        };
        values.push(value);
    }
    Ok(OwnedControlRequest { cohort, token, values, state_limit, buffer_grant })
}

pub(super) fn refusal_tag(refusal: NativeConfigurationRefusal) -> u32 {
    match refusal {
        NativeConfigurationRefusal::UnsupportedAdapter => 1,
        NativeConfigurationRefusal::SerialExhausted => 2,
        NativeConfigurationRefusal::UnsupportedRequest => 3,
        NativeConfigurationRefusal::UnsupportedConstantProfile => 4,
        NativeConfigurationRefusal::MetadataChanged => 5,
        NativeConfigurationRefusal::ConfigurationUnavailable => 6,
        NativeConfigurationRefusal::ConfigurationTooLarge => 7,
        NativeConfigurationRefusal::BufferGrantExceeded => 8,
        NativeConfigurationRefusal::AwaitingInstallation => 9,
        NativeConfigurationRefusal::HostAllocationUnavailable => 10,
    }
}
pub(super) fn refusal_from_tag(tag: u32) -> io::Result<NativeConfigurationRefusal> {
    Ok(match tag {
        1 => NativeConfigurationRefusal::UnsupportedAdapter,
        2 => NativeConfigurationRefusal::SerialExhausted,
        3 => NativeConfigurationRefusal::UnsupportedRequest,
        4 => NativeConfigurationRefusal::UnsupportedConstantProfile,
        5 => NativeConfigurationRefusal::MetadataChanged,
        6 => NativeConfigurationRefusal::ConfigurationUnavailable,
        7 => NativeConfigurationRefusal::ConfigurationTooLarge,
        8 => NativeConfigurationRefusal::BufferGrantExceeded,
        9 => NativeConfigurationRefusal::AwaitingInstallation,
        10 => NativeConfigurationRefusal::HostAllocationUnavailable,
        _ => return Err(invalid("unknown native configuration refusal")),
    })
}

#[expect(
    clippy::large_enum_variant,
    reason = "Keep the admitted control outcome inline through the existing bounded wire encoder."
)]
pub(super) enum ControlReply {
    Outcome(NativeConfigurationControlOutcome),
    Failed(String),
}
pub(super) fn encode_port_proposal(
    proposal: super::NativeAudioPortProposal,
) -> io::Result<[u8; PORT_PROPOSAL_SIZE]> {
    if !proposal.is_clap() && proposal.outputs().len() == 0 {
        return Err(invalid("VST3 port proposal has no primary output"));
    }
    // Validate everything before publishing even the response header.
    let mut checked =
        super::NativeAudioPortProposal::new(proposal.observed_cohort, proposal.control_token)
            .map_err(invalid)?;
    let mut bytes = [0; PORT_PROPOSAL_SIZE];
    put_u64(&mut bytes, 0, proposal.control_token.get());
    put_cohort(&mut bytes, 8, proposal.observed_cohort)?;
    let (input_bytes, output_bytes) = bytes[20..].split_at_mut(4 + PORT_ROWS_SIZE);
    encode_ports(input_bytes, proposal.inputs(), |port| checked.push(port))?;
    encode_ports(output_bytes, proposal.outputs(), |port| {
        checked.push_output(port)
    })?;
    Ok(bytes)
}

fn encode_ports<'a>(
    bytes: &mut [u8],
    ports: impl ExactSizeIterator<Item = &'a super::NativeAudioPort>,
    mut push: impl FnMut(super::NativeAudioPort) -> Result<(), &'static str>,
) -> io::Result<()> {
    put_u32(bytes, 0, ports.len() as u32);
    for (index, port) in ports.enumerate() {
        push(*port).map_err(invalid)?;
        let offset = 4 + index * PORT_ROW_SIZE;
        put_u32(bytes, offset, port.native_id);
        put_u32(bytes, offset + 4, u32::from(port.is_main));
        put_u64(
            bytes,
            offset + 8,
            encode_native_port_layout(port.channel_layout)?,
        );
    }
    Ok(())
}

pub(super) fn decode_port_proposal(
    bytes: &[u8; PORT_PROPOSAL_SIZE],
) -> io::Result<super::NativeAudioPortProposal> {
    let token = NonZeroU64::new(u64_at(bytes, 0)?)
        .ok_or_else(|| invalid("empty native port proposal token"))?;
    let cohort = get_cohort(bytes, 8)?;
    let mut proposal = super::NativeAudioPortProposal::new(cohort, token).map_err(invalid)?;
    let (input_bytes, output_bytes) = bytes[20..].split_at(4 + PORT_ROWS_SIZE);
    decode_ports(input_bytes, |port| proposal.push(port))?;
    decode_ports(output_bytes, |port| proposal.push_output(port))?;
    if !proposal.is_clap() && proposal.outputs().len() == 0 {
        return Err(invalid("VST3 port proposal has no primary output"));
    }
    Ok(proposal)
}

fn decode_ports(
    bytes: &[u8],
    mut push: impl FnMut(super::NativeAudioPort) -> Result<(), &'static str>,
) -> io::Result<()> {
    let count = u32_at(bytes, 0)? as usize;
    if count > super::native_audio_port_proposal::MAX_PORTS
        || bytes[4 + count * PORT_ROW_SIZE..].iter().any(|&byte| byte != 0)
    {
        return Err(invalid(
            "invalid native port proposal count or reserved rows",
        ));
    }
    for index in 0..count {
        let offset = 4 + index * PORT_ROW_SIZE;
        let is_main = match u32_at(bytes, offset + 4)? {
            0 => false,
            1 => true,
            _ => return Err(invalid("unknown native port proposal role")),
        };
        push(super::NativeAudioPort {
            native_id: u32_at(bytes, offset)?,
            channel_layout: decode_native_port_layout(u64_at(bytes, offset + 8)?)?,
            is_main,
        })
        .map_err(invalid)?;
    }
    Ok(())
}

fn encode_note_proposal(
    proposal: super::NativeClapNoteInputProposal,
) -> io::Result<[u8; NOTE_PROPOSAL_SIZE]> {
    use crate::AudioNoteCompletionPolicy::*;
    let mut checked =
        super::NativeClapNoteInputProposal::new(proposal.observed_cohort, proposal.control_token)
            .map_err(invalid)?;
    let mut bytes = [0; NOTE_PROPOSAL_SIZE];
    put_u64(&mut bytes, 0, proposal.control_token.get());
    put_cohort(&mut bytes, 8, proposal.observed_cohort)?;
    put_u32(&mut bytes, 20, proposal.ports().len() as u32);
    for (index, port) in proposal.ports().enumerate() {
        checked.push(*port).map_err(invalid)?;
        let offset = 24 + index * 12;
        put_u32(&mut bytes, offset, port.native_id);
        put_u32(&mut bytes, offset + 4, u32::from(port.native_index));
        let rule = match port.completion {
            NativeEnd => 1,
            SuccessfulKeyOffBlock => 2,
            SuccessfulOffBlock => 3,
            SuccessfulUmpKeyOffBlock => 4,
        };
        let controls = match port.channel_input {
            crate::AudioChannelInput::Unsupported => 0,
            crate::AudioChannelInput::Midi1 => 1,
            crate::AudioChannelInput::Midi2 => 2,
            crate::AudioChannelInput::Midi1And2 => 3,
            crate::AudioChannelInput::Vst3Mapped => {
                return Err(invalid("invalid CLAP channel delivery"))
            }
        };
        put_u32(&mut bytes, offset + 8, rule | (controls << 8));
    }
    Ok(bytes)
}

fn decode_note_proposal(
    bytes: &[u8; NOTE_PROPOSAL_SIZE],
    request: &NativeConfigurationControlRequest<'_>,
) -> io::Result<super::NativeClapNoteInputProposal> {
    let token = NonZeroU64::new(u64_at(bytes, 0)?)
        .ok_or_else(|| invalid("empty CLAP Note proposal token"))?;
    let cohort = get_cohort(bytes, 8)?;
    if token != request.control_token || cohort != request.expected_cohort {
        return Err(invalid("CLAP Note proposal identity mismatch"));
    }
    decode_note_rows(bytes, cohort, token)
}

fn decode_note_rows(
    bytes: &[u8; NOTE_PROPOSAL_SIZE],
    cohort: NativeRequestCohort,
    token: NonZeroU64,
) -> io::Result<super::NativeClapNoteInputProposal> {
    use crate::AudioNoteCompletionPolicy::*;
    let mut proposal = super::NativeClapNoteInputProposal::new(cohort, token).map_err(invalid)?;
    let count = u32_at(bytes, 20)? as usize;
    if count > crate::AUDIO_NOTE_INPUT_PORTS
        || bytes[24 + count * 12..].iter().any(|&byte| byte != 0)
    {
        return Err(invalid("invalid CLAP Note proposal count or reserved rows"));
    }
    for index in 0..count {
        let offset = 24 + index * 12;
        let rule = u32_at(bytes, offset + 8)?;
        if rule & !0xffff != 0 {
            return Err(invalid("invalid CLAP Note proposal flags"));
        }
        proposal
            .push(super::NativeClapNoteInput {
                native_id: u32_at(bytes, offset)?,
                native_index: u16::try_from(u32_at(bytes, offset + 4)?)
                    .map_err(|_| invalid("invalid CLAP Note proposal index"))?,
                completion: match rule & 0xff {
                    1 => NativeEnd,
                    2 => SuccessfulKeyOffBlock,
                    3 => SuccessfulOffBlock,
                    4 => SuccessfulUmpKeyOffBlock,
                    _ => return Err(invalid("invalid CLAP Note proposal completion")),
                },
                channel_input: match rule >> 8 {
                    0 => crate::AudioChannelInput::Unsupported,
                    1 => crate::AudioChannelInput::Midi1,
                    2 => crate::AudioChannelInput::Midi2,
                    3 => crate::AudioChannelInput::Midi1And2,
                    _ => return Err(invalid("invalid CLAP channel delivery")),
                },
            })
            .map_err(invalid)?;
    }
    Ok(proposal)
}

pub(super) fn write_note_stage_request(
    writer: &mut impl Write,
    proposal: super::NativeClapNoteInputProposal,
    grant: usize,
) -> io::Result<()> {
    writer.write_all(&encode_note_proposal(proposal)?)?;
    writer.write_all(&(grant as u64).to_le_bytes())?;
    writer.flush()
}

pub(super) fn read_note_stage_request(
    reader: &mut impl Read,
) -> io::Result<(super::NativeClapNoteInputProposal, usize)> {
    let mut bytes = [0; NOTE_PROPOSAL_SIZE];
    let mut grant = [0; 8];
    reader.read_exact(&mut bytes)?;
    reader.read_exact(&mut grant)?;
    let token = NonZeroU64::new(u64_at(&bytes, 0)?)
        .ok_or_else(|| invalid("empty CLAP Note stage token"))?;
    let proposal = decode_note_rows(&bytes, get_cohort(&bytes, 8)?, token)?;
    let grant = usize::try_from(u64::from_le_bytes(grant))
        .map_err(|_| invalid("CLAP Note stage grant exceeds usize"))?;
    Ok((proposal, grant))
}

pub(super) fn write_note_stage_reply(
    writer: &mut impl Write,
    outcome: &Result<Result<usize, NativeConfigurationRefusal>, crate::AudioProcessorHostError>,
) -> io::Result<()> {
    match outcome {
        Ok(Ok(bytes)) => {
            write_header(writer, 0, 8)?;
            writer.write_all(&(*bytes as u64).to_le_bytes())?;
        }
        Ok(Err(refusal)) => {
            write_header(writer, 2, 4)?;
            writer.write_all(&refusal_tag(*refusal).to_le_bytes())?;
        }
        Err(error) => return write_reply(writer, ControlReply::Failed(error.to_string())),
    }
    writer.flush()
}

pub(super) fn read_note_stage_reply(
    reader: &mut impl Read,
    grant: usize,
) -> io::Result<Result<usize, NativeConfigurationRefusal>> {
    match read_header(reader)? {
        (0, 8) => {
            let mut bytes = [0; 8];
            reader.read_exact(&mut bytes)?;
            let bytes = usize::try_from(u64::from_le_bytes(bytes))
                .map_err(|_| invalid("CLAP Note stage receipt exceeds usize"))?;
            if bytes > grant {
                return Err(invalid("CLAP Note stage receipt exceeds grant"));
            }
            Ok(Ok(bytes))
        }
        (2, 4) => {
            let mut bytes = [0; 4];
            reader.read_exact(&mut bytes)?;
            Ok(Err(refusal_from_tag(u32::from_le_bytes(bytes))?))
        }
        (3, extent) if extent <= MAX_WORKER_DETAIL_BYTES => {
            let mut bytes = vec![0; extent];
            reader.read_exact(&mut bytes)?;
            Err(io::Error::other(
                String::from_utf8_lossy(&bytes).into_owned(),
            ))
        }
        _ => Err(invalid("invalid CLAP Note stage reply")),
    }
}

pub(super) fn write_reply(writer: &mut impl Write, reply: ControlReply) -> io::Result<()> {
    match reply {
        ControlReply::Outcome(NativeConfigurationControlOutcome::AudioPortsChanged(proposal)) => {
            let bytes = encode_port_proposal(proposal)?;
            write_header(writer, 4, PORT_PROPOSAL_SIZE)?;
            writer.write_all(&bytes)?;
        }
        ControlReply::Outcome(NativeConfigurationControlOutcome::ClapNoteInputsChanged {
            notes,
            audio,
        }) => {
            let notes_bytes = encode_note_proposal(notes)?;
            if let Some(audio) = audio {
                if audio.observed_cohort != notes.observed_cohort
                    || audio.control_token != notes.control_token
                {
                    return Err(invalid("CLAP port proposals have different identities"));
                }
                let audio_bytes = encode_port_proposal(audio)?;
                write_header(writer, 5, COMBINED_PROPOSAL_SIZE)?;
                writer.write_all(&notes_bytes)?;
                writer.write_all(&audio_bytes)?;
            } else {
                write_header(writer, 5, NOTE_PROPOSAL_SIZE)?;
                writer.write_all(&notes_bytes)?;
            }
        }
        ControlReply::Outcome(NativeConfigurationControlOutcome::ReadyForInstall(candidate)) => {
            let names = candidate.input_port_names.as_ref();
            if names.is_some() && candidate.format != NativeConfigurationFormat::ClapState {
                return Err(invalid("only CLAP may report inactive input names"));
            }
            let names = names.map_or(&[][..], NativeAudioPortNameRows::encoded);
            if candidate.configuration.len() > MAX_STATE
                || candidate.buffers.configuration_capacity_bytes
                    != candidate.configuration.capacity()
            {
                return Err(invalid(
                    "native configuration exceeds wire bound or contradicts its capacity receipt",
                ));
            }
            let mut bytes = [0; READY_SIZE];
            put_vst3_tuning_channels(
                &mut bytes[READY_BASE_SIZE..],
                candidate.serviced_cohort.request,
                candidate.vst3_tuning_channels,
            )?;
            put_u64(&mut bytes, 0, candidate.control_token.get());
            put_cohort(&mut bytes, 8, candidate.serviced_cohort)?;
            put_u32(
                &mut bytes,
                20,
                match candidate.format {
                    NativeConfigurationFormat::Vst3ComponentAndController => 1,
                    NativeConfigurationFormat::ClapState => 2,
                },
            );
            let contract = candidate.observed_contract;
            put_u64(&mut bytes, 24, contract.algorithmic_latency_frames() as u64);
            let (kind, frames) = match contract.tail() {
                AudioProcessorTail::None => (0, 0),
                AudioProcessorTail::Finite(frames) => (1, frames as u64),
                AudioProcessorTail::Infinite => (2, 0),
            };
            put_u32(&mut bytes, 32, kind);
            put_u64(&mut bytes, 40, frames);
            put_u32(
                &mut bytes,
                48,
                u32::from(contract.requires_state_entry())
                    | (u32::from(contract.realtime_capable()) << 1)
                    | (u32::from(contract.offline_capable()) << 2),
            );
            put_u64(&mut bytes, 56, contract.session_scratch_bytes() as u64);
            put_u64(
                &mut bytes,
                64,
                candidate.buffers.request_value_capacity_bytes as u64,
            );
            put_u64(
                &mut bytes,
                72,
                candidate.buffers.capture_payload_bytes as u64,
            );
            put_u64(
                &mut bytes,
                80,
                candidate.buffers.configuration_capacity_bytes as u64,
            );
            put_u64(&mut bytes, 88, candidate.configuration.len() as u64);
            put_u32(&mut bytes, 96, names.len() as u32);
            write_header(
                writer,
                0,
                READY_SIZE + candidate.configuration.len() + names.len(),
            )?;
            writer.write_all(&bytes)?;
            writer.write_all(names)?;
            writer.write_all(&candidate.configuration)?;
        }
        ControlReply::Outcome(NativeConfigurationControlOutcome::StillPending(cohort)) => {
            if let Some(cohort) = cohort {
                let mut bytes = [0; 12];
                put_cohort(&mut bytes, 0, cohort)?;
                write_header(writer, 1, bytes.len())?;
                writer.write_all(&bytes)?;
            } else {
                write_header(writer, 1, 0)?;
            }
        }
        ControlReply::Outcome(NativeConfigurationControlOutcome::CapabilityRefused(refusal)) => {
            write_header(writer, 2, 4)?;
            writer.write_all(&refusal_tag(refusal).to_le_bytes())?;
        }
        ControlReply::Failed(mut detail) => {
            let mut length = detail.len().min(MAX_WORKER_DETAIL_BYTES);
            while !detail.is_char_boundary(length) {
                length -= 1;
            }
            detail.truncate(length);
            write_header(writer, 3, length)?;
            writer.write_all(detail.as_bytes())?;
        }
    }
    writer.flush()
}
pub(super) fn read_reply(
    reader: &mut impl Read,
    request: &NativeConfigurationControlRequest<'_>,
) -> io::Result<ControlReply> {
    let (status, extent) = read_header(reader)?;
    match (status, extent) {
        (5, NOTE_PROPOSAL_SIZE | COMBINED_PROPOSAL_SIZE) => {
            let mut bytes = [0; NOTE_PROPOSAL_SIZE];
            reader.read_exact(&mut bytes)?;
            let notes = decode_note_proposal(&bytes, request)?;
            let audio = if extent == COMBINED_PROPOSAL_SIZE {
                let mut bytes = [0; PORT_PROPOSAL_SIZE];
                reader.read_exact(&mut bytes)?;
                let proposal = decode_port_proposal(&bytes)?;
                if proposal.observed_cohort != notes.observed_cohort
                    || proposal.control_token != notes.control_token
                {
                    return Err(invalid("CLAP port proposals have different identities"));
                }
                Some(proposal)
            } else {
                None
            };
            Ok(ControlReply::Outcome(
                NativeConfigurationControlOutcome::ClapNoteInputsChanged { notes, audio },
            ))
        }
        (4, PORT_PROPOSAL_SIZE) => {
            let mut bytes = [0; PORT_PROPOSAL_SIZE];
            reader.read_exact(&mut bytes)?;
            let proposal = decode_port_proposal(&bytes)?;
            if proposal.control_token != request.control_token
                || proposal.observed_cohort != request.expected_cohort
            {
                return Err(invalid("native port proposal identity mismatch"));
            }
            Ok(ControlReply::Outcome(
                NativeConfigurationControlOutcome::AudioPortsChanged(proposal),
            ))
        }
        (0, extent)
            if (READY_SIZE
                ..=READY_SIZE + request.configuration_limit_bytes + CLAP_PORT_NAMES_WIRE_LIMIT)
                .contains(&extent) =>
        {
            let mut bytes = [0; READY_SIZE];
            reader.read_exact(&mut bytes)?;
            if bytes[36..40] != [0; 4]
                || bytes[52..56] != [0; 4]
                || bytes[100..READY_BASE_SIZE] != [0; 12]
            {
                return Err(invalid("noncanonical native control reserved fields"));
            }
            let token = NonZeroU64::new(u64_at(&bytes, 0)?)
                .ok_or_else(|| invalid("empty candidate token"))?;
            let cohort = get_cohort(&bytes, 8)?;
            if token != request.control_token || cohort != request.expected_cohort {
                return Err(invalid("native candidate identity mismatch"));
            }
            let vst3_tuning_channels =
                get_vst3_tuning_channels(&bytes[READY_BASE_SIZE..], cohort.request)?;
            let format = match (u32_at(&bytes, 20)?, cohort.request) {
                (
                    1,
                    NativeAudioReprepareRequest::Vst3Restart { .. }
                    | NativeAudioReprepareRequest::Vst3ObservedLatencyChange,
                ) => NativeConfigurationFormat::Vst3ComponentAndController,
                (2, NativeAudioReprepareRequest::ClapRestart) => {
                    NativeConfigurationFormat::ClapState
                }
                _ => return Err(invalid("native candidate configuration codec mismatch")),
            };
            let tail = match (u32_at(&bytes, 32)?, usize_at(&bytes, 40)?) {
                (0, 0) => AudioProcessorTail::None,
                (1, frames) if frames != 0 => AudioProcessorTail::Finite(frames),
                (2, 0) => AudioProcessorTail::Infinite,
                _ => return Err(invalid("invalid candidate tail")),
            };
            let flags = u32_at(&bytes, 48)?;
            if flags & !7 != 0 {
                return Err(invalid("unknown candidate capability flags"));
            }
            let observed_contract = AudioProcessorExecutionContract::new(
                usize_at(&bytes, 24)?,
                tail,
                flags & 1 != 0,
                flags & 2 != 0,
                flags & 4 != 0,
                usize_at(&bytes, 56)?,
            )
            .map_err(|_| invalid("invalid observed candidate contract"))?;
            let buffers = NativeControlBufferReceipt {
                request_value_capacity_bytes: usize_at(&bytes, 64)?,
                capture_payload_bytes: usize_at(&bytes, 72)?,
                configuration_capacity_bytes: usize_at(&bytes, 80)?,
            };
            let used = usize_at(&bytes, 88)?;
            let names_extent = usize::try_from(u32_at(&bytes, 96)?)
                .map_err(|_| invalid("input name extent exceeds address space"))?;
            if used > request.configuration_limit_bytes
                || names_extent > CLAP_PORT_NAMES_WIRE_LIMIT
                || (names_extent != 0 && format != NativeConfigurationFormat::ClapState)
                || used.checked_add(names_extent) != Some(extent - READY_SIZE)
                || used > buffers.configuration_capacity_bytes
                || buffers
                    .peak_bytes()
                    .is_none_or(|peak| peak > request.control_buffer_grant_bytes)
            {
                return Err(invalid(
                    "native candidate buffer extent exceeds admitted grant",
                ));
            }
            // Allocate only after all fixed facts and body extents have been validated.
            let input_port_names = if names_extent == 0 {
                None
            } else {
                Some(NativeAudioPortNameRows::read(
                    reader,
                    names_extent,
                    CLAP_PORT_NAME_BYTES,
                )?)
            };
            let mut configuration = Vec::new();
            configuration
                .try_reserve_exact(used)
                .map_err(|_| invalid("parent configuration allocation failed"))?;
            if configuration.capacity() > request.configuration_limit_bytes {
                return Err(invalid(
                    "parent configuration actual capacity exceeds extent",
                ));
            }
            let parent_configuration_capacity_bytes = configuration.capacity();
            configuration.resize(used, 0);
            reader.read_exact(&mut configuration)?;
            Ok(ControlReply::Outcome(
                NativeConfigurationControlOutcome::ReadyForInstall(NativeConfigurationCandidate {
                    serviced_cohort: cohort,
                    control_token: token,
                    observed_contract,
                    vst3_tuning_channels,
                    format,
                    configuration,
                    buffers,
                    parent_configuration_capacity_bytes,
                    input_port_names,
                }),
            ))
        }
        (1, 0) => Ok(ControlReply::Outcome(
            NativeConfigurationControlOutcome::StillPending(None),
        )),
        (1, 12) => {
            let mut bytes = [0; 12];
            reader.read_exact(&mut bytes)?;
            Ok(ControlReply::Outcome(
                NativeConfigurationControlOutcome::StillPending(Some(get_cohort(&bytes, 0)?)),
            ))
        }
        (2, 4) => {
            let mut bytes = [0; 4];
            reader.read_exact(&mut bytes)?;
            Ok(ControlReply::Outcome(
                NativeConfigurationControlOutcome::CapabilityRefused(refusal_from_tag(u32_at(
                    &bytes, 0,
                )?)?),
            ))
        }
        (3, extent) if extent <= MAX_WORKER_DETAIL_BYTES => {
            let mut bytes = vec![0; extent];
            reader.read_exact(&mut bytes)?;
            Ok(ControlReply::Failed(
                String::from_utf8(bytes).map_err(|_| invalid("invalid native failure detail"))?,
            ))
        }
        _ => Err(invalid(
            "native configuration response rejected before allocation",
        )),
    }
}

#[cfg(test)]
mod port_proposal_tests {
    use super::*;
    use crate::{NativeAudioPort, NativeAudioPortProposal};
    use mondrian_core::AudioChannelLayout;

    fn request() -> NativeConfigurationControlRequest<'static> {
        NativeConfigurationControlRequest {
            expected_cohort: NativeRequestCohort::new(3, NativeAudioReprepareRequest::ClapRestart)
                .unwrap(),
            control_token: NonZeroU64::new(9).unwrap(),
            canonical_constant_values: &[],
            configuration_limit_bytes: 64 * 1024,
            control_buffer_grant_bytes: 64 * 1024,
        }
    }

    fn encoded(layout: AudioChannelLayout) -> (Vec<u8>, NativeAudioPortProposal) {
        let request = request();
        let mut proposal =
            NativeAudioPortProposal::new(request.expected_cohort, request.control_token).unwrap();
        for (id, main, layout) in [
            (0, true, layout),
            (u32::MAX - 1, false, AudioChannelLayout::Mono),
        ] {
            proposal
                .push(NativeAudioPort {
                    native_id: id,
                    is_main: main,
                    channel_layout: layout,
                })
                .unwrap();
        }
        for (native_id, is_main, channel_layout) in [
            (0, true, layout),
            (u32::MAX - 1, false, AudioChannelLayout::Surround51Back),
        ] {
            proposal
                .push_output(NativeAudioPort { native_id, is_main, channel_layout })
                .unwrap();
        }
        let mut bytes = Vec::new();
        write_reply(
            &mut bytes,
            ControlReply::Outcome(NativeConfigurationControlOutcome::AudioPortsChanged(
                proposal,
            )),
        )
        .unwrap();
        (bytes, proposal)
    }

    #[test]
    fn inactive_proposal_roundtrips_exact_identity_order_and_unsigned_ids() {
        for layout in [
            AudioChannelLayout::Mono,
            AudioChannelLayout::Stereo,
            AudioChannelLayout::Surround51Side,
            AudioChannelLayout::Surround51Back,
            AudioChannelLayout::Surround71,
        ] {
            let (bytes, original) = encoded(layout);
            let mut input = bytes.as_slice();
            let ControlReply::Outcome(NativeConfigurationControlOutcome::AudioPortsChanged(
                decoded,
            )) = read_reply(&mut input, &request()).unwrap()
            else {
                panic!("input proposal");
            };
            assert!(input.is_empty());
            assert_eq!(decoded, original);
        }
        let (bytes, _) = encoded(AudioChannelLayout::Stereo);
        let mut another = request();
        another.control_token = NonZeroU64::new(10).unwrap();
        assert!(read_reply(&mut bytes.as_slice(), &another).is_err());
        another = request();
        another.expected_cohort.serial += 1;
        assert!(read_reply(&mut bytes.as_slice(), &another).is_err());
    }

    #[test]
    fn vst3_proposal_roundtrips_surround_main_and_stereo_sidechain() {
        let request = NativeAudioReprepareRequest::Vst3Restart { flags: 1 << 1 };
        let cohort = NativeRequestCohort::new(1, request).unwrap();
        let mut proposal = NativeAudioPortProposal::new(cohort, NonZeroU64::MIN).unwrap();
        let main = NativeAudioPort {
            native_id: 0,
            is_main: true,
            channel_layout: AudioChannelLayout::Surround71,
        };
        proposal.push(main).unwrap();
        proposal.push_output(main).unwrap();
        proposal
            .push(NativeAudioPort {
                native_id: 1,
                is_main: false,
                channel_layout: AudioChannelLayout::Stereo,
            })
            .unwrap();
        assert_eq!(
            decode_port_proposal(&encode_port_proposal(proposal).unwrap()).unwrap(),
            proposal
        );
    }

    #[test]
    fn malformed_port_proposals_fail_without_native_sized_allocations() {
        let (bytes, _) = encoded(AudioChannelLayout::Stereo);
        let input_count = 16 + 20;
        let first_input = input_count + 4;
        let second_input = first_input + PORT_ROW_SIZE;
        let output_count = first_input + PORT_ROWS_SIZE;
        for (offset, value) in [
            (4, PROTOCOL_VERSION - 1),
            (12, (PORT_PROPOSAL_SIZE - 1) as u32),
            (input_count, 33),
            (first_input, u32::MAX),           // reserved native ID
            (first_input + 12, 1),             // unknown speaker bit
            (second_input, 0),                 // duplicate ID
            (second_input + 4, 1),             // Main at native index 1
            (first_input + 4, 7),              // unknown role bits
            (second_input + PORT_ROW_SIZE, 1), // nonzero unused row
            (output_count, 33),
            (output_count + 4 + 4, 0), // first output must be Main
        ] {
            let mut invalid = bytes.clone();
            put_u32(&mut invalid, offset, value);
            assert!(
                read_reply(&mut invalid.as_slice(), &request()).is_err(),
                "offset{offset}/value{value}"
            );
        }
        for len in [0, 15, 16, bytes.len() - 1] {
            assert!(read_reply(&mut &bytes[..len], &request()).is_err());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_configuration_wire_refuses_invalid_lengths_before_allocation() {
        let cohort =
            NativeRequestCohort::new(1, NativeAudioReprepareRequest::ClapRestart).expect("cohort");
        let request = NativeConfigurationControlRequest {
            expected_cohort: cohort,
            control_token: NonZeroU64::new(17).expect("token"),
            canonical_constant_values: &[Some(0.5)],
            configuration_limit_bytes: 16,
            control_buffer_grant_bytes: 32,
        };
        let mut bytes = Vec::new();
        write_request(&mut bytes, &request).expect("request");
        assert_eq!(bytes.len(), REQUEST_SIZE + VALUE_WIRE_SIZE);
        assert_eq!(
            read_request(&mut bytes.as_slice(), 1)
                .expect("valid request")
                .value_bytes()
                .expect("bytes"),
            size_of::<Option<f64>>()
        );
        put_u32(&mut bytes, 20, u32::MAX);
        assert!(read_request(&mut bytes.as_slice(), 1).is_err());
        let mut oversized = Vec::new();
        write_header(&mut oversized, 0, READY_SIZE + 17).expect("header");
        assert!(read_reply(&mut oversized.as_slice(), &request).is_err());
    }

    #[test]
    fn native_configuration_wire_keeps_full_4096_lane_admission_and_independent_byte_limits() {
        let values = (0..4096)
            .map(|index| if index % 2 == 0 { None } else { Some(0.75) })
            .collect::<Vec<_>>();
        let request = NativeConfigurationControlRequest {
            expected_cohort: NativeRequestCohort::new(1, NativeAudioReprepareRequest::ClapRestart)
                .unwrap(),
            control_token: NonZeroU64::new(17).unwrap(),
            canonical_constant_values: &values,
            configuration_limit_bytes: MAX_STATE,
            control_buffer_grant_bytes: MAX_BUFFER_GRANT,
        };
        let mut bytes = Vec::new();
        write_request(&mut bytes, &request).unwrap();
        let decoded = read_request(&mut bytes.as_slice(), 4096).unwrap();
        assert_eq!(decoded.values, values);
        assert!(
            read_request(&mut bytes.as_slice(), 2855).is_err(),
            "the prepared processor's exact lane count remains authoritative"
        );
        let mut bad = bytes.clone();
        put_u32(&mut bad, 20, 4097);
        let mut reader = bad.as_slice();
        assert_eq!(
            read_request(&mut reader, 4097).err().unwrap().to_string(),
            "native control request bounds rejected before allocation"
        );
        assert_eq!(bad.len() - reader.len(), REQUEST_SIZE);
        let mut bad = bytes.clone();
        put_u64(
            &mut bad,
            32,
            (values.len() * size_of::<Option<f64>>() - 1) as u64,
        );
        let mut reader = bad.as_slice();
        assert_eq!(
            read_request(&mut reader, 4096).err().unwrap().to_string(),
            "native control request bounds rejected before allocation"
        );
        assert_eq!(bad.len() - reader.len(), REQUEST_SIZE);
        let mut bad = bytes;
        put_u64(&mut bad, 24, (MAX_STATE + 1) as u64);
        assert!(read_request(&mut bad.as_slice(), 4096).is_err());
        let too_many = vec![Some(0.5); 4097];
        let invalid = NativeConfigurationControlRequest {
            canonical_constant_values: &too_many,
            control_buffer_grant_bytes: MAX_BUFFER_GRANT,
            ..request
        };
        let mut unpublished = Vec::new();
        assert!(write_request(&mut unpublished, &invalid).is_err());
        assert!(unpublished.is_empty());
    }
    #[test]
    fn native_configuration_wire_preserves_native_owned_lanes_and_rejects_malformed_profiles() {
        let values = [None, Some(-0.0), Some(0.75), None];
        let request = NativeConfigurationControlRequest {
            expected_cohort: NativeRequestCohort::new(1, NativeAudioReprepareRequest::ClapRestart)
                .unwrap(),
            control_token: NonZeroU64::new(17).unwrap(),
            canonical_constant_values: &values,
            configuration_limit_bytes: 16,
            control_buffer_grant_bytes: MAX_BUFFER_GRANT,
        };
        let mut bytes = Vec::new();
        write_request(&mut bytes, &request).unwrap();
        let decoded = read_request(&mut bytes.as_slice(), values.len()).unwrap();
        assert_eq!(decoded.values.len(), values.len());
        assert_eq!(decoded.values[0], None);
        assert_eq!(decoded.values[1].unwrap().to_bits(), (-0.0_f64).to_bits());
        assert_eq!(decoded.values[2], Some(0.75));
        assert_eq!(decoded.values[3], None);
        assert_eq!(
            decoded.value_bytes().unwrap(),
            decoded.values.capacity() * size_of::<Option<f64>>()
        );
        assert_eq!(
            decoded.borrow().unwrap().control_buffer_grant_bytes,
            request.control_buffer_grant_bytes - decoded.value_bytes().unwrap()
        );
        for (offset, word) in [
            (REQUEST_SIZE, 2_u64), // Unknown ownership tag.
            (REQUEST_SIZE + 8, 1), // None cannot hide scalar bits.
            (REQUEST_SIZE + VALUE_WIRE_SIZE + 8, f64::NAN.to_bits()),
            (REQUEST_SIZE + VALUE_WIRE_SIZE + 8, f64::INFINITY.to_bits()),
        ] {
            let mut invalid = bytes.clone();
            put_u64(&mut invalid, offset, word);
            assert!(read_request(&mut invalid.as_slice(), values.len()).is_err());
        }
        assert!(read_request(&mut &bytes[..bytes.len() - 1], values.len()).is_err());
        // The old dense body has too few bytes even behind the new private tag;
        // the outer decoder separately refuses the old command tag5.
        let mut dense = bytes[..REQUEST_SIZE].to_vec();
        for _ in values {
            dense.extend_from_slice(&0.5_f64.to_le_bytes());
        }
        assert!(read_request(&mut dense.as_slice(), values.len()).is_err());
        let invalid = NativeConfigurationControlRequest {
            canonical_constant_values: &[None, Some(f64::NAN)],
            ..request
        };
        let mut unpublished = Vec::new();
        assert!(write_request(&mut unpublished, &invalid).is_err());
        assert!(unpublished.is_empty());
    }
    #[test]
    fn native_configuration_wire_keeps_exact_tokens_codecs_and_separate_parent_capacity() {
        let cohort =
            NativeRequestCohort::new(1, NativeAudioReprepareRequest::ClapRestart).expect("cohort");
        let request = NativeConfigurationControlRequest {
            expected_cohort: cohort,
            control_token: NonZeroU64::new(17).expect("token"),
            canonical_constant_values: &[Some(0.5)],
            configuration_limit_bytes: 16,
            control_buffer_grant_bytes: 32,
        };
        let mut configuration = Vec::with_capacity(16);
        configuration.extend_from_slice(&[7, 1]);
        let mut names = NativeAudioPortNameRows::new();
        names.push_native_name("  扩展 🙂  ".as_bytes());
        names.push_native_name(b"\xff");
        let candidate = NativeConfigurationCandidate {
            serviced_cohort: cohort,
            control_token: request.control_token,
            observed_contract: AudioProcessorExecutionContract::new(
                7,
                AudioProcessorTail::Finite(7),
                true,
                true,
                true,
                0,
            )
            .expect("facts"),
            format: NativeConfigurationFormat::ClapState,
            configuration,
            buffers: NativeControlBufferReceipt {
                request_value_capacity_bytes: size_of::<Option<f64>>(),
                capture_payload_bytes: 0,
                configuration_capacity_bytes: 16,
            },
            parent_configuration_capacity_bytes: 0,
            input_port_names: Some(names),
            vst3_tuning_channels: None,
        };
        let mut bytes = Vec::new();
        write_reply(
            &mut bytes,
            ControlReply::Outcome(NativeConfigurationControlOutcome::ReadyForInstall(
                candidate,
            )),
        )
        .expect("encode");
        let ControlReply::Outcome(NativeConfigurationControlOutcome::ReadyForInstall(decoded)) =
            read_reply(&mut bytes.as_slice(), &request).expect("decode")
        else {
            panic!("ready candidate");
        };
        assert_eq!(decoded.configuration, [7, 1]);
        let names = decoded.input_port_names.unwrap();
        let mut proposal =
            super::super::NativeAudioPortProposal::new(cohort, request.control_token).unwrap();
        for (native_id, is_main) in [(0, true), (19, false), (11, false)] {
            proposal
                .push(super::super::NativeAudioPort {
                    native_id,
                    channel_layout: mondrian_core::AudioChannelLayout::Stereo,
                    is_main,
                })
                .unwrap();
        }
        let realized = names.realize(&proposal).unwrap();
        assert_eq!(realized.len(), 1);
        assert_eq!(realized[0].bus_key, "clap.audio-input.19");
        assert_eq!(realized[0].name, "扩展 🙂");
        let mut malformed = bytes.clone();
        malformed[16 + READY_SIZE + 3] = 255;
        assert!(read_reply(&mut malformed.as_slice(), &request).is_err());
        assert!(read_reply(&mut &bytes[..bytes.len() - 1], &request).is_err());
        assert_eq!(decoded.buffers.configuration_capacity_bytes, 16);
        assert_eq!(
            decoded.parent_configuration_capacity_bytes,
            decoded.configuration.capacity()
        );
        put_u64(&mut bytes, 16, 18);
        assert!(
            read_reply(&mut bytes.as_slice(), &request).is_err(),
            "another service token must not install"
        );
    }
}

#[cfg(test)]
mod observed_request_contracts {
    use super::*;

    #[test]
    fn observed_request_wire_separates_raw_identity_and_rejects_noncanonical_fields() {
        let raw = NativeObservedRequest::RequestOnly(NativeAudioReprepareRequest::Vst3Restart {
            flags: 4,
        });
        let cohort =
            NativeObservedRequest::Cohort(NativeRequestCohort::new(41, raw.request()).unwrap());
        assert_ne!(raw, cohort, "bare flags never establish callback identity");
        assert_eq!(
            encode_observed_request(Some(raw)).unwrap(),
            [1, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 4, 0, 0, 0]
        );
        assert_eq!(
            encode_observed_request(Some(cohort)).unwrap(),
            [2, 0, 0, 0, 41, 0, 0, 0, 1, 0, 0, 0, 4, 0, 0, 0]
        );
        for words in [
            [0_u32, 0, 0, 4],
            [0, 1, 0, 0],
            [1, 1, 1, 4],
            [2, 0, 1, 4],
            [3, 0, 1, 4],
            [1, 0, 0, 0],
            [1, 0, 1, 0],
            [1, 0, 2, 4],
            [2, 1, 9, 4],
        ] {
            let mut bytes = [0; 16];
            for (index, word) in words.into_iter().enumerate() {
                bytes[index * 4..index * 4 + 4].copy_from_slice(&word.to_le_bytes());
            }
            assert!(
                decode_observed_request(&bytes).is_err(),
                "noncanonical nullable/tag/serial/request evidence: {words:?}"
            );
        }
        assert!(encode_observed_request(Some(NativeObservedRequest::Cohort(
            NativeRequestCohort { serial: 0, request: raw.request() }
        )))
        .is_err());
        for size in 0..16 {
            assert!(read_observed_request(&mut &([0_u8; 16][..size])).is_err());
        }
    }

    #[test]
    fn observed_request_wire_keeps_unknown_bits_and_exhausted_serial_as_unmodified_facts() {
        let cohort = NativeRequestCohort::new(
            u32::MAX,
            NativeAudioReprepareRequest::Vst3Restart { flags: 0x8000_0004 },
        )
        .unwrap();
        assert!(cohort.exhausted());
        let observed = Some(NativeObservedRequest::Cohort(cohort));
        let bytes = encode_observed_request(observed).unwrap();
        assert_eq!(
            bytes,
            [2, 0, 0, 0, 255, 255, 255, 255, 1, 0, 0, 0, 4, 0, 0, 128]
        );
        assert_eq!(decode_observed_request(&bytes).unwrap(), observed);
        assert_eq!(decode_observed_request(&[0; 16]).unwrap(), None);
    }
}

#[cfg(test)]
mod note_proposal_tests {
    use super::*;

    #[test]
    fn note_proposal_requires_exact_identity_unique_ports_and_known_delivery() {
        let request = NativeConfigurationControlRequest {
            expected_cohort: super::super::NativeRequestCohort {
                request: NativeAudioReprepareRequest::ClapRestart,
                serial: 3,
            },
            control_token: NonZeroU64::MIN,
            canonical_constant_values: &[],
            configuration_limit_bytes: 0,
            control_buffer_grant_bytes: 0,
        };
        let mut proposal = super::super::NativeClapNoteInputProposal::new(
            request.expected_cohort,
            request.control_token,
        )
        .unwrap();
        // A complete empty census is a meaningful removal, not missing data.
        assert_eq!(
            decode_note_proposal(&encode_note_proposal(proposal).unwrap(), &request).unwrap(),
            proposal
        );
        for (native_id, native_index, completion) in [
            (0, 1, crate::AudioNoteCompletionPolicy::NativeEnd),
            (
                0x8000_0017,
                3,
                crate::AudioNoteCompletionPolicy::SuccessfulKeyOffBlock,
            ),
            (4, 4, crate::AudioNoteCompletionPolicy::SuccessfulOffBlock),
            (
                5,
                5,
                crate::AudioNoteCompletionPolicy::SuccessfulUmpKeyOffBlock,
            ),
        ] {
            proposal
                .push(super::super::NativeClapNoteInput {
                    native_id,
                    native_index,
                    completion,
                    channel_input: match completion {
                        crate::AudioNoteCompletionPolicy::SuccessfulKeyOffBlock => {
                            crate::AudioChannelInput::Midi1
                        }
                        crate::AudioNoteCompletionPolicy::SuccessfulUmpKeyOffBlock => {
                            crate::AudioChannelInput::Midi2
                        }
                        _ => crate::AudioChannelInput::Unsupported,
                    },
                })
                .unwrap();
        }
        let frame = encode_note_proposal(proposal).unwrap();
        assert_eq!(decode_note_proposal(&frame, &request).unwrap(), proposal);
        for (offset, value) in [(0, 9), (36, 0), (40, 1), (44, 5), (72, 1)] {
            let mut altered = frame;
            put_u32(&mut altered, offset, value);
            assert!(decode_note_proposal(&altered, &request).is_err());
        }
    }
}
