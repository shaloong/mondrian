//! Stopped shared-storage staging. Active transport is replaced only at installation.
use super::protocol::SharedBlockLayout;
use super::{NativeAudioPortBufferReceipt, NativeConfigurationRefusal, NativeRequestCohort};
use crate::{
    AudioProcessorAuxiliaryInputContract, AudioProcessorAuxiliaryOutputContract,
    AudioProcessorHostError,
};
use memmap2::{MmapMut, MmapOptions};
use mondrian_core::AudioChannelLayout;
use std::{fs::File, mem::size_of, num::NonZeroU64, path::Path};

/// Proof carried into shared transport staging.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[expect(
    clippy::large_enum_variant,
    reason = "The stopped PCM receipt is bounded and inline."
)]
pub enum NativeAudioPortMappingBasis {
    /// The installed worker retained staged PCM buffers.
    Pcm(NativeAudioPortBufferReceipt),
    /// PCM remains installed. The worker retained a new Note census.
    Notes {
        /// Exact pending CLAP restart.
        cohort: NativeRequestCohort,
        /// Original stopped attempt token.
        token: NonZeroU64,
        /// Installed maximum block extent.
        max_block_frames: usize,
        /// Installed auxiliary input width.
        auxiliary_input_channels: usize,
    },
}

impl NativeAudioPortMappingBasis {
    pub(crate) fn identity(self) -> (NativeRequestCohort, NonZeroU64) {
        match self {
            Self::Pcm(receipt) => {
                let proposal = receipt.request.proposal;
                (proposal.observed_cohort, proposal.control_token)
            }
            Self::Notes { cohort, token, .. } => (cohort, token),
        }
    }

    fn max_block_frames(self) -> usize {
        match self {
            Self::Pcm(receipt) => receipt.request.max_block_frames,
            Self::Notes { max_block_frames, .. } => max_block_frames,
        }
    }
}

/// A new transport interpretation derived from staged native port buffers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeAudioPortMappingRequest {
    /// Exact stopped transaction basis.
    pub basis: NativeAudioPortMappingBasis,
    /// Existing Main semantic layout; this stage cannot change it.
    pub channel_layout: AudioChannelLayout,
    /// Existing immutable parameter directory extent.
    pub parameter_lane_count: usize,
    /// Existing admitted event capacity, independent of directory/PCM extents.
    pub parameter_event_capacity: usize,
    /// Candidate Note event slots, independent of the proposed PCM lanes.
    pub note_event_capacity: usize,
    /// Candidate Note End slots. MIDI 1-only transport can leave this at zero.
    pub note_end_capacity: usize,
    /// Total native channel width of the installed auxiliary outputs.
    pub auxiliary_output_channels: usize,
    /// Both mappings, typed metadata and complete staging Box layouts overlap old owners.
    pub mapping_grant_bytes: usize,
}

/// Both peers retained matching staged storage; activation/install remain separate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeAudioPortMappingReceipt {
    /// Exact request; cannot be reused for another child, geometry or generation.
    pub request: NativeAudioPortMappingRequest,
    /// Independently computed file/mapping extent on both peers.
    pub shared_bytes: usize,
    /// Actual known parent owners; std path/allocator/kernel internals are excluded.
    pub parent_owner_bytes: usize,
    /// Actual known child owners; no cross-process address union or early credit.
    pub child_owner_bytes: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[expect(
    clippy::large_enum_variant,
    reason = "The bounded Copy mapping receipt preserves the exact inline cross-process accounting contract."
)]
pub enum NativeAudioPortMappingOutcome {
    /// Storage exists on both peers but remains unavailable to processing.
    Staged(NativeAudioPortMappingReceipt),
    /// Existing processing stays blocked; no automatic fallback or retry.
    Refused(NativeConfigurationRefusal),
}

enum MappingFile {
    Parent(tempfile::NamedTempFile),
    Child { _file: File },
}

pub(super) struct StagedNativePortMapping {
    pub(super) shared: MmapMut,
    file: MappingFile,
    pub(super) layout: SharedBlockLayout,
    contracts: Option<NativePortMappingContracts>,
    pub(super) request: NativeAudioPortMappingRequest,
}

pub(super) struct NativePortMappingContracts {
    pub(super) inputs: AudioProcessorAuxiliaryInputContract,
    pub(super) outputs: Option<AudioProcessorAuxiliaryOutputContract>,
}

impl NativePortMappingContracts {
    fn prepare(
        request: NativeAudioPortMappingRequest,
    ) -> Result<Option<Self>, AudioProcessorHostError> {
        let NativeAudioPortMappingBasis::Pcm(buffers) = request.basis else {
            return Ok(None);
        };
        let inputs = buffers.request.proposal.input_contract()?;
        inputs.validate_keys()?;
        Ok(Some(Self {
            inputs,
            outputs: buffers.request.proposal.output_contract()?,
        }))
    }
}

fn invalid(detail: &'static str) -> AudioProcessorHostError {
    AudioProcessorHostError::InvalidContract(detail.to_owned())
}

