//! Root-granted staging of native audio planes before activation or mapping publication.
use super::{NativeAudioPortProposal, NativeConfigurationRefusal as Refusal};
use clack_host::prelude::AudioPorts;
use std::mem::size_of;

/// Exact stopped proposal plus the original Root's incremental buffer grant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeAudioPortBufferRequest {
    /// Observation issued by this same native object and control attempt.
    pub proposal: NativeAudioPortProposal,
    /// Must equal the already admitted native maximum block extent.
    pub max_block_frames: usize,
    /// New owned planes/SDK storage/Box, overlapping all original owners.
    pub buffer_grant_bytes: usize,
}

/// Physical staged host owners, not a new processing contract or seed authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeAudioPortBufferReceipt {
    /// Exact original request; cannot apply to another geometry or owner.
    pub request: NativeAudioPortBufferRequest,
    /// Pure bound admitted before any new allocation.
    pub reservation_bytes: usize,
    /// Actual capacities of the staged Box and all nested host audio owners.
    pub allocated_bytes: usize,
}

/// No outcome permits activation, cohort retirement, Enter or old-shape DSP.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[expect(
    clippy::large_enum_variant,
    reason = "The bounded Copy receipt is an inline admission fact; boxing adds an unaccounted owner."
)]
pub enum NativeAudioPortBufferOutcome {
    /// New planes exist on the original child but have not been installed.
    Staged(NativeAudioPortBufferReceipt),
    /// Original owner remains blocked; no implicit retry or fallback follows.
    Refused(Refusal),
}

pub(super) struct StagedClapAudioPorts {
    pub(super) input: ClapPortBuffers,
    pub(super) input_contract: crate::AudioProcessorAuxiliaryInputContract,
    pub(super) output: Option<(
        ClapPortBuffers,
        crate::AudioProcessorAuxiliaryOutputContract,
    )>,
    pub(super) receipt: NativeAudioPortBufferReceipt,
}

/// Shared pure model for CLAP's existing cold planes and staged replacement.
pub(super) fn plane_heap_reservation(
    ports: usize,
    channels: usize,
    frames: usize,
) -> Option<usize> {
    if frames == 0
        || u32::try_from(frames).is_err()
        || ports > 32
        || channels < ports
        || (ports != 0
            && channels > super::clap_speaker_layout::MAX_SURROUND_CHANNELS + 2 * (ports - 1))
        || (ports == 0) != (channels == 0)
    {
        return None;
    }
    ports
        .checked_mul(size_of::<Vec<Vec<f32>>>())?
        .checked_add(channels.checked_mul(size_of::<Vec<f32>>())?)?
        .checked_add(channels.checked_mul(frames)?.checked_mul(size_of::<f32>())?)?
        .checked_add(channels.checked_mul(size_of::<*mut f32>())?)?
        .checked_add(ports.checked_mul(size_of::<clap_sys::audio_buffer::clap_audio_buffer>())?)
}

pub(crate) fn reservation(proposal: &NativeAudioPortProposal, frames: usize) -> Option<usize> {
    if !proposal.is_clap() {
        use super::native_audio_port_proposal::MAX_PORTS;
        use vst3_host::audio::SpeakerArrangement;
        let mut inputs = [SpeakerArrangement::MONO; MAX_PORTS];
        let mut outputs = [SpeakerArrangement::MONO; MAX_PORTS];
        proposal.vst3_masks(&mut inputs, &mut outputs)?;
        if proposal.outputs().len() == 0 {
            return None;
        }
        let channels = proposal.inputs().chain(proposal.outputs()).fold(2, |width, port| {
            width.max(port.channel_layout.channel_count())
        });
        return super::vst3_worker::vst3_processing_buffer_bounds(frames, channels)
            .ok()?
            .stopped_audio_replacement_bytes(
                &inputs[..proposal.inputs().len()],
                &outputs[..proposal.outputs().len()],
                frames,
            )
            .ok();
    }
    fn reserve<'a>(
        ports: impl ExactSizeIterator<Item = &'a super::NativeAudioPort>,
        frames: usize,
    ) -> Option<usize> {
        let count = ports.len();
        let channels = ports.map(|port| port.channel_layout.channel_count()).sum();
        plane_heap_reservation(count, channels, frames)
    }
    reserve(proposal.inputs(), frames)?
        .checked_add(reserve(proposal.outputs(), frames)?)?
        .checked_add(proposal.input_metadata_bytes()?)?
        .checked_add(proposal.output_metadata_bytes()?)?
        .checked_add(size_of::<StagedClapAudioPorts>())
}