pub(crate) fn geometry(
    request: NativeAudioPortMappingRequest,
) -> Result<SharedBlockLayout, AudioProcessorHostError> {
    let frames = request.basis.max_block_frames();
    let channel_layout_supported = match request.basis {
        NativeAudioPortMappingBasis::Pcm(receipt) if !receipt.request.proposal.is_clap() => {
            super::vst3_speaker_layout::arrangement(request.channel_layout).is_some()
        }
        _ => super::clap_speaker_layout::layout_port_type(request.channel_layout).is_some(),
    };
    if frames == 0
        || !channel_layout_supported
        || request.parameter_lane_count > 4096
        || frames
            .checked_mul(request.parameter_lane_count)
            .is_none_or(|dense| request.parameter_event_capacity > dense)
    {
        return Err(invalid("staged port mapping changes its admitted context"));
    }
    let (channels, outputs) = match request.basis {
        NativeAudioPortMappingBasis::Pcm(b) => {
            let proposal = b.request.proposal;
            let buffer_bound = super::clap_audio_port_buffers::reservation(&proposal, frames)
                .ok_or_else(|| invalid("invalid staged port geometry"))?;
            if b.reservation_bytes != buffer_bound
                || b.allocated_bytes == 0
                || b.allocated_bytes > buffer_bound
                || b.request.buffer_grant_bytes < buffer_bound
                || proposal
                    .outputs()
                    .any(|p| p.is_main && p.channel_layout != request.channel_layout)
                || proposal.inputs().any(|p| {
                    p.is_main
                        && if proposal.is_clap() {
                            super::ClapMainAudioInput::from_layout(
                                request.channel_layout,
                                p.channel_layout,
                            )
                            .is_none()
                        } else {
                            p.channel_layout != request.channel_layout
                        }
                })
            {
                return Err(invalid("staged PCM mapping changes its admitted context"));
            }
            let channels = proposal
                .inputs()
                .filter(|p| !p.is_main)
                .map(|p| p.channel_layout.channel_count())
                .sum::<usize>();
            (
                channels,
                proposal.output_channels(request.auxiliary_output_channels),
            )
        }
        NativeAudioPortMappingBasis::Notes { cohort, auxiliary_input_channels, .. } => {
            if cohort.request != mondrian_core::NativeAudioReprepareRequest::ClapRestart
                || cohort.serial == 0
                || cohort.exhausted()
            {
                return Err(invalid("invalid Note mapping cohort"));
            }
            (auxiliary_input_channels, request.auxiliary_output_channels)
        }
    };
    let samples = channels
        .checked_mul(frames)
        .ok_or_else(|| invalid("input mapping sample extent overflowed"))?;
    SharedBlockLayout::with_auxiliary_samples(
        frames,
        request.channel_layout.channel_count(),
        samples,
        request.parameter_event_capacity,
    )?
    .with_auxiliary_outputs(frames, outputs)?
    .with_notes(request.note_event_capacity, request.note_end_capacity)
}

/// Both peers validate the proposed mapping against their current live transport.
pub(super) fn matches_installed_transport(
    request: NativeAudioPortMappingRequest,
    render: crate::AudioRenderContract,
    parameter_lane_count: usize,
    installed: SharedBlockLayout,
    notes: Option<crate::AudioNoteExecutionLimits>,
) -> bool {
    let frames = render.max_block_frames;
    if request.channel_layout != render.channel_layout
        || request.basis.max_block_frames() != frames
        || request.parameter_lane_count != parameter_lane_count
        || request.auxiliary_output_channels.checked_mul(frames)
            != Some(installed.auxiliary_outputs_samples)
    {
        return false;
    }
    let Ok(proposed) = geometry(request) else {
        return false;
    };
    let output_channels = match request.basis {
        NativeAudioPortMappingBasis::Pcm(b) => {
            b.request.proposal.output_channels(request.auxiliary_output_channels)
        }
        NativeAudioPortMappingBasis::Notes { .. } => {
            if notes.is_none()
                || proposed.auxiliary_samples != installed.auxiliary_samples
                || proposed.note_end_capacity == installed.note_end_capacity
            {
                return false;
            }
            request.auxiliary_output_channels
        }
    };
    let expected = match notes {
        Some(_) => installed.with_replaced_ports(
            render,
            proposed.auxiliary_samples,
            output_channels,
            notes,
        ),
        None => installed.with_replaced_auxiliary_pcm(
            render,
            proposed.auxiliary_samples,
            output_channels,
        ),
    };
    expected.is_ok_and(|layout| layout == proposed)
}

/// One conservative peer bound; Root admits two peers before either allocates.
pub(crate) fn role_reservation(request: NativeAudioPortMappingRequest) -> Option<usize> {
    let layout = geometry(request).ok()?;
    let fixed = size_of::<StagedNativePortMapping>().checked_add(layout.total_bytes)?;
    match request.basis {
        NativeAudioPortMappingBasis::Pcm(b) => fixed
            .checked_add(b.request.proposal.input_metadata_bytes()?)?
            .checked_add(b.request.proposal.output_metadata_bytes()?),
        NativeAudioPortMappingBasis::Notes { .. } => Some(fixed),
    }
}

pub(crate) fn reservation(request: NativeAudioPortMappingRequest) -> Option<usize> {
    role_reservation(request)?.checked_mul(2)
}

pub(crate) fn shared_bytes(request: NativeAudioPortMappingRequest) -> Option<usize> {
    Some(geometry(request).ok()?.total_bytes)
}

// Staged bytes are not audio yet. A four-byte initialization challenge verifies
// that the actual mappings share one backing file. The parent clears it before
// any later promotion; neither peer processes this staging storage.
fn challenge(request: NativeAudioPortMappingRequest) -> u32 {
    let (cohort, token) = request.basis.identity();
    let token = token.get();
    (token as u32) ^ ((token >> 32) as u32) ^ cohort.serial ^ 0x4d41_494d
}

impl StagedNativePortMapping {
    pub(super) fn into_parent(
        self: Box<Self>,
    ) -> (
        MmapMut,
        tempfile::NamedTempFile,
        SharedBlockLayout,
        Option<NativePortMappingContracts>,
    ) {
        let Self { shared, file, layout, contracts, .. } = *self;
        let MappingFile::Parent(file) = file else {
            unreachable!("parent constructor retains parent file")
        };
        (shared, file, layout, contracts)
    }

    pub(super) fn into_child(
        self: Box<Self>,
    ) -> (
        MmapMut,
        File,
        SharedBlockLayout,
        Option<NativePortMappingContracts>,
    ) {
        let Self { shared, file, layout, contracts, .. } = *self;
        let MappingFile::Child { _file: file } = file else {
            unreachable!("child constructor retains child file")
        };
        (shared, file, layout, contracts)
    }