/// Nested channel/PCM and SDK capacities. The caller charges the actual outer
/// Vec capacity separately, because a borrowed slice does not own that fact.
pub(super) fn nested_storage_bytes(ports: &[Vec<Vec<f32>>], sdk: &AudioPorts) -> Option<usize> {
    let mut bytes = 0_usize;
    for port in ports {
        bytes = bytes.checked_add(port.capacity().checked_mul(size_of::<Vec<f32>>())?)?;
        for channel in port {
            bytes = bytes.checked_add(channel.capacity().checked_mul(size_of::<f32>())?)?;
        }
    }
    for owner in sdk.allocated_storage().ok()? {
        bytes = bytes.checked_add(owner.allocation_layout().size())?;
    }
    Some(bytes)
}

pub(super) struct ClapPortBuffers {
    pub(super) pcm: Vec<Vec<Vec<f32>>>,
    pub(super) sdk: AudioPorts,
}

fn prepare_planes<'a>(
    geometry: impl ExactSizeIterator<Item = &'a super::NativeAudioPort>,
    frames: usize,
) -> Result<ClapPortBuffers, Refusal> {
    let mut buffers = Vec::new();
    buffers
        .try_reserve_exact(geometry.len())
        .map_err(|_| Refusal::HostAllocationUnavailable)?;
    let mut channels = 0;
    for port in geometry {
        let count = port.channel_layout.channel_count();
        channels += count;
        let mut planes = Vec::new();
        planes
            .try_reserve_exact(count)
            .map_err(|_| Refusal::HostAllocationUnavailable)?;
        for _ in 0..count {
            let mut pcm = Vec::new();
            pcm.try_reserve_exact(frames).map_err(|_| Refusal::HostAllocationUnavailable)?;
            pcm.resize(frames, 0.0);
            planes.push(pcm);
        }
        buffers.push(planes);
    }
    let sdk = AudioPorts::with_capacity(channels, buffers.len());
    Ok(ClapPortBuffers { pcm: buffers, sdk })
}

impl ClapPortBuffers {
    fn allocated_bytes(&self) -> Option<usize> {
        self.pcm
            .capacity()
            .checked_mul(size_of::<Vec<Vec<f32>>>())?
            .checked_add(nested_storage_bytes(&self.pcm, &self.sdk)?)
    }
}

impl StagedClapAudioPorts {
    pub(super) fn prepare(request: NativeAudioPortBufferRequest) -> Result<Box<Self>, Refusal> {
        if !request.proposal.is_clap() {
            return Err(Refusal::UnsupportedAdapter);
        }
        let bound = reservation(&request.proposal, request.max_block_frames)
            .ok_or(Refusal::BufferGrantExceeded)?;
        if bound > request.buffer_grant_bytes {
            return Err(Refusal::BufferGrantExceeded);
        }
        let input = prepare_planes(request.proposal.inputs(), request.max_block_frames)?;
        let input_contract = request
            .proposal
            .input_contract()
            .map_err(|_| Refusal::HostAllocationUnavailable)?;
        let output = if let Some(ports) = request
            .proposal
            .output_contract()
            .map_err(|_| Refusal::HostAllocationUnavailable)?
        {
            Some((
                prepare_planes(request.proposal.outputs(), request.max_block_frames)?,
                ports,
            ))
        } else {
            None
        };
        let mut staged = Box::new(Self {
            input,
            input_contract,
            output,
            receipt: NativeAudioPortBufferReceipt {
                request,
                reservation_bytes: bound,
                allocated_bytes: 0,
            },
        });
        let actual = size_of::<Self>()
            .checked_add(staged.input.allocated_bytes().ok_or(Refusal::BufferGrantExceeded)?)
            .and_then(|bytes| {
                bytes.checked_add(super::input_contract_bytes(&staged.input_contract, true)?)
            })
            .and_then(|bytes| {
                if let Some((output, ports)) = &staged.output {
                    bytes
                        .checked_add(output.allocated_bytes()?)?
                        .checked_add(super::isolated_output_contract_allocated_bytes(ports).ok()?)
                } else {
                    Some(bytes)
                }
            })
            .ok_or(Refusal::BufferGrantExceeded)?;
        if actual > bound {
            return Err(Refusal::BufferGrantExceeded);
        }
        staged.receipt.allocated_bytes = actual;
        Ok(staged)
    }
}