    pub(super) fn known_bytes(&self) -> Option<usize> {
        let mut n = size_of::<Self>().checked_add(self.shared.len())?;
        if let Some(contracts) = &self.contracts {
            n = n.checked_add(super::input_contract_bytes(&contracts.inputs, true)?)?;
            if let Some(outputs) = &contracts.outputs {
                n =
                    n.checked_add(super::isolated_output_contract_allocated_bytes(outputs).ok()?)?;
            }
        }
        Some(n)
    }
    pub(super) fn path(&self) -> Option<&Path> {
        match &self.file {
            MappingFile::Parent(file) => Some(file.path()),
            MappingFile::Child { .. } => None,
        }
    }
    pub(super) fn create_parent(
        request: NativeAudioPortMappingRequest,
        directory: &Path,
    ) -> Result<Box<Self>, AudioProcessorHostError> {
        let bound =
            reservation(request).ok_or_else(|| invalid("port mapping owner bound unavailable"))?;
        if bound > request.mapping_grant_bytes {
            return Err(invalid("port mapping grant is insufficient"));
        }
        let layout = geometry(request)?;
        let contracts = NativePortMappingContracts::prepare(request)?;
        let file = tempfile::NamedTempFile::new_in(directory)
            .map_err(|_| invalid("port mapping file creation failed"))?;
        file.as_file()
            .set_len(layout.total_bytes as u64)
            .map_err(|_| invalid("port mapping file sizing failed"))?;
        // SAFETY: this unique fixed-size file is retained by the owner and never
        // resized. Staged access follows the sole control-channel handoff.
        let mut shared =
            unsafe { MmapOptions::new().len(layout.total_bytes).map_mut(file.as_file()) }
                .map_err(|_| invalid("port mapping parent map failed"))?;
        shared[..4].copy_from_slice(&challenge(request).to_le_bytes());
        let owner = Box::new(Self {
            shared,
            file: MappingFile::Parent(file),
            layout,
            contracts,
            request,
        });
        if owner.known_bytes().is_none_or(|n| n > bound / 2) {
            return Err(invalid("port mapping parent owners exceeded admission"));
        }
        Ok(owner)
    }
    pub(super) fn open_child(
        request: NativeAudioPortMappingRequest,
        path: &Path,
        directory: &Path,
    ) -> Result<Box<Self>, AudioProcessorHostError> {
        let bound =
            reservation(request).ok_or_else(|| invalid("port mapping owner bound unavailable"))?;
        if bound > request.mapping_grant_bytes {
            return Err(invalid("port mapping grant is insufficient"));
        }
        let canonical = path
            .canonicalize()
            .map_err(|_| invalid("port mapping path resolution failed"))?;
        let directory = directory
            .canonicalize()
            .map_err(|_| invalid("port mapping directory resolution failed"))?;
        if canonical.parent() != Some(directory.as_path()) {
            return Err(invalid(
                "input mapping escaped its original process directory",
            ));
        }
        let layout = geometry(request)?;
        let file = File::options()
            .read(true)
            .write(true)
            .open(&canonical)
            .map_err(|_| invalid("port mapping child open failed"))?;
        if file
            .metadata()
            .map_err(|_| invalid("input mapping metadata query failed"))?
            .len()
            != layout.total_bytes as u64
        {
            return Err(invalid(
                "port mapping file extent differs from typed geometry",
            ));
        }
        let contracts = NativePortMappingContracts::prepare(request)?;
        // SAFETY: same fixed-size parent-owned file, exact extent checked above;
        // no active processing view exists and peers hand access over via IPC.
        let mut shared = unsafe { MmapOptions::new().len(layout.total_bytes).map_mut(&file) }
            .map_err(|_| invalid("port mapping child map failed"))?;
        if shared[..4] != challenge(request).to_le_bytes() {
            return Err(invalid("port mapping backing challenge mismatch"));
        }
        shared[..4].copy_from_slice(&(!challenge(request)).to_le_bytes());
        std::sync::atomic::fence(std::sync::atomic::Ordering::Release);
        let owner = Box::new(Self {
            shared,
            file: MappingFile::Child { _file: file },
            layout,
            contracts,
            request,
        });
        if owner.known_bytes().is_none_or(|n| n > bound / 2) {
            return Err(invalid("port mapping child owners exceeded admission"));
        }
        Ok(owner)
    }
    pub(super) fn verify_child_backing(&mut self) -> Result<(), AudioProcessorHostError> {
        std::sync::atomic::fence(std::sync::atomic::Ordering::Acquire);
        if self.shared[..4] != (!challenge(self.request)).to_le_bytes() {
            return Err(invalid(
                "port mapping acknowledgement has no matching shared backing",
            ));
        }
        self.shared[..4].fill(0);
        std::sync::atomic::fence(std::sync::atomic::Ordering::Release);
        Ok(())
    }
}

pub(super) mod wire {
    use super::super::clap_audio_port_buffers::wire::{decode_receipt, encode_receipt, RECEIPT};
    use super::super::native_configuration_wire::{
        decode_native_port_layout, encode_native_port_layout, refusal_from_tag, refusal_tag,
    };
    use super::super::protocol::PROTOCOL_VERSION;
    use super::*;
    use std::io::{self, Read, Write};
    pub(super) const MAX_PATH: usize = 4096;
    const META: usize = RECEIPT + 56;
    const REQUEST: usize = META + 16;
    const REPLY: usize = META + 24;

    pub(crate) struct OwnedRequest {
        pub request: NativeAudioPortMappingRequest,
        pub path: String,
        pub parent_bytes: usize,
    }
    fn invalid() -> io::Error {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid input mapping control frame",
        )
    }
    fn put(bytes: &mut [u8], at: usize, value: usize) {
        bytes[at..at + 8].copy_from_slice(&(value as u64).to_le_bytes());
    }
    fn get(bytes: &[u8], at: usize) -> io::Result<usize> {
        usize::try_from(u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap()))
            .map_err(|_| invalid())
    }
    fn header(writer: &mut impl Write, status: u32, size: usize) -> io::Result<()> {
        let mut bytes = [0; 16];
        bytes[..4].copy_from_slice(b"MAIM");
        bytes[4..8].copy_from_slice(&PROTOCOL_VERSION.to_le_bytes());
        bytes[8..12].copy_from_slice(&status.to_le_bytes());
        bytes[12..].copy_from_slice(&(size as u32).to_le_bytes());
        writer.write_all(&bytes)
    }
    fn read_header(reader: &mut impl Read) -> io::Result<(u32, usize)> {
        let mut bytes = [0; 16];
        reader.read_exact(&mut bytes)?;
        if &bytes[..4] != b"MAIM" || bytes[4..8] != PROTOCOL_VERSION.to_le_bytes() {
            return Err(invalid());
        }
        Ok((
            u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
            u32::from_le_bytes(bytes[12..].try_into().unwrap()) as usize,
        ))
    }
    fn meta(request: NativeAudioPortMappingRequest) -> io::Result<[u8; META]> {
        if reservation(request).is_none_or(|n| n > request.mapping_grant_bytes) {
            return Err(invalid());
        }
        let mut bytes = [0; META];
        match request.basis {
            NativeAudioPortMappingBasis::Pcm(buffers) => {
                bytes[..RECEIPT].copy_from_slice(&encode_receipt(buffers)?);
            }
            NativeAudioPortMappingBasis::Notes {
                cohort,
                token,
                max_block_frames,
                auxiliary_input_channels,
            } => {
                bytes[RECEIPT + 16] = 1;
                bytes[..8].copy_from_slice(&token.get().to_le_bytes());
                bytes[8..12].copy_from_slice(&cohort.serial.to_le_bytes());
                put(&mut bytes, 16, max_block_frames);
                put(&mut bytes, 24, auxiliary_input_channels);
            }
        }
        let bits = encode_native_port_layout(request.channel_layout)?;
        bytes[RECEIPT..RECEIPT + 8].copy_from_slice(&bits.to_le_bytes());
        bytes[RECEIPT + 8..RECEIPT + 12]
            .copy_from_slice(&(request.parameter_lane_count as u32).to_le_bytes());
        bytes[RECEIPT + 12..RECEIPT + 16]
            .copy_from_slice(&(request.auxiliary_output_channels as u32).to_le_bytes());
        put(&mut bytes, RECEIPT + 24, request.mapping_grant_bytes);
        put(&mut bytes, RECEIPT + 32, request.parameter_event_capacity);
        put(&mut bytes, RECEIPT + 40, request.note_event_capacity);
        put(&mut bytes, RECEIPT + 48, request.note_end_capacity);
        Ok(bytes)
    }
    fn parse(bytes: &[u8; META]) -> io::Result<NativeAudioPortMappingRequest> {
        let basis = match bytes[RECEIPT + 16..RECEIPT + 24] {
            [0, 0, 0, 0, 0, 0, 0, 0] => NativeAudioPortMappingBasis::Pcm(decode_receipt(
                bytes[..RECEIPT].try_into().unwrap(),
            )?),
            [1, 0, 0, 0, 0, 0, 0, 0]
                if bytes[12..16] == [0; 4] && bytes[32..RECEIPT].iter().all(|&b| b == 0) =>
            {
                NativeAudioPortMappingBasis::Notes {
                    cohort: NativeRequestCohort {
                        request: mondrian_core::NativeAudioReprepareRequest::ClapRestart,
                        serial: u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
                    },
                    token: NonZeroU64::new(u64::from_le_bytes(bytes[..8].try_into().unwrap()))
                        .ok_or_else(invalid)?,
                    max_block_frames: get(bytes, 16)?,
                    auxiliary_input_channels: get(bytes, 24)?,
                }
            }
            _ => return Err(invalid()),
        };
        let bits = u64::from_le_bytes(bytes[RECEIPT..RECEIPT + 8].try_into().unwrap());
        let request = NativeAudioPortMappingRequest {
            basis,
            channel_layout: decode_native_port_layout(bits)?,
            parameter_lane_count: u32::from_le_bytes(
                bytes[RECEIPT + 8..RECEIPT + 12].try_into().unwrap(),
            ) as usize,
            parameter_event_capacity: get(bytes, RECEIPT + 32)?,
            note_event_capacity: get(bytes, RECEIPT + 40)?,
            note_end_capacity: get(bytes, RECEIPT + 48)?,
            auxiliary_output_channels: u32::from_le_bytes(
                bytes[RECEIPT + 12..RECEIPT + 16].try_into().unwrap(),
            ) as usize,
            mapping_grant_bytes: get(bytes, RECEIPT + 24)?,
        };
        meta(request)?;
        Ok(request)
    }
    pub(crate) fn validate_request(
        request: NativeAudioPortMappingRequest,
        path: &str,
        parent: usize,
    ) -> io::Result<()> {
        meta(request)?;
        let bound = role_reservation(request).ok_or_else(invalid)?;
        if path.is_empty()
            || path.len() > MAX_PATH
            || path.as_bytes().contains(&0)
            || parent
                < geometry(request).map_err(|_| invalid())?.total_bytes
                    + size_of::<StagedNativePortMapping>()
            || parent > bound
        {
            return Err(invalid());
        }
        Ok(())
    }
    pub(crate) fn write_request(
        writer: &mut impl Write,
        request: NativeAudioPortMappingRequest,
        path: &str,
        parent: usize,
    ) -> io::Result<()> {
        validate_request(request, path, parent)?;
        let mut bytes = [0; REQUEST];
        bytes[..META].copy_from_slice(&meta(request)?);
        put(&mut bytes, META, parent);
        bytes[META + 8..META + 12].copy_from_slice(&(path.len() as u32).to_le_bytes());
        header(writer, 0, REQUEST + path.len())?;
        writer.write_all(&bytes)?;
        writer.write_all(path.as_bytes())?;
        writer.flush()
    }
    pub(crate) fn read_request(reader: &mut impl Read) -> io::Result<OwnedRequest> {
        let (status, extent) = read_header(reader)?;
        if status != 0 || extent <= REQUEST || extent > REQUEST + MAX_PATH {
            return Err(invalid());
        }
        let mut bytes = [0; REQUEST];
        reader.read_exact(&mut bytes)?;
        if bytes[META + 12..] != [0; 4] {
            return Err(invalid());
        }
        let count = u32::from_le_bytes(bytes[META + 8..META + 12].try_into().unwrap()) as usize;
        if count != extent - REQUEST {
            return Err(invalid());
        }
        let request = parse(bytes[..META].try_into().unwrap())?;
        let parent_bytes = get(&bytes, META)?;
        let mut raw = [0; MAX_PATH];
        reader.read_exact(&mut raw[..count])?;
        let path = std::str::from_utf8(&raw[..count]).map_err(|_| invalid())?;
        validate_request(request, path, parent_bytes)?;
        let mut owned = String::new();
        owned.try_reserve_exact(count).map_err(|_| invalid())?;
        if owned.capacity() > MAX_PATH {
            return Err(invalid());
        }
        owned.push_str(path);
        Ok(OwnedRequest { request, path: owned, parent_bytes })
    }
    fn validate_receipt(receipt: NativeAudioPortMappingReceipt) -> io::Result<()> {
        meta(receipt.request)?;
        let layout = geometry(receipt.request).map_err(|_| invalid())?;
        let bound = role_reservation(receipt.request).ok_or_else(invalid)?;
        let minimum = layout
            .total_bytes
            .checked_add(size_of::<StagedNativePortMapping>())
            .ok_or_else(invalid)?;
        if receipt.shared_bytes != layout.total_bytes
            || receipt.parent_owner_bytes < minimum
            || receipt.parent_owner_bytes > bound
            || receipt.child_owner_bytes < minimum
            || receipt.child_owner_bytes > bound
        {
            return Err(invalid());
        }
        Ok(())
    }
    pub(crate) fn write_reply(
        writer: &mut impl Write,
        outcome: NativeAudioPortMappingOutcome,
    ) -> io::Result<()> {
        match outcome {
            NativeAudioPortMappingOutcome::Refused(refusal) => {
                header(writer, 1, 4)?;
                writer.write_all(&refusal_tag(refusal).to_le_bytes())?;
            }
            NativeAudioPortMappingOutcome::Staged(receipt) => {
                validate_receipt(receipt)?;
                let mut bytes = [0; REPLY];
                bytes[..META].copy_from_slice(&meta(receipt.request)?);
                put(&mut bytes, META, receipt.shared_bytes);
                put(&mut bytes, META + 8, receipt.parent_owner_bytes);
                put(&mut bytes, META + 16, receipt.child_owner_bytes);
                header(writer, 0, REPLY)?;
                writer.write_all(&bytes)?;
            }
        }
        writer.flush()
    }
    pub(crate) fn write_failed(writer: &mut impl Write, detail: &str) -> io::Result<()> {
        let mut n = detail.len().min(4096);
        while !detail.is_char_boundary(n) {
            n -= 1;
        }
        header(writer, 2, n)?;
        writer.write_all(&detail.as_bytes()[..n])?;
        writer.flush()
    }
    pub(crate) fn read_reply(
        reader: &mut impl Read,
        expected: NativeAudioPortMappingRequest,
        parent: usize,
    ) -> io::Result<NativeAudioPortMappingOutcome> {
        match read_header(reader)? {
            (1, 4) => {
                let mut raw = [0; 4];
                reader.read_exact(&mut raw)?;
                Ok(NativeAudioPortMappingOutcome::Refused(refusal_from_tag(
                    u32::from_le_bytes(raw),
                )?))
            }
            (2, n) if n <= 4096 => {
                let mut raw = [0; 4096];
                reader.read_exact(&mut raw[..n])?;
                Err(io::Error::other(
                    std::str::from_utf8(&raw[..n]).map_err(|_| invalid())?.to_owned(),
                ))
            }
            (0, REPLY) => {
                let mut raw = [0; REPLY];
                reader.read_exact(&mut raw)?;
                let receipt = NativeAudioPortMappingReceipt {
                    request: parse(raw[..META].try_into().unwrap())?,
                    shared_bytes: get(&raw, META)?,
                    parent_owner_bytes: get(&raw, META + 8)?,
                    child_owner_bytes: get(&raw, META + 16)?,
                };
                validate_receipt(receipt)?;
                if receipt.request != expected || receipt.parent_owner_bytes != parent {
                    return Err(invalid());
                }
                Ok(NativeAudioPortMappingOutcome::Staged(receipt))
            }
            _ => Err(invalid()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        NativeAudioPort, NativeAudioPortBufferRequest, NativeAudioPortProposal, NativeRequestCohort,
    };
    use super::*;
    use std::num::NonZeroU64;

    fn pcm_receipt(request: NativeAudioPortMappingRequest) -> NativeAudioPortBufferReceipt {
        let NativeAudioPortMappingBasis::Pcm(receipt) = request.basis else {
            panic!("expected PCM test receipt");
        };
        receipt
    }

    fn request(frames: usize, mono: bool) -> NativeAudioPortMappingRequest {
        let layout = if mono {
            AudioChannelLayout::Mono
        } else {
            AudioChannelLayout::Stereo
        };
        request_with_layout(frames, layout)
    }

    fn request_with_layout(
        frames: usize,
        layout: AudioChannelLayout,
    ) -> NativeAudioPortMappingRequest {
        let mut proposal = NativeAudioPortProposal::new(
            NativeRequestCohort::new(3, mondrian_core::NativeAudioReprepareRequest::ClapRestart)
                .unwrap(),
            NonZeroU64::new(9).unwrap(),
        )
        .unwrap();
        proposal
            .push(NativeAudioPort {
                native_id: 0,
                channel_layout: layout,
                is_main: true,
            })
            .unwrap();
        if layout != AudioChannelLayout::Mono {
            proposal
                .push(NativeAudioPort {
                    native_id: 11,
                    channel_layout: AudioChannelLayout::Mono,
                    is_main: false,
                })
                .unwrap();
            proposal
                .push(NativeAudioPort {
                    native_id: 7,
                    channel_layout: AudioChannelLayout::Stereo,
                    is_main: false,
                })
                .unwrap();
        }
        let bytes = super::super::clap_audio_port_buffers::reservation(&proposal, frames).unwrap();
        let buffers = super::super::clap_audio_port_buffers::StagedClapAudioPorts::prepare(
            NativeAudioPortBufferRequest {
                proposal,
                max_block_frames: frames,
                buffer_grant_bytes: bytes,
            },
        )
        .unwrap()
        .receipt;
        let mut request = NativeAudioPortMappingRequest {
            basis: NativeAudioPortMappingBasis::Pcm(buffers),
            channel_layout: layout,
            parameter_lane_count: 0,
            parameter_event_capacity: 0,
            note_event_capacity: 0,
            note_end_capacity: 0,
            auxiliary_output_channels: 0,
            mapping_grant_bytes: 0,
        };
        request.mapping_grant_bytes = reservation(request).unwrap();
        request
    }

    #[test]
    fn port_mapping_uses_installed_event_capacities_and_repacks_pcm() {
        let mut request = request(7, false);
        request.parameter_lane_count = 1;
        request.parameter_event_capacity = 2;
        request.mapping_grant_bytes = reservation(request).unwrap();
        let frames = request.basis.max_block_frames();
        let render = crate::AudioRenderContract {
            sample_rate: 48_000,
            channel_layout: request.channel_layout,
            max_block_frames: frames,
            processing_mode: crate::AudioProcessingMode::Offline,
            processor_session_scratch_budget_bytes: 0,
            public_output_lookahead_budget_frames: 0,
            compensation_delay_scratch_budget_bytes: 0,
        };
        let installed = SharedBlockLayout::with_auxiliary_samples(
            frames,
            render.channel_layout.channel_count(),
            frames,
            request.parameter_event_capacity,
        )
        .unwrap();
        let lanes = request.parameter_lane_count;
        assert!(matches_installed_transport(
            request, render, lanes, installed, None
        ));
        let with_notes = installed.with_notes(3, 2).unwrap();
        let repacked = with_notes.with_replaced_auxiliary_pcm(render, frames * 3, 1).unwrap();
        assert_eq!(repacked.main_samples, with_notes.main_samples);
        assert_eq!(repacked.event_capacity, with_notes.event_capacity);
        assert_eq!(repacked.note_event_capacity, with_notes.note_event_capacity);
        assert_eq!(repacked.note_end_capacity, with_notes.note_end_capacity);
        assert!(repacked.note_events_offset > with_notes.note_events_offset);
        assert!(!matches_installed_transport(
            request, render, lanes, with_notes, None
        ));
        request.note_event_capacity = with_notes.note_event_capacity;
        request.note_end_capacity = with_notes.note_end_capacity;
        request.mapping_grant_bytes = reservation(request).unwrap();
        assert!(matches_installed_transport(
            request, render, lanes, with_notes, None
        ));
        assert_eq!(
            geometry(request).unwrap(),
            with_notes.with_replaced_auxiliary_pcm(render, frames * 3, 0).unwrap(),
        );
        let mut stale = request;
        stale.note_end_capacity -= 1;
        assert!(!matches_installed_transport(
            stale, render, lanes, with_notes, None
        ));

        let old_events = SharedBlockLayout::with_auxiliary_samples(
            frames,
            render.channel_layout.channel_count(),
            frames,
            request.parameter_event_capacity + 1,
        )
        .unwrap();
        assert!(!matches_installed_transport(
            request, render, lanes, old_events, None
        ));
    }

    #[test]
    fn note_only_mapping_preserves_pcm_offsets_and_requires_staged_limits() {
        let mut request = request_with_layout(5, AudioChannelLayout::Surround51Side);
        request.note_event_capacity = 3;
        let installed = geometry(request).unwrap();
        let (cohort, token) = request.basis.identity();
        request.basis = NativeAudioPortMappingBasis::Notes {
            cohort,
            token,
            max_block_frames: 5,
            auxiliary_input_channels: installed.auxiliary_samples / 5,
        };
        request.note_end_capacity = 2;
        request.mapping_grant_bytes = reservation(request).unwrap();
        let render = crate::AudioRenderContract {
            sample_rate: 48_000,
            channel_layout: request.channel_layout,
            max_block_frames: 5,
            processing_mode: crate::AudioProcessingMode::Offline,
            processor_session_scratch_budget_bytes: 0,
            public_output_lookahead_budget_frames: 0,
            compensation_delay_scratch_budget_bytes: 0,
        };
        let limits = crate::AudioNoteExecutionLimits {
            input_events: request.note_event_capacity,
            output_ends: request.note_end_capacity,
            retained_records: 3,
            live_voices: 2,
        };
        assert!(!matches_installed_transport(
            request, render, 0, installed, None
        ));
        assert!(matches_installed_transport(
            request,
            render,
            0,
            installed,
            Some(limits)
        ));
        let directory = tempfile::tempdir().unwrap();
        let mut parent = StagedNativePortMapping::create_parent(request, directory.path()).unwrap();
        let path = parent.path().unwrap();
        let mut frame = Vec::new();
        wire::write_request(
            &mut frame,
            request,
            path.to_str().unwrap(),
            parent.known_bytes().unwrap(),
        )
        .unwrap();
        let owned = wire::read_request(&mut frame.as_slice()).unwrap();
        assert_eq!(owned.request, request);
        let child = StagedNativePortMapping::open_child(
            owned.request,
            Path::new(&owned.path),
            directory.path(),
        )
        .unwrap();
        parent.verify_child_backing().unwrap();
        assert!(parent.contracts.is_none() && child.contracts.is_none());
        assert_eq!(child.layout.note_ends_offset, installed.note_ends_offset);
        assert_eq!(child.layout.note_end_capacity, limits.output_ends);
        assert_eq!(child.layout.auxiliary_samples, installed.auxiliary_samples);
    }

    #[test]
    fn both_actual_mappings_share_one_exact_backing_and_keep_typed_inputs() {
        use AudioChannelLayout as Layout;
        for (frames, layout) in [
            (1, Layout::Mono),
            (4, Layout::Stereo),
            (64, Layout::Stereo),
            (4, Layout::Surround51Side),
            (4, Layout::Surround51Back),
            (64, Layout::Surround71),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let request = request_with_layout(frames, layout);
            let mut parent =
                StagedNativePortMapping::create_parent(request, directory.path()).unwrap();
            assert!(
                parent.verify_child_backing().is_err(),
                "a parent-only map is not a receipt"
            );
            let mut frame = Vec::new();
            wire::write_request(
                &mut frame,
                request,
                parent.path().unwrap().to_str().unwrap(),
                parent.known_bytes().unwrap(),
            )
            .unwrap();
            let owned = wire::read_request(&mut frame.as_slice()).unwrap();
            assert_eq!(owned.request, request);
            let child = StagedNativePortMapping::open_child(
                owned.request,
                Path::new(&owned.path),
                directory.path(),
            )
            .unwrap();
            assert_eq!(parent.layout, child.layout);
            assert_eq!(
                parent.contracts.as_ref().unwrap().inputs,
                child.contracts.as_ref().unwrap().inputs
            );
            assert!(
                parent.known_bytes().unwrap() + child.known_bytes().unwrap()
                    <= request.mapping_grant_bytes
            );
            assert_eq!(parent.layout.main_samples, frames * layout.channel_count());
            if layout != Layout::Mono {
                assert_eq!(
                    child
                        .contracts
                        .as_ref()
                        .unwrap()
                        .inputs
                        .buses
                        .iter()
                        .map(|b| (&*b.bus_key, b.channel_layout))
                        .collect::<Vec<_>>(),
                    [
                        ("clap.audio-input.11", AudioChannelLayout::Mono),
                        ("clap.audio-input.7", AudioChannelLayout::Stereo)
                    ]
                );
                assert_eq!(child.layout.auxiliary_samples, frames * 3);
            }
            parent.verify_child_backing().unwrap();
            assert!(parent.shared.iter().all(|&b| b == 0));
            assert!(
                child.shared.iter().all(|&b| b == 0),
                "cleared bytes are observed through the second actual map"
            );
        }
    }

    #[test]
    fn sparse_parameters_notes_and_mixed_output_width_survive_both_maps_and_correlated_control() {
        let directory = tempfile::tempdir().unwrap();
        let mut req = request(16_384, false);
        req.parameter_lane_count = 65;
        req.parameter_event_capacity = 65;
        req.note_event_capacity = 9;
        req.note_end_capacity = 5;
        req.auxiliary_output_channels = 3;
        req.mapping_grant_bytes = reservation(req).unwrap();
        let mut parent = StagedNativePortMapping::create_parent(req, directory.path()).unwrap();
        let child =
            StagedNativePortMapping::open_child(req, parent.path().unwrap(), directory.path())
                .unwrap();
        assert_eq!(parent.layout, child.layout);
        assert_eq!(parent.layout.event_capacity, req.parameter_event_capacity);
        assert_eq!(parent.layout.note_event_capacity, req.note_event_capacity);
        assert_eq!(parent.layout.note_end_capacity, req.note_end_capacity);
        assert_eq!(
            parent.layout.auxiliary_outputs_samples,
            req.basis.max_block_frames() * 3
        );
        parent.verify_child_backing().unwrap();
        let mut bytes = Vec::new();
        wire::write_request(
            &mut bytes,
            req,
            "original/sparse",
            role_reservation(req).unwrap(),
        )
        .unwrap();
        assert_eq!(
            wire::read_request(&mut bytes.as_slice()).unwrap().request,
            req
        );
        let mut stale = req;
        stale.parameter_event_capacity += 1;
        stale.mapping_grant_bytes = reservation(stale).unwrap();
        assert!(StagedNativePortMapping::open_child(
            stale,
            parent.path().unwrap(),
            directory.path(),
        )
        .is_err());
        let mut invalid = req;
        invalid.parameter_event_capacity = 65 * 16_384 + 1;
        assert!(geometry(invalid).is_err());
    }

    #[test]
    fn output_topology_moves_exact_native_and_aligned_shared_capacity() {
        use super::super::clap_audio_port_buffers::{
            reservation as buffer_reservation, StagedClapAudioPorts,
        };
        use super::super::isolated_transport_output_contract_reservation_bytes as transport_metadata;
        use AudioChannelLayout::Mono;
        let directory = tempfile::tempdir().unwrap();
        let stereo_layout = AudioChannelLayout::Stereo;
        let mono = &[(11, Mono)][..];
        let stereo = &[(11, stereo_layout)][..];
        let inserted = &[(7, Mono), (11, stereo_layout)][..];
        let reordered = &[(11, stereo_layout), (7, Mono)][..];
        for frames in [3, 4] {
            let base = request(frames, false);
            let render = crate::AudioRenderContract {
                sample_rate: 48_000,
                channel_layout: base.channel_layout,
                max_block_frames: frames,
                processing_mode: crate::AudioProcessingMode::Realtime,
                processor_session_scratch_budget_bytes: 0,
                public_output_lookahead_budget_frames: 0,
                compensation_delay_scratch_budget_bytes: 0,
            };
            let shape = |before: &[(u32, AudioChannelLayout)],
                         after: &[(u32, AudioChannelLayout)]| {
                let mut next = base;
                let mut buffer_request = pcm_receipt(next).request;
                let request = &mut buffer_request;
                request
                    .proposal
                    .push_output(NativeAudioPort {
                        native_id: 0,
                        is_main: true,
                        channel_layout: render.channel_layout,
                    })
                    .unwrap();
                for &(native_id, channel_layout) in after {
                    request
                        .proposal
                        .push_output(NativeAudioPort { native_id, is_main: false, channel_layout })
                        .unwrap();
                }
                request.buffer_grant_bytes = buffer_reservation(&request.proposal, frames).unwrap();
                let planes = StagedClapAudioPorts::prepare(*request).unwrap();
                let (output, contracts) = planes.output.as_ref().unwrap();
                assert_eq!(output.pcm.len(), after.len() + 1);
                assert_eq!(contracts.buses.len(), after.len());
                for ((planes, bus), &(id, layout)) in
                    output.pcm[1..].iter().zip(&contracts.buses).zip(after)
                {
                    assert_eq!(planes.len(), layout.channel_count());
                    assert_eq!(bus.bus_key, format!("clap.audio-output.{id}"));
                }
                next.basis = NativeAudioPortMappingBasis::Pcm(planes.receipt);
                next.parameter_lane_count = 2;
                next.parameter_event_capacity = 2;
                next.auxiliary_output_channels =
                    before.iter().map(|(_, layout)| layout.channel_count()).sum();
                next.mapping_grant_bytes = reservation(next).unwrap();
                next
            };
            for (before, after) in [
                (mono, stereo),
                (stereo, mono),
                (stereo, inserted),
                (inserted, stereo),
                (inserted, reordered),
                (stereo, &[][..]),
                (&[][..], inserted),
            ] {
                let old = shape(before, before);
                let installed =
                    pcm_receipt(old).request.proposal.output_contract().unwrap().unwrap();
                let old_owners = pcm_receipt(old).allocated_bytes
                    + geometry(old).unwrap().total_bytes
                    + transport_metadata(&installed).unwrap();

                let next = shape(before, after);
                let mut parent =
                    StagedNativePortMapping::create_parent(next, directory.path()).unwrap();
                let child = StagedNativePortMapping::open_child(
                    next,
                    parent.path().unwrap(),
                    directory.path(),
                )
                .unwrap();
                parent.verify_child_backing().unwrap();
                assert_eq!(parent.layout, child.layout);
                assert_eq!(
                    parent.contracts.as_ref().unwrap().outputs,
                    child.contracts.as_ref().unwrap().outputs
                );
                assert_eq!(
                    child.layout.auxiliary_outputs_samples,
                    frames * after.iter().map(|(_, layout)| layout.channel_count()).sum::<usize>()
                );

                let proposal = pcm_receipt(next).request.proposal;
                let next_outputs = child.contracts.as_ref().unwrap().outputs.as_ref().unwrap();
                let migrated = pcm_receipt(next).allocated_bytes
                    + child.layout.total_bytes
                    + transport_metadata(next_outputs).unwrap();
                assert_eq!(
                    proposal.isolated_scratch_bytes(
                        old_owners,
                        render,
                        &child.contracts.as_ref().unwrap().inputs,
                        &installed,
                    ),
                    Some(migrated)
                );
                assert!(proposal.matches_reconfigured_outputs(&installed, next_outputs));
                assert_eq!(
                    proposal.retains_output_route("clap.audio-output.11"),
                    after.iter().any(|(id, _)| *id == 11)
                );
                assert!(!proposal.retains_output_route("clap.audio-output.12"));
            }
        }
    }

    #[test]
    fn mapping_preflights_grant_context_extent_directory_and_backing() {
        let directory = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let mut req = request(4, false);
        req.mapping_grant_bytes -= 1;
        assert!(StagedNativePortMapping::create_parent(req, directory.path()).is_err());
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
        req.mapping_grant_bytes += 1;
        let parent = StagedNativePortMapping::create_parent(req, directory.path()).unwrap();
        assert!(
            StagedNativePortMapping::open_child(req, parent.path().unwrap(), other.path()).is_err()
        );
        let wrong = tempfile::NamedTempFile::new_in(directory.path()).unwrap();
        wrong.as_file().set_len(parent.shared.len() as u64 - 1).unwrap();
        assert!(StagedNativePortMapping::open_child(req, wrong.path(), directory.path()).is_err());
        wrong.as_file().set_len(parent.shared.len() as u64).unwrap();
        assert!(StagedNativePortMapping::open_child(req, wrong.path(), directory.path()).is_err());
        let render = crate::AudioRenderContract {
            sample_rate: 48_000,
            channel_layout: req.channel_layout,
            max_block_frames: req.basis.max_block_frames(),
            processing_mode: crate::AudioProcessingMode::Offline,
            processor_session_scratch_budget_bytes: 0,
            public_output_lookahead_budget_frames: 0,
            compensation_delay_scratch_budget_bytes: 0,
        };
        let installed = geometry(req).unwrap();

        // A mono graph can feed a stereo input, but cannot replace this live stereo graph.
        req.channel_layout = AudioChannelLayout::Mono;
        assert!(geometry(req).is_ok());
        assert!(!matches_installed_transport(
            req, render, 0, installed, None
        ));

        req.channel_layout = AudioChannelLayout::Surround71;
        assert!(geometry(req).is_ok());
        assert!(!matches_installed_transport(
            req, render, 0, installed, None
        ));

        req.channel_layout = AudioChannelLayout::Surround51Back;
        assert!(geometry(req).is_err());
    }

    #[test]
    fn mapping_control_is_bounded_correlated_and_uses_its_named_decoder() {
        use super::super::{
            native_worker_command::{self, NativeCommand},
            protocol::{CommandKind, WorkerCommand},
        };
        let req = request(4, false);
        let parent = role_reservation(req).unwrap();
        let mut bytes = Vec::new();
        wire::write_request(&mut bytes, req, "original/new", parent).unwrap();
        let decoded = wire::read_request(&mut bytes.as_slice()).unwrap();
        assert_eq!(decoded.request, req);
        assert_eq!(decoded.parent_bytes, parent);
        assert_eq!(decoded.path, "original/new");
        let mut command = Vec::new();
        WorkerCommand {
            transport_activity: None,
            kind: CommandKind::StageNativeAudioPortMapping,
            start_sample: 0,
            frames: 0,
            event_count: 0,
            note_count: 0,
        }
        .write_to(&mut command)
        .unwrap();
        command.extend_from_slice(&bytes);
        let NativeCommand::StageNativeAudioPortMapping(owned) =
            native_worker_command::decode(&mut command.as_slice(), 0).unwrap()
        else {
            panic!("mapping payload must never enter a Plain command");
        };
        assert_eq!(owned.request, req);
        for end in 0..bytes.len() {
            assert!(wire::read_request(&mut &bytes[..end]).is_err());
        }
        for extent in [0u32, u32::MAX] {
            let mut invalid = bytes.clone();
            invalid[12..16].copy_from_slice(&extent.to_le_bytes());
            assert!(wire::read_request(&mut invalid.as_slice()).is_err());
        }
        assert!(wire::write_request(&mut Vec::new(), req, &"x".repeat(4097), parent).is_err());
        assert!(wire::write_request(&mut Vec::new(), req, "a\0b", parent).is_err());
        let receipt = NativeAudioPortMappingReceipt {
            request: req,
            shared_bytes: geometry(req).unwrap().total_bytes,
            parent_owner_bytes: parent,
            child_owner_bytes: parent,
        };
        bytes.clear();
        wire::write_reply(&mut bytes, NativeAudioPortMappingOutcome::Staged(receipt)).unwrap();
        assert_eq!(
            wire::read_reply(&mut bytes.as_slice(), req, parent).unwrap(),
            NativeAudioPortMappingOutcome::Staged(receipt)
        );
        let mut stale = req;
        stale.parameter_lane_count = 1;
        assert!(wire::read_reply(&mut bytes.as_slice(), stale, parent).is_err());
        assert!(wire::read_reply(&mut bytes.as_slice(), req, parent - 1).is_err());
        let mut bad = receipt;
        bad.child_owner_bytes += 1;
        assert!(
            wire::write_reply(&mut Vec::new(), NativeAudioPortMappingOutcome::Staged(bad)).is_err()
        );
    }
}