/// Fixed-size native control codec; no extent from the plugin allocates memory.
pub(super) mod wire {
    use super::*;
    use crate::processor_isolation::native_configuration_wire::{
        decode_port_proposal, encode_port_proposal, refusal_from_tag, refusal_tag,
        PORT_PROPOSAL_SIZE,
    };
    use crate::processor_isolation::protocol::PROTOCOL_VERSION;
    use std::io::{self, Read, Write};

    const REQUEST: usize = PORT_PROPOSAL_SIZE + 16;
    pub(crate) const RECEIPT: usize = REQUEST + 16;
    fn invalid() -> io::Error {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid CLAP input buffer control frame",
        )
    }
    fn number(bytes: &[u8], at: usize) -> io::Result<usize> {
        usize::try_from(u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap()))
            .map_err(|_| invalid())
    }
    fn put(bytes: &mut [u8], at: usize, value: usize) {
        bytes[at..at + 8].copy_from_slice(&(value as u64).to_le_bytes());
    }
    fn header(writer: &mut impl Write, status: u32, bytes: usize) -> io::Result<()> {
        let mut h = [0; 16];
        h[..4].copy_from_slice(b"MAIB");
        h[4..8].copy_from_slice(&PROTOCOL_VERSION.to_le_bytes());
        h[8..12].copy_from_slice(&status.to_le_bytes());
        h[12..].copy_from_slice(&(bytes as u32).to_le_bytes());
        writer.write_all(&h)
    }
    fn read_header(reader: &mut impl Read) -> io::Result<(u32, usize)> {
        let mut h = [0; 16];
        reader.read_exact(&mut h)?;
        if &h[..4] != b"MAIB" || h[4..8] != PROTOCOL_VERSION.to_le_bytes() {
            return Err(invalid());
        }
        Ok((
            u32::from_le_bytes(h[8..12].try_into().unwrap()),
            u32::from_le_bytes(h[12..].try_into().unwrap()) as usize,
        ))
    }
    fn request_bytes(request: NativeAudioPortBufferRequest) -> io::Result<[u8; REQUEST]> {
        if reservation(&request.proposal, request.max_block_frames).is_none() {
            return Err(invalid());
        }
        let mut bytes = [0; REQUEST];
        bytes[..PORT_PROPOSAL_SIZE].copy_from_slice(&encode_port_proposal(request.proposal)?);
        put(&mut bytes, PORT_PROPOSAL_SIZE, request.max_block_frames);
        put(
            &mut bytes,
            PORT_PROPOSAL_SIZE + 8,
            request.buffer_grant_bytes,
        );
        Ok(bytes)
    }
    fn parse_request(bytes: &[u8; REQUEST]) -> io::Result<NativeAudioPortBufferRequest> {
        let request = NativeAudioPortBufferRequest {
            proposal: decode_port_proposal(bytes[..PORT_PROPOSAL_SIZE].try_into().unwrap())?,
            max_block_frames: number(bytes, PORT_PROPOSAL_SIZE)?,
            buffer_grant_bytes: number(bytes, PORT_PROPOSAL_SIZE + 8)?,
        };
        if reservation(&request.proposal, request.max_block_frames).is_none() {
            return Err(invalid());
        }
        Ok(request)
    }
    pub(crate) fn validate_request(request: NativeAudioPortBufferRequest) -> io::Result<()> {
        request_bytes(request).map(|_| ())
    }
    pub(crate) fn write_request(
        writer: &mut impl Write,
        request: NativeAudioPortBufferRequest,
    ) -> io::Result<()> {
        let bytes = request_bytes(request)?;
        header(writer, 0, REQUEST)?;
        writer.write_all(&bytes)?;
        writer.flush()
    }
    pub(crate) fn read_request(reader: &mut impl Read) -> io::Result<NativeAudioPortBufferRequest> {
        if read_header(reader)? != (0, REQUEST) {
            return Err(invalid());
        }
        let mut bytes = [0; REQUEST];
        reader.read_exact(&mut bytes)?;
        parse_request(&bytes)
    }
    fn validate_receipt(receipt: NativeAudioPortBufferReceipt) -> io::Result<()> {
        let bound = reservation(&receipt.request.proposal, receipt.request.max_block_frames)
            .ok_or_else(invalid)?;
        if receipt.reservation_bytes != bound
            || receipt.allocated_bytes == 0
            || (receipt.request.proposal.is_clap()
                && receipt.allocated_bytes < size_of::<StagedClapAudioPorts>())
            || receipt.allocated_bytes > bound
            || bound > receipt.request.buffer_grant_bytes
        {
            return Err(invalid());
        }
        Ok(())
    }
    pub(crate) fn encode_receipt(
        receipt: NativeAudioPortBufferReceipt,
    ) -> io::Result<[u8; RECEIPT]> {
        validate_receipt(receipt)?;
        let mut bytes = [0; RECEIPT];
        bytes[..REQUEST].copy_from_slice(&request_bytes(receipt.request)?);
        put(&mut bytes, REQUEST, receipt.reservation_bytes);
        put(&mut bytes, REQUEST + 8, receipt.allocated_bytes);
        Ok(bytes)
    }
    pub(crate) fn decode_receipt(
        bytes: &[u8; RECEIPT],
    ) -> io::Result<NativeAudioPortBufferReceipt> {
        let request = parse_request(bytes[..REQUEST].try_into().unwrap())?;
        let receipt = NativeAudioPortBufferReceipt {
            request,
            reservation_bytes: number(bytes, REQUEST)?,
            allocated_bytes: number(bytes, REQUEST + 8)?,
        };
        validate_receipt(receipt)?;
        Ok(receipt)
    }
    pub(crate) fn write_reply(
        writer: &mut impl Write,
        outcome: NativeAudioPortBufferOutcome,
    ) -> io::Result<()> {
        match outcome {
            NativeAudioPortBufferOutcome::Refused(refusal) => {
                header(writer, 1, 4)?;
                writer.write_all(&refusal_tag(refusal).to_le_bytes())?;
            }
            NativeAudioPortBufferOutcome::Staged(receipt) => {
                let bytes = encode_receipt(receipt)?;
                header(writer, 0, RECEIPT)?;
                writer.write_all(&bytes)?;
            }
        }
        writer.flush()
    }
    pub(crate) fn write_failed(writer: &mut impl Write, detail: &str) -> io::Result<()> {
        let mut len = detail.len().min(4096);
        while !detail.is_char_boundary(len) {
            len -= 1;
        }
        header(writer, 2, len)?;
        writer.write_all(&detail.as_bytes()[..len])?;
        writer.flush()
    }
    pub(crate) fn read_reply(
        reader: &mut impl Read,
        expected: NativeAudioPortBufferRequest,
    ) -> io::Result<NativeAudioPortBufferOutcome> {
        match read_header(reader)? {
            (2, len) if len <= 4096 => {
                let mut bytes = [0; 4096];
                reader.read_exact(&mut bytes[..len])?;
                let detail = std::str::from_utf8(&bytes[..len]).map_err(|_| invalid())?;
                Err(io::Error::other(detail.to_owned()))
            }
            (1, 4) => {
                let mut bytes = [0; 4];
                reader.read_exact(&mut bytes)?;
                Ok(NativeAudioPortBufferOutcome::Refused(refusal_from_tag(
                    u32::from_le_bytes(bytes),
                )?))
            }
            (0, RECEIPT) => {
                let mut bytes = [0; RECEIPT];
                reader.read_exact(&mut bytes)?;
                let receipt = decode_receipt(&bytes)?;
                if receipt.request != expected {
                    return Err(invalid());
                }
                Ok(NativeAudioPortBufferOutcome::Staged(receipt))
            }
            _ => Err(invalid()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{NativeAudioPort, NativeRequestCohort};
    use mondrian_core::AudioChannelLayout;
    use mondrian_core::NativeAudioReprepareRequest;
    use std::num::NonZeroU64;

    fn proposal(main: bool) -> NativeAudioPortProposal {
        let mut p = NativeAudioPortProposal::new(
            NativeRequestCohort::new(1, NativeAudioReprepareRequest::ClapRestart).unwrap(),
            NonZeroU64::new(1).unwrap(),
        )
        .unwrap();
        for (id, layout, is_main) in [
            (0, AudioChannelLayout::Stereo, main),
            (11, AudioChannelLayout::Mono, false),
            (7, AudioChannelLayout::Stereo, false),
        ] {
            p.push(NativeAudioPort { native_id: id, channel_layout: layout, is_main })
                .unwrap();
        }
        p
    }

    #[test]
    fn staged_planes_preserve_each_declared_width_and_preflight_the_complete_grant() {
        for main in [true, false] {
            let p = proposal(main);
            for frames in [1, 4, 64] {
                let bound = reservation(&p, frames).unwrap();
                let mut request = NativeAudioPortBufferRequest {
                    proposal: p,
                    max_block_frames: frames,
                    buffer_grant_bytes: bound - 1,
                };
                assert!(matches!(
                    StagedClapAudioPorts::prepare(request),
                    Err(Refusal::BufferGrantExceeded)
                ));
                request.buffer_grant_bytes = bound;
                let staged = StagedClapAudioPorts::prepare(request).unwrap();
                assert_eq!(
                    staged.input.pcm.iter().map(Vec::len).collect::<Vec<_>>(),
                    [2, 1, 2]
                );
                assert!(staged
                    .input
                    .pcm
                    .iter()
                    .flatten()
                    .all(|pcm| pcm.len() == frames && pcm.iter().all(|&x| x == 0.0)));
                assert!(staged.receipt.allocated_bytes <= bound);
            }
        }
        assert!(reservation(&proposal(true), 0).is_none());
        assert!(reservation(&proposal(true), usize::MAX).is_none());
        assert!(plane_heap_reservation(2, 1, 4).is_none());
    }

    #[test]
    fn staged_inputs_remain_blocked_without_ready_configuration_or_seed_authority() {
        use super::super::native_configuration_control::NativeConfigurationPhase;
        let proposal = proposal(true);
        let receipt = StagedClapAudioPorts::prepare(NativeAudioPortBufferRequest {
            proposal,
            max_block_frames: 4,
            buffer_grant_bytes: reservation(&proposal, 4).unwrap(),
        })
        .unwrap()
        .receipt;
        let phase = NativeConfigurationPhase::AudioPortsStaged(receipt);
        assert_eq!(
            phase.blocked_request(),
            Some(proposal.observed_cohort.request)
        );
        assert_eq!(phase.ready_token(), None);
        assert_eq!(phase.seed_ticket(), None);
    }

    #[test]
    fn buffer_control_correlates_whole_request_and_refuses_malformed_or_oversized_receipts() {
        let p = proposal(true);
        let request = NativeAudioPortBufferRequest {
            proposal: p,
            max_block_frames: 4,
            buffer_grant_bytes: reservation(&p, 4).unwrap(),
        };
        let mut bytes = Vec::new();
        wire::write_request(&mut bytes, request).unwrap();
        assert_eq!(wire::read_request(&mut bytes.as_slice()).unwrap(), request);
        let mut command = Vec::new();
        super::super::protocol::WorkerCommand {
            transport_activity: None,
            kind: super::super::protocol::CommandKind::StageNativeAudioPortBuffers,
            start_sample: 0,
            frames: 0,
            event_count: 0,
            note_count: 0,
        }
        .write_to(&mut command)
        .unwrap();
        command.extend_from_slice(&bytes);
        let mut stream = command.as_slice();
        let super::super::native_worker_command::NativeCommand::StageNativeAudioPortBuffers(
            decoded,
        ) = super::super::native_worker_command::decode(&mut stream, 0).unwrap()
        else {
            panic!("exact new payload kind");
        };
        assert_eq!(decoded, request);
        assert!(stream.is_empty());
        let mut old = bytes.clone();
        old[4..8].copy_from_slice(&(super::super::protocol::PROTOCOL_VERSION - 1).to_le_bytes());
        assert!(wire::read_request(&mut old.as_slice()).is_err());
        for len in [0, 15, bytes.len() - 1] {
            assert!(wire::read_request(&mut &bytes[..len]).is_err());
        }
        let staged = StagedClapAudioPorts::prepare(request).unwrap();
        bytes.clear();
        wire::write_reply(
            &mut bytes,
            NativeAudioPortBufferOutcome::Staged(staged.receipt),
        )
        .unwrap();
        assert_eq!(
            wire::read_reply(&mut bytes.as_slice(), request).unwrap(),
            NativeAudioPortBufferOutcome::Staged(staged.receipt)
        );
        let mut other = request;
        other.buffer_grant_bytes += 1;
        assert!(wire::read_reply(&mut bytes.as_slice(), other).is_err());
        let end = bytes.len();
        for actual in [0_u64, u64::MAX] {
            let mut malformed = bytes.clone();
            malformed[end - 8..].copy_from_slice(&actual.to_le_bytes());
            assert!(wire::read_reply(&mut malformed.as_slice(), request).is_err());
        }
        bytes.clear();
        wire::write_reply(
            &mut bytes,
            NativeAudioPortBufferOutcome::Refused(Refusal::BufferGrantExceeded),
        )
        .unwrap();
        assert_eq!(
            wire::read_reply(&mut bytes.as_slice(), request).unwrap(),
            NativeAudioPortBufferOutcome::Refused(Refusal::BufferGrantExceeded)
        );
        bytes.clear();
        wire::write_failed(&mut bytes, "native metadata query failed").unwrap();
        assert!(wire::read_reply(&mut bytes.as_slice(), request)
            .unwrap_err()
            .to_string()
            .contains("metadata query failed"));
    }
}
