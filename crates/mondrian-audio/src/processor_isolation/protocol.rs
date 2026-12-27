#[cfg(test)]
use crate::processor_isolation::protocol::TEST_VERSION_BYTES as V;
use crate::{
    AudioNoteEndEvent, AudioNoteEvent, AudioNoteInputPayload, AudioProcessingMode,
    AudioProcessorAuxiliaryInputBusContract, AudioProcessorAuxiliaryInputContract,
    AudioProcessorExecutionContract, AudioProcessorHostError, AudioProcessorNoteInputContract,
    AudioProcessorTail, AUDIO_NOTE_ENDS_PER_BLOCK, AUDIO_NOTE_EVENTS_PER_BLOCK,
};

use bytemuck::{Pod, Zeroable};
use mondrian_core::{AudioChannelLayout, ParameterId};
use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};

pub(super) const PROTOCOL_VERSION: u32 = 60;
const MAX_AUXILIARY_OUTPUT_BUSES: usize = 31;
const MAX_AUXILIARY_OUTPUT_CHANNELS: usize =
    MAX_AUXILIARY_OUTPUT_BUSES * mondrian_core::audio_layout::MAX_AUDIO_CHANNELS as usize;
// Wire oracles independently pin magic/tags/extents and field order. Only the
// current version word follows its authority, without calling an encoder.
#[cfg(test)]
pub(super) const TEST_VERSION_BYTES: [u8; 4] = PROTOCOL_VERSION.to_le_bytes();

// Version rejection is common to every outer carrier. Keep its test corpus
// complete as the protocol advances; exact current wire bytes remain separate
// independent oracles in the carrier tests.
#[cfg(test)]
pub(super) fn unsupported_protocol_versions() -> impl Iterator<Item = u32> {
    (0..PROTOCOL_VERSION).chain([PROTOCOL_VERSION + 1, u32::MAX])
}
pub(super) const MAX_CONTROL_FRAME_BYTES: usize = 1024 * 1024;
pub(super) const MAX_PREPARATION_PAYLOAD_BYTES: usize = MAX_CONTROL_FRAME_BYTES / 2;

mod startup;
pub(super) use startup::{read_prepare_frame, EncodedPrepare};
pub(super) const MAX_WORKER_DETAIL_BYTES: usize = 4096;
const COMMAND_MAGIC: u32 = u32::from_le_bytes(*b"MAPC");
const RESPONSE_MAGIC: u32 = u32::from_le_bytes(*b"MAPR");

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub(super) enum TailWire {
    None,
    Finite(u64),
    Infinite,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct ExecutionContractWire {
    pub algorithmic_latency_frames: u64,
    pub tail: TailWire,
    pub requires_state_entry: bool,
    pub realtime_capable: bool,
    pub offline_capable: bool,
    pub plugin_session_scratch_bytes: u64,
}

impl ExecutionContractWire {
    pub(super) fn capture(
        contract: AudioProcessorExecutionContract,
    ) -> Result<Self, AudioProcessorHostError> {
        Ok(Self {
            algorithmic_latency_frames: u64::try_from(contract.algorithmic_latency_frames())
                .map_err(|_| invalid_contract("processor latency is not protocol-representable"))?,
            tail: match contract.tail() {
                AudioProcessorTail::None => TailWire::None,
                AudioProcessorTail::Finite(frames) => {
                    TailWire::Finite(u64::try_from(frames).map_err(|_| {
                        invalid_contract("processor tail is not protocol-representable")
                    })?)
                }
                AudioProcessorTail::Infinite => TailWire::Infinite,
            },
            requires_state_entry: contract.requires_state_entry(),
            realtime_capable: contract.realtime_capable(),
            offline_capable: contract.offline_capable(),
            plugin_session_scratch_bytes: u64::try_from(contract.session_scratch_bytes())
                .map_err(|_| invalid_contract("processor scratch is not protocol-representable"))?,
        })
    }

    pub(super) fn realize(
        self,
    ) -> Result<AudioProcessorExecutionContract, AudioProcessorHostError> {
        let tail = match self.tail {
            TailWire::None => AudioProcessorTail::None,
            TailWire::Finite(frames) => AudioProcessorTail::Finite(
                usize::try_from(frames)
                    .map_err(|_| invalid_contract("Worker tail exceeds host address space"))?,
            ),
            TailWire::Infinite => AudioProcessorTail::Infinite,
        };
        AudioProcessorExecutionContract::new(
            usize::try_from(self.algorithmic_latency_frames)
                .map_err(|_| invalid_contract("Worker latency exceeds host address space"))?,
            tail,
            self.requires_state_entry,
            self.realtime_capable,
            self.offline_capable,
            usize::try_from(self.plugin_session_scratch_bytes)
                .map_err(|_| invalid_contract("Worker scratch exceeds host address space"))?,
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct AuxiliaryBusWire {
    pub bus_key: String,
    pub channel_layout: AudioChannelLayout,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct PrepareWire {
    pub schema_version: u32,
    pub native_lane: super::native_worker_lane_wire::NativeWorkerLaneWire,
    pub nonce: String,
    pub payload_bytes: u64,
    #[serde(deserialize_with = "required_optional")]
    pub prepared_musical_timeline: Option<mondrian_core::PreparedMusicalTimeline>,
    pub execution_contract: ExecutionContractWire,
    pub auxiliary_buses: Vec<AuxiliaryBusWire>,
    pub auxiliary_outputs: Vec<AuxiliaryBusWire>,
    pub note_input_contract: AudioProcessorNoteInputContract,
    pub generated_note_capacity: u32,
    pub parameter_ids: Vec<ParameterId>,
    pub parameter_event_capacity: u64,
    pub sample_rate: u32,
    pub channel_layout: AudioChannelLayout,
    pub max_block_frames: u64,
    pub realtime: bool,
    pub shared_path: String,
    pub shared_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct ReadyWire {
    pub schema_version: u32,
    pub result: ReadyResultWire,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum ReadyResultWire {
    Ready {
        #[serde(deserialize_with = "required_optional")]
        prepared_musical_timeline: Option<Box<mondrian_core::PreparedMusicalTimeline>>,
        execution_contract: ExecutionContractWire,
        auxiliary_buses: Vec<AuxiliaryBusWire>,
        auxiliary_outputs: Vec<AuxiliaryBusWire>,
        note_input_contract: AudioProcessorNoteInputContract,
        input_names: Vec<crate::AudioProcessorPortName>,
    },
    Rejected {
        detail: String,
    },
}

// A nullable value is required on the wire. Plain serde Option would silently
// accept a missing field, losing the prepared author clock.
fn required_optional<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    Option::deserialize(deserializer)
}

pub(super) fn auxiliary_to_wire(
    contract: &AudioProcessorAuxiliaryInputContract,
) -> Vec<AuxiliaryBusWire> {
    contract
        .buses
        .iter()
        .map(|bus| AuxiliaryBusWire {
            bus_key: bus.bus_key.clone(),
            channel_layout: bus.channel_layout,
        })
        .collect()
}

pub(super) fn auxiliary_from_wire(
    buses: Vec<AuxiliaryBusWire>,
) -> AudioProcessorAuxiliaryInputContract {
    AudioProcessorAuxiliaryInputContract {
        buses: buses
            .into_iter()
            .map(|bus| AudioProcessorAuxiliaryInputBusContract {
                bus_key: bus.bus_key,
                channel_layout: bus.channel_layout,
            })
            .collect(),
    }
}

pub(super) fn outputs_to_wire(
    contract: &crate::AudioProcessorAuxiliaryOutputContract,
) -> Vec<AuxiliaryBusWire> {
    contract
        .buses
        .iter()
        .map(|bus| AuxiliaryBusWire {
            bus_key: bus.bus_key.clone(),
            channel_layout: bus.channel_layout,
        })
        .collect()
}

pub(super) fn outputs_from_wire(
    buses: Vec<AuxiliaryBusWire>,
) -> crate::AudioProcessorAuxiliaryOutputContract {
    crate::AudioProcessorAuxiliaryOutputContract {
        buses: buses
            .into_iter()
            .map(|bus| crate::AudioProcessorAuxiliaryOutputBusContract {
                bus_key: bus.bus_key,
                channel_layout: bus.channel_layout,
            })
            .collect(),
    }
}

pub(super) const fn mode_is_realtime(mode: AudioProcessingMode) -> bool {
    matches!(mode, AudioProcessingMode::Realtime)
}

pub(super) fn write_json_frame<T: Serialize>(writer: &mut impl Write, value: &T) -> io::Result<()> {
    let body = serde_json::to_vec(value)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if body.len() > MAX_CONTROL_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "audio Worker control frame exceeds the protocol bound",
        ));
    }
    let length = u32::try_from(body.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "control frame is too large"))?;
    writer.write_all(&length.to_le_bytes())?;
    writer.write_all(&body)?;
    writer.flush()
}

pub(super) fn read_json_frame<T: for<'de> Deserialize<'de>>(
    reader: &mut impl Read,
) -> io::Result<T> {
    let mut length = [0_u8; 4];
    reader.read_exact(&mut length)?;
    let length = usize::try_from(u32::from_le_bytes(length))
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid control frame length"))?;
    if length > MAX_CONTROL_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "audio Worker control frame exceeds the protocol bound",
        ));
    }
    let mut body = vec![0_u8; length];
    reader.read_exact(&mut body)?;
    serde_json::from_slice(&body).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CommandKind {
    EnterState,
    Process,
    ProcessAt {
        execution_start_sample: i64,
    },
    ProcessLoop {
        execution_start_sample: i64,
        loop_samples: [i64; 2],
    },
    Shutdown,
    PollPending,
    ServiceConfiguration,
    StageNativeAudioPortBuffers,
    StageClapNoteInputs,
    StageNativeAudioPortMapping,
    PollConfigurationCohort,
    StageConfigurationSeed,
    CommitConfigurationSeed,
    PollNativeObservations,
    BindNativeObject,
    EditorOpen,
    EditorClose,
    PrepareAuthorStateEntry,
    QueryParameter,
    QueryPortNames,
    EditorOpenWithStaticParameters,
    BeginEditorOpen,
    BeginEditorOpenWithStaticParameters,
    PollEditorOpen,
}

impl CommandKind {
    pub(super) const fn is_process(self) -> bool {
        matches!(
            self,
            Self::Process | Self::ProcessAt { .. } | Self::ProcessLoop { .. }
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct WorkerCommand {
    pub transport_activity: Option<mondrian_core::TimelineTransportActivity>,
    pub kind: CommandKind,
    pub start_sample: i64,
    pub frames: u32,
    pub event_count: u32,
    pub note_count: u32,
}

impl WorkerCommand {
    pub(super) const WIRE_BYTES: usize = 32;
    pub(super) const MAX_HEADER_BYTES: usize = Self::WIRE_BYTES + 3 * std::mem::size_of::<i64>();

    pub(super) const fn execution_start_sample(self) -> i64 {
        match self.kind {
            CommandKind::ProcessAt { execution_start_sample }
            | CommandKind::ProcessLoop { execution_start_sample, .. } => execution_start_sample,
            _ => self.start_sample,
        }
    }

    pub(super) fn write_to(self, writer: &mut impl Write) -> io::Result<()> {
        validate_note_count(self.kind, self.note_count)?;
        if !self.kind.is_process() && self.transport_activity.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "transport activity belongs only to a signal Process command",
            ));
        }
        let kind = match self.kind {
            CommandKind::EnterState => 1_u32,
            // Distinct v20 Process tags retain the same bounded 32-byte frame,
            // Note count and shared PCM/event offsets. They all dispatch through
            // the original Process path, never a second execution mechanism.
            CommandKind::Process => match self.transport_activity {
                None => 2,
                Some(mondrian_core::TimelineTransportActivity::Stopped) => 17,
                Some(mondrian_core::TimelineTransportActivity::Playing) => 18,
            },
            CommandKind::ProcessAt { .. } => match self.transport_activity {
                None => 26,
                Some(mondrian_core::TimelineTransportActivity::Stopped) => 27,
                Some(mondrian_core::TimelineTransportActivity::Playing) => 28,
            },
            CommandKind::ProcessLoop { .. } => match self.transport_activity {
                None => 29,
                Some(mondrian_core::TimelineTransportActivity::Stopped) => 30,
                Some(mondrian_core::TimelineTransportActivity::Playing) => 31,
            },
            CommandKind::Shutdown => 3,
            CommandKind::PollPending => 4,
            // Tag 5 was the dense all-constant body and must not decode as Option lanes.
            CommandKind::ServiceConfiguration => 14,
            CommandKind::StageNativeAudioPortBuffers => 19,
            CommandKind::StageClapNoteInputs => 25,
            CommandKind::StageNativeAudioPortMapping => 20,
            CommandKind::PollConfigurationCohort => 6,
            CommandKind::StageConfigurationSeed => 7,
            CommandKind::CommitConfigurationSeed => 8,
            CommandKind::PollNativeObservations => 9,
            CommandKind::BindNativeObject => 10,
            CommandKind::EditorOpen => 11,
            CommandKind::EditorClose => 12,
            CommandKind::PrepareAuthorStateEntry => 13,
            CommandKind::QueryParameter => 15,
            CommandKind::EditorOpenWithStaticParameters => 16,
            CommandKind::QueryPortNames => 21,
            CommandKind::BeginEditorOpen => 22,
            CommandKind::BeginEditorOpenWithStaticParameters => 24,
            CommandKind::PollEditorOpen => 23,
        };
        let mut bytes = [0_u8; Self::MAX_HEADER_BYTES];
        bytes[0..4].copy_from_slice(&COMMAND_MAGIC.to_le_bytes());
        bytes[4..8].copy_from_slice(&PROTOCOL_VERSION.to_le_bytes());
        bytes[8..12].copy_from_slice(&kind.to_le_bytes());
        bytes[12..16].copy_from_slice(&self.frames.to_le_bytes());
        bytes[16..24].copy_from_slice(&self.start_sample.to_le_bytes());
        bytes[24..28].copy_from_slice(&self.event_count.to_le_bytes());
        bytes[28..32].copy_from_slice(&self.note_count.to_le_bytes());
        let len = match self.kind {
            CommandKind::ProcessAt { execution_start_sample } => {
                bytes[32..40].copy_from_slice(&execution_start_sample.to_le_bytes());
                40
            }
            CommandKind::ProcessLoop { execution_start_sample, loop_samples } => {
                bytes[32..40].copy_from_slice(&execution_start_sample.to_le_bytes());
                bytes[40..48].copy_from_slice(&loop_samples[0].to_le_bytes());
                bytes[48..56].copy_from_slice(&loop_samples[1].to_le_bytes());
                56
            }
            _ => Self::WIRE_BYTES,
        };
        writer.write_all(&bytes[..len])?;
        writer.flush()
    }

    pub(super) fn read_from(reader: &mut impl Read) -> io::Result<Self> {
        let mut bytes = [0_u8; Self::WIRE_BYTES];
        reader.read_exact(&mut bytes)?;
        if u32::from_le_bytes(bytes[0..4].try_into().map_err(invalid_slice)?) != COMMAND_MAGIC
            || u32::from_le_bytes(bytes[4..8].try_into().map_err(invalid_slice)?)
                != PROTOCOL_VERSION
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid audio Worker command header",
            ));
        }
        let tag = u32::from_le_bytes(bytes[8..12].try_into().map_err(invalid_slice)?);
        let kind = match tag {
            1 => CommandKind::EnterState,
            2 | 17 | 18 => CommandKind::Process,
            26..=28 => {
                let mut sample = [0; 8];
                reader.read_exact(&mut sample)?;
                CommandKind::ProcessAt { execution_start_sample: i64::from_le_bytes(sample) }
            }
            29..=31 => {
                let mut samples = [0; 24];
                reader.read_exact(&mut samples)?;
                CommandKind::ProcessLoop {
                    execution_start_sample: i64::from_le_bytes(
                        samples[..8].try_into().map_err(invalid_slice)?,
                    ),
                    loop_samples: [
                        i64::from_le_bytes(samples[8..16].try_into().map_err(invalid_slice)?),
                        i64::from_le_bytes(samples[16..24].try_into().map_err(invalid_slice)?),
                    ],
                }
            }
            3 => CommandKind::Shutdown,
            4 => CommandKind::PollPending,
            14 => CommandKind::ServiceConfiguration,
            19 => CommandKind::StageNativeAudioPortBuffers,
            25 => CommandKind::StageClapNoteInputs,
            20 => CommandKind::StageNativeAudioPortMapping,
            6 => CommandKind::PollConfigurationCohort,
            7 => CommandKind::StageConfigurationSeed,
            8 => CommandKind::CommitConfigurationSeed,
            9 => CommandKind::PollNativeObservations,
            10 => CommandKind::BindNativeObject,
            11 => CommandKind::EditorOpen,
            12 => CommandKind::EditorClose,
            13 => CommandKind::PrepareAuthorStateEntry,
            15 => CommandKind::QueryParameter,
            16 => CommandKind::EditorOpenWithStaticParameters,
            21 => CommandKind::QueryPortNames,
            22 => CommandKind::BeginEditorOpen,
            24 => CommandKind::BeginEditorOpenWithStaticParameters,
            23 => CommandKind::PollEditorOpen,
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unknown audio Worker command",
                ));
            }
        };
        let command = Self {
            transport_activity: match tag {
                17 | 27 | 30 => Some(mondrian_core::TimelineTransportActivity::Stopped),
                18 | 28 | 31 => Some(mondrian_core::TimelineTransportActivity::Playing),
                _ => None,
            },
            kind,
            frames: u32::from_le_bytes(bytes[12..16].try_into().map_err(invalid_slice)?),
            start_sample: i64::from_le_bytes(bytes[16..24].try_into().map_err(invalid_slice)?),
            event_count: u32::from_le_bytes(bytes[24..28].try_into().map_err(invalid_slice)?),
            note_count: u32::from_le_bytes(bytes[28..32].try_into().map_err(invalid_slice)?),
        };
        validate_note_count(command.kind, command.note_count)?;
        if matches!(
            command.kind,
            CommandKind::PollPending
                | CommandKind::ServiceConfiguration
                | CommandKind::StageClapNoteInputs
                | CommandKind::StageNativeAudioPortBuffers
                | CommandKind::StageNativeAudioPortMapping
                | CommandKind::PollConfigurationCohort
                | CommandKind::PollNativeObservations
                | CommandKind::BindNativeObject
                | CommandKind::EditorOpen
                | CommandKind::EditorOpenWithStaticParameters
                | CommandKind::BeginEditorOpen
                | CommandKind::BeginEditorOpenWithStaticParameters
                | CommandKind::PollEditorOpen
                | CommandKind::EditorClose
                | CommandKind::PrepareAuthorStateEntry
                | CommandKind::QueryParameter
                | CommandKind::QueryPortNames
        ) && (command.start_sample != 0 || command.frames != 0 || command.event_count != 0)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "pending query has no sample/block payload",
            ));
        }
        Ok(command)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum WorkerResponse {
    Completed,
    CompletedWithPending(crate::NativeObservedRequest),
    NotesCompleted {
        note_end_count: u32,
        pending: Option<crate::NativeObservedRequest>,
    },
    TailChanged {
        tail: AudioProcessorTail,
        note_end_count: Option<u32>,
        pending: Option<crate::NativeObservedRequest>,
    },
    DeferredForConfiguration(crate::NativeObservedRequest),
    Failed(String),
}

impl WorkerResponse {
    pub(super) fn write_to(self, writer: &mut impl Write) -> io::Result<()> {
        // A note-capable layout replies on every block, including zero Note
        // Ends. Submit each fixed reply in one write_all, keeping variable
        // failure text out of the processing buffer.
        const HEADER: usize = 16;
        let mut frame = [0_u8; HEADER + 24];
        let (header, bytes) = frame.split_at_mut(HEADER);
        let (status, inline_len) = match &self {
            Self::Completed => (0_u32, 0),
            Self::Failed(_) => (1, 0),
            Self::CompletedWithPending(request) | Self::DeferredForConfiguration(request) => {
                bytes[..16].copy_from_slice(
                    &super::native_configuration_wire::encode_observed_request(Some(*request))?,
                );
                (
                    if matches!(self, Self::DeferredForConfiguration(_)) {
                        3
                    } else {
                        2
                    },
                    16,
                )
            }
            Self::NotesCompleted { note_end_count, pending } => {
                if (*note_end_count as usize) > AUDIO_NOTE_ENDS_PER_BLOCK {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "Note End count exceeds protocol bound",
                    ));
                }
                bytes[..4].copy_from_slice(&note_end_count.to_le_bytes());
                bytes[4..20].copy_from_slice(
                    &super::native_configuration_wire::encode_observed_request(*pending)?,
                );
                (4, 20)
            }
            Self::TailChanged { tail, note_end_count, pending } => {
                let note_count = note_end_count.unwrap_or(u32::MAX);
                if note_end_count.is_some_and(|count| count as usize > AUDIO_NOTE_ENDS_PER_BLOCK) {
                    return Err(invalid_tail_completion());
                }
                let raw: u32 = match tail {
                    AudioProcessorTail::None => 0,
                    AudioProcessorTail::Infinite => i32::MAX as u32,
                    AudioProcessorTail::Finite(n) if (1..i32::MAX as usize).contains(n) => {
                        *n as u32
                    }
                    AudioProcessorTail::Finite(_) => return Err(invalid_tail_completion()),
                };
                bytes[..4].copy_from_slice(&note_count.to_le_bytes());
                bytes[4..8].copy_from_slice(&raw.to_le_bytes());
                bytes[8..].copy_from_slice(
                    &super::native_configuration_wire::encode_observed_request(*pending)?,
                );
                (5, 24)
            }
        };
        let detail = match self {
            Self::Failed(detail) => Some(bounded_detail(detail)),
            _ => None,
        };
        let length = detail.as_ref().map_or(inline_len, String::len);
        let response_len = u32::try_from(length)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "Worker detail too large"))?;
        header[0..4].copy_from_slice(&RESPONSE_MAGIC.to_le_bytes());
        header[4..8].copy_from_slice(&PROTOCOL_VERSION.to_le_bytes());
        header[8..12].copy_from_slice(&status.to_le_bytes());
        header[12..16].copy_from_slice(&response_len.to_le_bytes());
        writer.write_all(&frame[..HEADER + inline_len])?;
        if let Some(detail) = detail {
            writer.write_all(detail.as_bytes())?;
        }
        writer.flush()
    }

    pub(super) fn read_from(reader: &mut impl Read) -> io::Result<Self> {
        let mut header = [0_u8; 16];
        reader.read_exact(&mut header)?;
        if u32::from_le_bytes(header[0..4].try_into().map_err(invalid_slice)?) != RESPONSE_MAGIC
            || u32::from_le_bytes(header[4..8].try_into().map_err(invalid_slice)?)
                != PROTOCOL_VERSION
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid audio Worker response header",
            ));
        }
        let status = u32::from_le_bytes(header[8..12].try_into().map_err(invalid_slice)?);
        let detail_len = usize::try_from(u32::from_le_bytes(
            header[12..16].try_into().map_err(invalid_slice)?,
        ))
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid Worker detail length"))?;
        if detail_len > MAX_WORKER_DETAIL_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "audio Worker detail exceeds the protocol bound",
            ));
        }
        if status == 4 {
            if detail_len != 20 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid Note response extent",
                ));
            }
            let mut count = [0_u8; 4];
            reader.read_exact(&mut count)?;
            let count = u32::from_le_bytes(count);
            if (count as usize) > AUDIO_NOTE_ENDS_PER_BLOCK {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Note End count exceeds protocol bound",
                ));
            }
            let pending = super::native_configuration_wire::read_observed_request(reader)?;
            return Ok(Self::NotesCompleted { note_end_count: count, pending });
        }
        if status == 5 {
            if detail_len != 24 {
                return Err(invalid_tail_completion());
            }
            let mut prefix = [0_u8; 8];
            reader.read_exact(&mut prefix)?;
            let note_end_count =
                match u32::from_le_bytes(prefix[..4].try_into().map_err(invalid_slice)?) {
                    u32::MAX => None,
                    count if count as usize <= AUDIO_NOTE_ENDS_PER_BLOCK => Some(count),
                    _ => return Err(invalid_tail_completion()),
                };
            let tail = match u32::from_le_bytes(prefix[4..].try_into().map_err(invalid_slice)?) {
                0 => AudioProcessorTail::None,
                n if n < i32::MAX as u32 => AudioProcessorTail::Finite(n as usize),
                n if n == i32::MAX as u32 => AudioProcessorTail::Infinite,
                _ => return Err(invalid_tail_completion()),
            };
            let pending = super::native_configuration_wire::read_observed_request(reader)?;
            return Ok(Self::TailChanged { tail, note_end_count, pending });
        }
        if status == 2 || status == 3 {
            if detail_len != 16 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid pending response extent",
                ));
            }
            let request = super::native_configuration_wire::read_observed_request(reader)?
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        "pending response has no request",
                    )
                })?;
            return Ok(if status == 3 {
                Self::DeferredForConfiguration(request)
            } else {
                Self::CompletedWithPending(request)
            });
        }
        let mut detail = vec![0_u8; detail_len];
        reader.read_exact(&mut detail)?;
        let detail = String::from_utf8(detail)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        match status {
            0 if detail.is_empty() => Ok(Self::Completed),
            1 => Ok(Self::Failed(detail)),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid audio Worker response status",
            )),
        }
    }
}

fn invalid_tail_completion() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid audio Worker tail completion",
    )
}

fn bounded_detail(mut detail: String) -> String {
    if detail.len() <= MAX_WORKER_DETAIL_BYTES {
        return detail;
    }
    let mut boundary = MAX_WORKER_DETAIL_BYTES;
    while !detail.is_char_boundary(boundary) {
        boundary -= 1;
    }
    detail.truncate(boundary);
    detail
}

fn invalid_slice(_: std::array::TryFromSliceError) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid fixed protocol field")
}

fn validate_note_count(kind: CommandKind, count: u32) -> io::Result<()> {
    if (count as usize) > AUDIO_NOTE_EVENTS_PER_BLOCK || (!kind.is_process() && count != 0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid Note command count",
        ));
    }
    Ok(())
}

fn invalid_contract(detail: &str) -> AudioProcessorHostError {
    AudioProcessorHostError::InvalidContract(detail.to_owned())
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub(super) struct SharedParameterEvent {
    pub lane: u32,
    pub sample_offset: u32,
    pub value: f64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub(super) struct SharedNoteEvent {
    pub sample_offset: u32,
    pub native_id: i32,
    pub port_index: i16,
    pub channel: u8,
    pub key: u8,
    pub kind: u8,
    pub ump_group: u8,
    pub modulation_lane: u16,
    pub value: f64,
    pub onset_semitones: f64,
}

impl SharedNoteEvent {
    pub(super) fn capture_event(
        event: crate::AudioProcessorEvent,
        frames: usize,
        ports: usize,
    ) -> Result<Self, AudioProcessorHostError> {
        use crate::AudioProcessorEvent;
        if !event.valid(frames, ports) {
            return Err(invalid_contract("invalid processor performance event"));
        }
        match event {
            AudioProcessorEvent::Note(note) => Self::capture(note, frames, ports),
            AudioProcessorEvent::Channel(event) => {
                let (kind, key, value) = super::channel_event_wire::encode(event.payload)?;
                Ok(Self {
                    sample_offset: event.sample_offset,
                    native_id: -1,
                    port_index: i16::try_from(event.port_index).map_err(|_| {
                        invalid_contract("channel input port is not protocol-representable")
                    })?,
                    channel: event.channel,
                    key,
                    kind,
                    ump_group: event.ump_group,
                    modulation_lane: 0,
                    value,
                    onset_semitones: 0.0,
                })
            }
        }
    }

    pub(super) fn capture(
        event: AudioNoteEvent,
        frames: usize,
        ports: usize,
    ) -> Result<Self, AudioProcessorHostError> {
        if !event.valid(frames, ports) {
            return Err(invalid_contract("invalid input Note event"));
        }
        let (kind, modulation_lane) = match event.payload {
            AudioNoteInputPayload::Off(_) => (0, 0),
            AudioNoteInputPayload::On(_) => (1, 0),
            AudioNoteInputPayload::Pressure(_) => (2, 0),
            AudioNoteInputPayload::Tuning(_) => (3, 0),
            AudioNoteInputPayload::ParameterModulation { lane, .. } => (4, lane),
            AudioNoteInputPayload::OnTuned { .. } => (5, 0),
            AudioNoteInputPayload::TuningFromOnset { .. } => (6, 0),
            AudioNoteInputPayload::Choke => (7, 0),
        };
        Ok(Self {
            sample_offset: event.sample_offset,
            native_id: event.native_note_id,
            port_index: i16::try_from(event.port_index)
                .map_err(|_| invalid_contract("Note input port is not protocol-representable"))?,
            channel: event.channel,
            key: event.key,
            kind,
            ump_group: event.ump_group,
            modulation_lane,
            value: event.payload.value(),
            onset_semitones: event.payload.onset_semitones(),
        })
    }

    #[cfg(test)]
    pub(super) fn realize(
        self,
        frames: usize,
        ports: usize,
    ) -> Result<AudioNoteEvent, AudioProcessorHostError> {
        let event = self.decode()?;
        if !event.valid(frames, ports) {
            return Err(invalid_contract("invalid input Note event"));
        }
        Ok(event)
    }

    pub(super) fn realize_event(
        self,
        frames: usize,
        ports: usize,
    ) -> Result<crate::AudioProcessorEvent, AudioProcessorHostError> {
        let event = self.decode_event()?;
        if !event.valid(frames, ports) {
            return Err(invalid_contract("invalid processor performance event"));
        }
        Ok(event)
    }

    pub(super) fn decode_event(
        self,
    ) -> Result<crate::AudioProcessorEvent, AudioProcessorHostError> {
        if self.kind < 8 {
            return self.decode().map(crate::AudioProcessorEvent::Note);
        }
        if self.native_id != -1 || self.modulation_lane != 0 || self.onset_semitones != 0.0 {
            return Err(invalid_contract("channel input carries Note-only fields"));
        }
        Ok(crate::AudioProcessorEvent::Channel(
            crate::AudioChannelEvent {
                sample_offset: self.sample_offset,
                port_index: u16::try_from(self.port_index)
                    .map_err(|_| invalid_contract("invalid channel input port"))?,
                channel: self.channel,
                ump_group: self.ump_group,
                payload: super::channel_event_wire::decode(self.kind, self.key, self.value)?,
            },
        ))
    }

    /// Decode the wire representation. Block-relative admission belongs to
    /// `realize` and must run before the event slice reaches a native adapter.
    pub(super) fn decode(self) -> Result<AudioNoteEvent, AudioProcessorHostError> {
        if self.kind != 4 && self.modulation_lane != 0 {
            return Err(invalid_contract(
                "non-modulation Note event carries a parameter lane",
            ));
        }
        if !matches!(self.kind, 5 | 6) && self.onset_semitones != 0.0 {
            return Err(invalid_contract("input Note carries an unused onset pitch"));
        }
        if self.kind == 7 && self.value != 0.0 {
            return Err(invalid_contract("Note Choke carries an unused value"));
        }
        Ok(AudioNoteEvent {
            sample_offset: self.sample_offset,
            native_note_id: self.native_id,
            port_index: u16::try_from(self.port_index)
                .map_err(|_| invalid_contract("invalid input Note port"))?,
            ump_group: self.ump_group,
            channel: self.channel,
            key: self.key,
            payload: match self.kind {
                0 => AudioNoteInputPayload::Off(self.value),
                1 => AudioNoteInputPayload::On(self.value),
                2 => AudioNoteInputPayload::Pressure(self.value),
                3 => AudioNoteInputPayload::Tuning(self.value),
                4 => AudioNoteInputPayload::ParameterModulation {
                    lane: self.modulation_lane,
                    amount: self.value,
                },
                5 => AudioNoteInputPayload::OnTuned {
                    velocity: self.value,
                    semitones: self.onset_semitones,
                },
                6 => AudioNoteInputPayload::TuningFromOnset {
                    semitones: self.value,
                    onset_semitones: self.onset_semitones,
                },
                7 => AudioNoteInputPayload::Choke,
                _ => return Err(invalid_contract("invalid input Note phase")),
            },
        })
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub(super) struct SharedNoteEnd {
    pub native_id: i32,
    pub port_index: i16,
    pub channel: i16,
    pub key: i16,
    pub reserved: u16,
    pub flags: u32,
}

impl SharedNoteEnd {
    pub(super) fn capture(
        event: AudioNoteEndEvent,
        ports: usize,
    ) -> Result<Self, AudioProcessorHostError> {
        if !event.valid(ports) {
            return Err(invalid_contract("invalid Note End address/flags"));
        }
        Ok(Self {
            native_id: event.native_note_id,
            port_index: event.port_index,
            channel: event.channel,
            key: event.key,
            reserved: 0,
            flags: event.flags,
        })
    }

    pub(super) fn realize(
        self,
        ports: usize,
    ) -> Result<AudioNoteEndEvent, AudioProcessorHostError> {
        let event = AudioNoteEndEvent {
            native_note_id: self.native_id,
            port_index: self.port_index,
            channel: self.channel,
            key: self.key,
            flags: self.flags,
        };
        if self.reserved != 0 || !event.valid(ports) {
            return Err(invalid_contract(
                "invalid copied Note End address/flags/reserved field",
            ));
        }
        Ok(event)
    }
}

pub(super) fn auxiliary_input_samples(
    inputs: &AudioProcessorAuxiliaryInputContract,
    frames: usize,
) -> Result<usize, AudioProcessorHostError> {
    inputs.buses.iter().try_fold(0_usize, |samples, bus| {
        frames
            .checked_mul(bus.channel_layout.channel_count())
            .and_then(|bus_samples| samples.checked_add(bus_samples))
            .ok_or_else(|| invalid_contract("isolated auxiliary-bus capacity overflowed"))
    })
}

pub(super) fn validate_auxiliary_outputs(
    outputs: &crate::AudioProcessorAuxiliaryOutputContract,
) -> Result<(), AudioProcessorHostError> {
    if outputs.buses.len() > MAX_AUXILIARY_OUTPUT_BUSES {
        return Err(invalid_contract(
            "isolated output contract exceeds 31 auxiliary ports",
        ));
    }
    outputs.validate_keys()
}

pub(super) fn auxiliary_output_ranges(
    outputs: &crate::AudioProcessorAuxiliaryOutputContract,
    frames: usize,
) -> impl Iterator<
    Item = (
        &crate::AudioProcessorAuxiliaryOutputBusContract,
        std::ops::Range<usize>,
    ),
> {
    // Both owners check the full frames * total channels extent before exposing these views.
    outputs.buses.iter().scan(0, move |offset, bus| {
        let start = *offset;
        *offset += frames * bus.channel_layout.channel_count();
        Some((bus, start..*offset))
    })
}

pub(super) fn auxiliary_output_samples(
    frames: usize,
    channels: usize,
) -> Result<usize, AudioProcessorHostError> {
    if channels > MAX_AUXILIARY_OUTPUT_CHANNELS {
        return Err(invalid_contract("invalid isolated output channel capacity"));
    }
    frames
        .checked_mul(channels)
        .ok_or_else(|| invalid_contract("isolated output sample extent overflowed"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SharedBlockLayout {
    pub main_offset: usize,
    pub main_samples: usize,
    pub auxiliary_offset: usize,
    pub auxiliary_samples: usize,
    pub auxiliary_outputs_offset: usize,
    pub auxiliary_outputs_samples: usize,
    pub events_offset: usize,
    pub event_capacity: usize,
    pub note_events_offset: usize,
    pub note_event_capacity: usize,
    pub note_ends_offset: usize,
    pub note_end_capacity: usize,
    pub generated_notes_offset: usize,
    pub generated_note_capacity: usize,
    pub total_bytes: usize,
}

impl SharedBlockLayout {
    /// Repack the PCM ranges without changing installed parameter and Note capacities.
    pub(super) fn with_replaced_auxiliary_pcm(
        self,
        render: crate::AudioRenderContract,
        auxiliary_samples: usize,
        auxiliary_output_channels: usize,
    ) -> Result<Self, AudioProcessorHostError> {
        self.with_replaced_ports(render, auxiliary_samples, auxiliary_output_channels, None)
    }

    pub(super) fn with_replaced_ports(
        self,
        render: crate::AudioRenderContract,
        auxiliary_samples: usize,
        auxiliary_output_channels: usize,
        notes: Option<crate::AudioNoteExecutionLimits>,
    ) -> Result<Self, AudioProcessorHostError> {
        let frames = render.max_block_frames;
        let channels = render.channel_layout.channel_count();
        if frames == 0 || frames.checked_mul(channels) != Some(self.main_samples) {
            return Err(invalid_contract("isolated main-bus geometry changed"));
        }
        Self::with_auxiliary_samples(frames, channels, auxiliary_samples, self.event_capacity)?
            .with_auxiliary_outputs(frames, auxiliary_output_channels)?
            .with_notes(
                notes.map_or(self.note_event_capacity, |limits| limits.input_events),
                notes.map_or(self.note_end_capacity, |limits| limits.output_ends),
            )?
            .with_generated_notes(self.generated_note_capacity)
    }

    #[cfg(test)]
    pub(super) fn new(
        max_block_frames: usize,
        channel_count: usize,
        auxiliary_inputs: &AudioProcessorAuxiliaryInputContract,
        parameter_lane_count: usize,
    ) -> Result<Self, AudioProcessorHostError> {
        Self::with_parameter_event_capacity(
            max_block_frames,
            channel_count,
            auxiliary_inputs,
            max_block_frames
                .checked_mul(parameter_lane_count)
                .ok_or_else(|| invalid_contract("isolated parameter-event capacity overflowed"))?,
        )
    }

    pub(super) fn with_parameter_event_capacity(
        max_block_frames: usize,
        channel_count: usize,
        auxiliary_inputs: &AudioProcessorAuxiliaryInputContract,
        parameter_event_capacity: usize,
    ) -> Result<Self, AudioProcessorHostError> {
        Self::with_auxiliary_samples(
            max_block_frames,
            channel_count,
            auxiliary_input_samples(auxiliary_inputs, max_block_frames)?,
            parameter_event_capacity,
        )
    }

    // Independent uniform-layout controls keep their former scalar inputs and
    // literal expected bytes. Production callers must supply the real contract.
    #[cfg(test)]
    pub(super) fn uniform(
        max_block_frames: usize,
        channel_count: usize,
        auxiliary_bus_count: usize,
        parameter_lane_count: usize,
    ) -> Result<Self, AudioProcessorHostError> {
        let auxiliary_samples = max_block_frames
            .checked_mul(channel_count)
            .and_then(|samples| samples.checked_mul(auxiliary_bus_count))
            .ok_or_else(|| invalid_contract("isolated auxiliary-bus capacity overflowed"))?;
        Self::with_auxiliary_samples(
            max_block_frames,
            channel_count,
            auxiliary_samples,
            max_block_frames
                .checked_mul(parameter_lane_count)
                .ok_or_else(|| invalid_contract("isolated parameter-event capacity overflowed"))?,
        )
    }

    pub(super) fn with_auxiliary_samples(
        max_block_frames: usize,
        channel_count: usize,
        auxiliary_samples: usize,
        event_capacity: usize,
    ) -> Result<Self, AudioProcessorHostError> {
        let main_samples = max_block_frames
            .checked_mul(channel_count)
            .ok_or_else(|| invalid_contract("isolated main-bus capacity overflowed"))?;
        let main_bytes = main_samples
            .checked_mul(size_of::<f32>())
            .ok_or_else(|| invalid_contract("isolated main-bus bytes overflowed"))?;
        let auxiliary_bytes = auxiliary_samples
            .checked_mul(size_of::<f32>())
            .ok_or_else(|| invalid_contract("isolated auxiliary-bus bytes overflowed"))?;
        let events_offset = align_up(
            main_bytes
                .checked_add(auxiliary_bytes)
                .ok_or_else(|| invalid_contract("isolated PCM bytes overflowed"))?,
            align_of::<SharedParameterEvent>(),
        )?;
        let event_bytes = event_capacity
            .checked_mul(size_of::<SharedParameterEvent>())
            .ok_or_else(|| invalid_contract("isolated parameter bytes overflowed"))?;
        let total_bytes = events_offset
            .checked_add(event_bytes)
            .ok_or_else(|| invalid_contract("isolated shared storage overflowed"))?;
        if total_bytes == 0 {
            return Err(invalid_contract("isolated shared storage cannot be empty"));
        }
        Ok(Self {
            main_offset: 0,
            main_samples,
            auxiliary_offset: main_bytes,
            auxiliary_samples,
            auxiliary_outputs_offset: events_offset,
            auxiliary_outputs_samples: 0,
            events_offset,
            event_capacity,
            note_events_offset: total_bytes,
            note_event_capacity: 0,
            note_ends_offset: total_bytes,
            generated_notes_offset: total_bytes,
            generated_note_capacity: 0,
            note_end_capacity: 0,
            total_bytes,
        })
    }

    pub(super) fn with_auxiliary_outputs(
        mut self,
        max_block_frames: usize,
        channels: usize,
    ) -> Result<Self, AudioProcessorHostError> {
        if self.auxiliary_outputs_samples != 0
            || self.note_event_capacity != 0
            || self.note_end_capacity != 0
        {
            return Err(invalid_contract(
                "invalid or repeated isolated output capacity",
            ));
        }
        let samples = auxiliary_output_samples(max_block_frames, channels)?;
        let bytes = samples
            .checked_mul(size_of::<f32>())
            .ok_or_else(|| invalid_contract("isolated output byte extent overflowed"))?;
        self.auxiliary_outputs_samples = samples;
        self.events_offset = align_up(
            self.auxiliary_outputs_offset
                .checked_add(bytes)
                .ok_or_else(|| invalid_contract("isolated output range overflowed"))?,
            align_of::<SharedParameterEvent>(),
        )?;
        self.total_bytes = self
            .events_offset
            .checked_add(
                self.event_capacity
                    .checked_mul(size_of::<SharedParameterEvent>())
                    .ok_or_else(|| invalid_contract("isolated parameter bytes overflowed"))?,
            )
            .ok_or_else(|| invalid_contract("isolated shared output storage overflowed"))?;
        self.note_events_offset = self.total_bytes;
        self.note_ends_offset = self.total_bytes;
        self.generated_notes_offset = self.total_bytes;
        Ok(self)
    }

    pub(super) fn with_notes(
        mut self,
        input_capacity: usize,
        end_capacity: usize,
    ) -> Result<Self, AudioProcessorHostError> {
        if input_capacity > AUDIO_NOTE_EVENTS_PER_BLOCK
            || end_capacity > AUDIO_NOTE_ENDS_PER_BLOCK
            || self.note_event_capacity != 0
            || self.note_end_capacity != 0
        {
            return Err(invalid_contract(
                "invalid or repeated isolated Note capacities",
            ));
        }
        if input_capacity == 0 && end_capacity == 0 {
            return Ok(self);
        }
        self.note_events_offset = align_up(self.total_bytes, align_of::<SharedNoteEvent>())?;
        let note_bytes = input_capacity
            .checked_mul(size_of::<SharedNoteEvent>())
            .ok_or_else(|| invalid_contract("isolated Note input extent overflowed"))?;
        self.note_ends_offset = align_up(
            self.note_events_offset
                .checked_add(note_bytes)
                .ok_or_else(|| invalid_contract("isolated Note input range overflowed"))?,
            align_of::<SharedNoteEnd>(),
        )?;
        let end_bytes = end_capacity
            .checked_mul(size_of::<SharedNoteEnd>())
            .ok_or_else(|| invalid_contract("isolated Note End extent overflowed"))?;
        self.total_bytes = self
            .note_ends_offset
            .checked_add(end_bytes)
            .ok_or_else(|| invalid_contract("isolated Note storage overflowed"))?;
        self.note_event_capacity = input_capacity;
        self.note_end_capacity = end_capacity;
        self.generated_notes_offset = self.total_bytes;
        Ok(self)
    }

    pub(super) fn with_generated_notes(
        mut self,
        capacity: usize,
    ) -> Result<Self, AudioProcessorHostError> {
        use super::generated_note_wire::{SharedGeneratedNote, HEADER_BYTES};
        if capacity > crate::AUDIO_GENERATED_NOTES_PER_BLOCK || self.generated_note_capacity != 0 {
            return Err(invalid_contract("invalid generated Note capacity"));
        }
        if capacity != 0 {
            self.generated_notes_offset = align_up(self.total_bytes, align_of::<u64>())?;
            self.total_bytes = self
                .generated_notes_offset
                .checked_add(HEADER_BYTES + capacity * size_of::<SharedGeneratedNote>())
                .ok_or_else(|| invalid_contract("generated Note storage overflowed"))?;
            self.generated_note_capacity = capacity;
        }
        Ok(self)
    }
}

fn align_up(value: usize, alignment: usize) -> Result<usize, AudioProcessorHostError> {
    let mask = alignment
        .checked_sub(1)
        .ok_or_else(|| invalid_contract("invalid shared-storage alignment"))?;
    value
        .checked_add(mask)
        .map(|value| value & !mask)
        .ok_or_else(|| invalid_contract("shared-storage alignment overflowed"))
}

#[cfg(test)]
mod response_write_qualification {
    use super::*;
    use std::io::Cursor;

    struct RecordedWriter {
        bytes: [u8; MAX_WORKER_DETAIL_BYTES + 16],
        length: usize,
        nonempty_writes: usize,
        flushes: usize,
        max_write: usize,
        interrupts: usize,
        write_error: Option<io::ErrorKind>,
        flush_error: Option<io::ErrorKind>,
    }

    impl RecordedWriter {
        fn new(max_write: usize) -> Self {
            Self {
                bytes: [0; MAX_WORKER_DETAIL_BYTES + 16],
                length: 0,
                nonempty_writes: 0,
                flushes: 0,
                max_write,
                interrupts: 0,
                write_error: None,
                flush_error: None,
            }
        }

        fn written(&self) -> &[u8] {
            &self.bytes[..self.length]
        }
    }

    impl Write for RecordedWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if bytes.is_empty() {
                return Ok(0);
            }
            self.nonempty_writes += 1;
            if self.interrupts > 0 {
                self.interrupts -= 1;
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
            if let Some(error) = self.write_error {
                return Err(io::Error::from(error));
            }
            let accepted = bytes.len().min(self.max_write);
            if accepted > self.bytes.len() - self.length {
                return Err(io::Error::from(io::ErrorKind::OutOfMemory));
            }
            self.bytes[self.length..self.length + accepted].copy_from_slice(&bytes[..accepted]);
            self.length += accepted;
            Ok(accepted)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.flushes += 1;
            self.flush_error.map_or(Ok(()), |error| Err(io::Error::from(error)))
        }
    }

    // Independent MAPR/tag/extent bytes with the current version word.
    const COMPLETED_WIRE: [u8; 16] = [
        77, 65, 80, 82, V[0], V[1], V[2], V[3], 0, 0, 0, 0, 0, 0, 0, 0,
    ];

    #[test]
    fn native_response_wire_completed_has_one_nonempty_header_write() -> io::Result<()> {
        let mut writer = RecordedWriter::new(usize::MAX);
        WorkerResponse::Completed.write_to(&mut writer)?;
        assert_eq!(writer.written(), COMPLETED_WIRE);
        let expected_version = u32::from_le_bytes(COMPLETED_WIRE[4..8].try_into().unwrap());
        for version in (0..expected_version).chain([expected_version + 1, u32::MAX]) {
            let mut old = COMPLETED_WIRE;
            old[4..8].copy_from_slice(&version.to_le_bytes());
            assert!(WorkerResponse::read_from(&mut old.as_slice()).is_err());
        }
        assert_eq!(writer.nonempty_writes, 1);
        assert_eq!(writer.flushes, 1);
        assert_eq!(
            WorkerResponse::read_from(&mut Cursor::new(writer.written()))?,
            WorkerResponse::Completed
        );
        Ok(())
    }

    #[test]
    fn native_response_wire_fixed_payloads_use_one_write_and_survive_short_writes() -> io::Result<()>
    {
        let pending = crate::NativeObservedRequest::RequestOnly(
            mondrian_core::NativeAudioReprepareRequest::ClapRestart,
        );
        for reply in [
            WorkerResponse::CompletedWithPending(pending),
            WorkerResponse::DeferredForConfiguration(pending),
            WorkerResponse::NotesCompleted { note_end_count: 0, pending: None },
            WorkerResponse::NotesCompleted { note_end_count: 1, pending: Some(pending) },
            WorkerResponse::TailChanged {
                tail: AudioProcessorTail::Infinite,
                note_end_count: Some(0),
                pending: None,
            },
        ] {
            let mut full = RecordedWriter::new(usize::MAX);
            reply.clone().write_to(&mut full)?;
            assert_eq!(full.nonempty_writes, 1, "{reply:?}");
            assert_eq!(full.flushes, 1);

            let mut split = RecordedWriter::new(3);
            split.interrupts = 1;
            reply.clone().write_to(&mut split)?;
            assert_eq!(split.flushes, 1);
            assert_eq!(split.written(), full.written());
            let mut input = split.written();
            assert_eq!(WorkerResponse::read_from(&mut input)?, reply);
            assert!(input.is_empty());
        }
        Ok(())
    }

    #[test]
    fn native_response_wire_failed_has_one_header_and_one_body_write() -> io::Result<()> {
        let mut writer = RecordedWriter::new(usize::MAX);
        WorkerResponse::Failed("bad-λ".to_owned()).write_to(&mut writer)?;
        let expected = [
            77, 65, 80, 82, V[0], V[1], V[2], V[3], 1, 0, 0, 0, 6, 0, 0, 0, 98, 97, 100, 45, 206,
            187,
        ];
        assert_eq!(writer.written(), expected);
        assert_eq!(writer.nonempty_writes, 2);
        assert_eq!(writer.flushes, 1);
        assert_eq!(
            WorkerResponse::read_from(&mut Cursor::new(writer.written()))?,
            WorkerResponse::Failed("bad-λ".to_owned()),
        );
        Ok(())
    }

    #[test]
    fn native_response_wire_partial_header_and_detail_keep_exact_order() -> io::Result<()> {
        let mut writer = RecordedWriter::new(3);
        WorkerResponse::Failed("bad-λ".to_owned()).write_to(&mut writer)?;
        let expected = [
            77, 65, 80, 82, V[0], V[1], V[2], V[3], 1, 0, 0, 0, 6, 0, 0, 0, 98, 97, 100, 45, 206,
            187,
        ];
        assert_eq!(writer.written(), expected);
        assert_eq!(writer.nonempty_writes, 8);
        assert_eq!(writer.flushes, 1);
        Ok(())
    }

    #[test]
    fn native_response_wire_interrupted_write_retries_without_duplicate_bytes() -> io::Result<()> {
        let mut writer = RecordedWriter::new(usize::MAX);
        writer.interrupts = 1;
        WorkerResponse::Completed.write_to(&mut writer)?;
        assert_eq!(writer.written(), COMPLETED_WIRE);
        assert_eq!(writer.nonempty_writes, 2);
        assert_eq!(writer.flushes, 1);
        Ok(())
    }

    #[test]
    fn native_response_wire_utf8_bound_is_unchanged() -> io::Result<()> {
        let mut writer = RecordedWriter::new(usize::MAX);
        WorkerResponse::Failed("界".repeat(1367)).write_to(&mut writer)?;
        // 4096 cannot divide a three-byte UTF-8 code point: retain exactly 4095.
        assert_eq!(writer.length, 16 + 4095);
        assert_eq!(&writer.written()[12..16], &[255, 15, 0, 0]);
        assert_eq!(writer.nonempty_writes, 2);
        assert_eq!(
            WorkerResponse::read_from(&mut Cursor::new(writer.written()))?,
            WorkerResponse::Failed("界".repeat(1365)),
        );
        Ok(())
    }

    #[test]
    fn native_response_wire_zero_write_refuses_without_flush() {
        let mut writer = RecordedWriter::new(0);
        let result = WorkerResponse::Completed.write_to(&mut writer);
        assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::WriteZero));
        assert_eq!(writer.length, 0);
        assert_eq!(writer.flushes, 0);
    }

    #[test]
    fn native_response_wire_terminal_write_error_preserves_failure() {
        let mut writer = RecordedWriter::new(usize::MAX);
        writer.write_error = Some(io::ErrorKind::BrokenPipe);
        let result = WorkerResponse::Completed.write_to(&mut writer);
        assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::BrokenPipe));
        assert_eq!(writer.length, 0);
        assert_eq!(writer.flushes, 0);
    }

    #[test]
    fn native_response_wire_flush_error_does_not_claim_completion() {
        let mut writer = RecordedWriter::new(usize::MAX);
        writer.flush_error = Some(io::ErrorKind::ConnectionReset);
        let result = WorkerResponse::Completed.write_to(&mut writer);
        assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::ConnectionReset));
        assert_eq!(writer.written(), COMPLETED_WIRE);
        assert_eq!(writer.flushes, 1);
    }
}

#[cfg(test)]
mod pending_tests {
    use super::*;
    use mondrian_core::NativeAudioReprepareRequest;

    #[test]
    fn native_pending_wire_round_trips_fixed_payload() {
        use crate::{NativeObservedRequest as Observed, NativeRequestCohort};
        for (request, words) in [
            (
                Observed::RequestOnly(NativeAudioReprepareRequest::ClapRestart),
                [1_u32, 0, 2, 0],
            ),
            (
                Observed::RequestOnly(NativeAudioReprepareRequest::Vst3Restart {
                    flags: 0x8000_0008,
                }),
                [1, 0, 1, 0x8000_0008],
            ),
            (
                Observed::Cohort(
                    NativeRequestCohort::new(
                        7,
                        NativeAudioReprepareRequest::Vst3Restart { flags: 4 },
                    )
                    .unwrap(),
                ),
                [2, 7, 1, 4],
            ),
            (
                Observed::Cohort(
                    NativeRequestCohort::new(
                        7,
                        NativeAudioReprepareRequest::Vst3ObservedLatencyChange,
                    )
                    .unwrap(),
                ),
                [2, 7, 3, 0],
            ),
            (
                Observed::Cohort(
                    NativeRequestCohort::new(u32::MAX, NativeAudioReprepareRequest::ClapRestart)
                        .unwrap(),
                ),
                [2, u32::MAX, 2, 0],
            ),
        ] {
            for response in [
                WorkerResponse::CompletedWithPending(request),
                WorkerResponse::DeferredForConfiguration(request),
            ] {
                let mut encoded = Vec::new();
                response.clone().write_to(&mut encoded).expect("encode original pending fact");
                assert_eq!(
                    encoded.len(),
                    32,
                    "fixed header plus exact sixteen-byte carrier"
                );
                assert_eq!(&encoded[..8], &[77, 65, 80, 82, V[0], V[1], V[2], V[3]]);
                let status = if matches!(response, WorkerResponse::DeferredForConfiguration(_)) {
                    3_u32
                } else {
                    2
                };
                assert_eq!(&encoded[8..12], &status.to_le_bytes());
                assert_eq!(&encoded[12..16], &16_u32.to_le_bytes());
                for (index, word) in words.into_iter().enumerate() {
                    assert_eq!(
                        &encoded[16 + 4 * index..20 + 4 * index],
                        &word.to_le_bytes()
                    );
                }
                assert_eq!(
                    WorkerResponse::read_from(&mut encoded.as_slice()).unwrap(),
                    response
                );
            }
        }
        let mut encoded = Vec::new();
        let query = WorkerCommand {
            transport_activity: None,
            kind: CommandKind::PollPending,
            start_sample: 0,
            frames: 0,
            event_count: 0,
            note_count: 0,
        };
        query.write_to(&mut encoded).unwrap();
        assert_eq!(
            WorkerCommand::read_from(&mut encoded.as_slice()).unwrap(),
            query
        );
        encoded[12..16].copy_from_slice(&1_u32.to_le_bytes());
        assert!(
            WorkerCommand::read_from(&mut encoded.as_slice()).is_err(),
            "pending query cannot overload block fields"
        );
    }

    #[test]
    fn native_pending_wire_refuses_invalid_extent_kind_and_zero_vst_flags() {
        use crate::NativeObservedRequest::RequestOnly;
        let mut canonical = Vec::new();
        WorkerResponse::CompletedWithPending(RequestOnly(NativeAudioReprepareRequest::ClapRestart))
            .write_to(&mut canonical)
            .unwrap();
        for (offset, value) in [(12, 0_u32), (16, 9), (20, 1), (24, 9), (28, 1)]
            .into_iter()
            .chain(unsupported_protocol_versions().map(|version| (4, version)))
        {
            let mut invalid = canonical.clone();
            invalid[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
            assert!(WorkerResponse::read_from(&mut invalid.as_slice()).is_err());
        }
        assert!(WorkerResponse::CompletedWithPending(RequestOnly(
            NativeAudioReprepareRequest::Vst3Restart { flags: 0 }
        ))
        .write_to(&mut Vec::new())
        .is_err());
    }
}

#[cfg(test)]
mod note_protocol_tests {
    use super::*;
    use mondrian_core::NativeAudioReprepareRequest;

    fn event() -> AudioNoteEvent {
        AudioNoteEvent {
            ump_group: 0,
            sample_offset: 1,
            port_index: 0,
            channel: 15,
            key: 127,
            native_note_id: i32::MAX,
            payload: AudioNoteInputPayload::On(f64::from_bits(0x3fd3_3333_3333_3335)),
        }
    }

    #[test]
    fn note_pod_has_exact_field_offsets_and_preserves_original_velocity_bits() {
        assert_eq!(size_of::<SharedNoteEvent>(), 32);
        assert_eq!(align_of::<SharedNoteEvent>(), 8);
        assert_eq!(std::mem::offset_of!(SharedNoteEvent, sample_offset), 0);
        assert_eq!(std::mem::offset_of!(SharedNoteEvent, native_id), 4);
        assert_eq!(std::mem::offset_of!(SharedNoteEvent, port_index), 8);
        assert_eq!(std::mem::offset_of!(SharedNoteEvent, channel), 10);
        assert_eq!(std::mem::offset_of!(SharedNoteEvent, key), 11);
        assert_eq!(std::mem::offset_of!(SharedNoteEvent, kind), 12);
        assert_eq!(std::mem::offset_of!(SharedNoteEvent, modulation_lane), 14);
        assert_eq!(std::mem::offset_of!(SharedNoteEvent, ump_group), 13);
        assert_eq!(std::mem::offset_of!(SharedNoteEvent, value), 16);
        assert_eq!(std::mem::offset_of!(SharedNoteEvent, onset_semitones), 24);
        assert_eq!(size_of::<SharedNoteEnd>(), 16);
        assert_eq!(align_of::<SharedNoteEnd>(), 4);
        assert_eq!(std::mem::offset_of!(SharedNoteEnd, reserved), 10);
        assert_eq!(std::mem::offset_of!(SharedNoteEnd, flags), 12);
        let original = event();
        let packed = SharedNoteEvent::capture(original, 2, 1).unwrap();
        let restored = packed.realize(2, 1).unwrap();
        assert_eq!(restored, original);
        assert_eq!(restored.payload.value().to_bits(), 0x3fd3_3333_3333_3335);
        let grouped = AudioNoteEvent { ump_group: 15, ..original };
        assert_eq!(
            SharedNoteEvent::capture(grouped, 2, 1).unwrap().realize(2, 1).unwrap(),
            grouped
        );
        let tuned = AudioNoteEvent {
            payload: AudioNoteInputPayload::OnTuned { velocity: 0.0, semitones: 323.0 / 512.0 },
            ..grouped
        };
        assert_eq!(
            SharedNoteEvent::capture(tuned, 2, 1).unwrap().realize(2, 1).unwrap(),
            tuned
        );
        let expression = AudioNoteEvent {
            payload: AudioNoteInputPayload::TuningFromOnset {
                semitones: -1.0,
                onset_semitones: 323.0 / 512.0,
            },
            ..tuned
        };
        assert_eq!(
            SharedNoteEvent::capture(expression, 2, 1).unwrap().realize(2, 1).unwrap(),
            expression
        );
        let zero_on = AudioNoteEvent {
            payload: AudioNoteInputPayload::On(-0.0),
            ..original
        };
        let restored = SharedNoteEvent::capture(zero_on, 2, 1).unwrap().realize(2, 1).unwrap();
        assert_eq!(restored.payload, AudioNoteInputPayload::On(-0.0));
        assert_eq!(restored.payload.value().to_bits(), (-0.0_f64).to_bits());
        let choke = AudioNoteEvent { payload: AudioNoteInputPayload::Choke, ..original };
        let encoded = SharedNoteEvent::capture(choke, 2, 1).unwrap();
        assert_eq!(encoded.realize(2, 1).unwrap(), choke);
        assert!(SharedNoteEvent { value: 0.25, ..encoded }.realize(2, 1).is_err());
    }

    #[test]
    fn note_free_layout_retains_exact_pcm_parameter_prefix_and_notes_append() {
        let old = SharedBlockLayout::uniform(3, 2, 1, 2).unwrap();
        assert_eq!(
            (
                old.main_offset,
                old.main_samples,
                old.auxiliary_offset,
                old.auxiliary_samples
            ),
            (0, 6, 24, 6)
        );
        assert_eq!(
            (old.events_offset, old.event_capacity, old.total_bytes),
            (48, 6, 144)
        );
        assert_eq!(old.with_notes(0, 0).unwrap(), old);
        let notes = old.with_notes(1, 1).unwrap();
        assert_eq!(
            (
                notes.main_offset,
                notes.auxiliary_offset,
                notes.events_offset,
                notes.event_capacity
            ),
            (0, 24, 48, 6)
        );
        assert_eq!(
            (
                notes.note_events_offset,
                notes.note_ends_offset,
                notes.total_bytes
            ),
            (144, 176, 192)
        );
        let max = old.with_notes(4096, 4096).unwrap();
        assert_eq!(
            max.total_bytes,
            144 + 4096 * (size_of::<SharedNoteEvent>() + size_of::<SharedNoteEnd>())
        );
        assert!(old.with_notes(4097, 1).is_err());
        assert!(old.with_notes(1, 4097).is_err());
        assert!(notes.with_notes(1, 1).is_err());
        let mut overflow = old;
        overflow.total_bytes = usize::MAX;
        assert!(overflow.with_notes(1, 1).is_err());
    }

    #[test]
    fn mixed_inputs_have_exact_disjoint_output_parameter_and_note_regions() {
        let mut inputs = AudioProcessorAuxiliaryInputContract {
            buses: [
                AudioChannelLayout::Mono,
                AudioChannelLayout::Stereo,
                AudioChannelLayout::Mono,
            ]
            .into_iter()
            .enumerate()
            .map(
                |(index, channel_layout)| AudioProcessorAuxiliaryInputBusContract {
                    bus_key: format!("input.{index}"),
                    channel_layout,
                },
            )
            .collect(),
        };
        let layout = SharedBlockLayout::new(3, 2, &inputs, 2)
            .unwrap()
            .with_auxiliary_outputs(3, 4)
            .unwrap()
            .with_notes(1, 1)
            .unwrap();
        assert_eq!((layout.main_offset, layout.main_samples), (0, 6));
        assert_eq!(
            (layout.auxiliary_offset, layout.auxiliary_samples),
            (24, 12)
        );
        assert_eq!(
            (
                layout.auxiliary_outputs_offset,
                layout.auxiliary_outputs_samples
            ),
            (72, 12)
        );
        assert_eq!((layout.events_offset, layout.event_capacity), (120, 6));
        assert_eq!(
            (
                layout.note_events_offset,
                layout.note_ends_offset,
                layout.total_bytes
            ),
            (
                216,
                216 + size_of::<SharedNoteEvent>(),
                216 + size_of::<SharedNoteEvent>() + size_of::<SharedNoteEnd>(),
            )
        );
        assert_eq!(auxiliary_input_samples(&inputs, 1).unwrap(), 4);
        assert!(auxiliary_input_samples(&inputs, usize::MAX).is_err());
        assert!(SharedBlockLayout::new(usize::MAX, 2, &inputs, 0).is_err());
        for bus in &mut inputs.buses {
            bus.channel_layout = AudioChannelLayout::Stereo;
        }
        assert_eq!(
            SharedBlockLayout::new(3, 2, &inputs, 2).unwrap(),
            SharedBlockLayout::uniform(3, 2, 3, 2).unwrap()
        );
    }

    #[test]
    fn command_uses_last_four_bytes_and_refuses_old_version_or_nonprocess_notes() {
        let command = WorkerCommand {
            transport_activity: None,
            kind: CommandKind::Process,
            start_sample: -9,
            frames: 2,
            event_count: 3,
            note_count: 4096,
        };
        let mut bytes = Vec::new();
        command.write_to(&mut bytes).unwrap();
        assert_eq!(bytes.len(), 32);
        assert_eq!(&bytes[28..32], &4096_u32.to_le_bytes());
        assert_eq!(
            WorkerCommand::read_from(&mut bytes.as_slice()).unwrap(),
            command
        );
        for version in crate::processor_isolation::protocol::unsupported_protocol_versions() {
            let mut old = bytes.clone();
            old[4..8].copy_from_slice(&version.to_le_bytes());
            assert!(WorkerCommand::read_from(&mut old.as_slice()).is_err());
        }
        let mut too_many = bytes.clone();
        too_many[28..32].copy_from_slice(&4097_u32.to_le_bytes());
        assert!(WorkerCommand::read_from(&mut too_many.as_slice()).is_err());
        for kind in [
            CommandKind::EnterState,
            CommandKind::Shutdown,
            CommandKind::PollPending,
            CommandKind::StageConfigurationSeed,
        ] {
            assert!(WorkerCommand { kind, ..command }.write_to(&mut Vec::new()).is_err());
        }
        bytes[8..12].copy_from_slice(&1_u32.to_le_bytes());
        assert!(WorkerCommand::read_from(&mut bytes.as_slice()).is_err());
    }

    #[test]
    fn projected_process_frame_keeps_both_coordinates_and_refuses_truncation() {
        let command = WorkerCommand {
            transport_activity: Some(mondrian_core::TimelineTransportActivity::Playing),
            kind: CommandKind::ProcessAt { execution_start_sample: 97 },
            start_sample: -11,
            frames: 6,
            event_count: 1,
            note_count: 1,
        };
        let mut frame = Vec::new();
        command.write_to(&mut frame).unwrap();
        assert_eq!(frame.len(), WorkerCommand::WIRE_BYTES + 8);
        assert_eq!(
            WorkerCommand::read_from(&mut frame.as_slice()).unwrap(),
            command
        );
        assert!(WorkerCommand::read_from(&mut &frame[..frame.len() - 1]).is_err());
    }

    #[test]
    fn loop_process_frame_keeps_endpoints_and_both_clock_coordinates() {
        let command = WorkerCommand {
            transport_activity: Some(mondrian_core::TimelineTransportActivity::Playing),
            kind: CommandKind::ProcessLoop { execution_start_sample: 97, loop_samples: [7, 37] },
            start_sample: 7,
            frames: 6,
            event_count: 1,
            note_count: 1,
        };
        let mut frame = Vec::new();
        command.write_to(&mut frame).unwrap();
        assert_eq!(frame.len(), WorkerCommand::WIRE_BYTES + 24);
        assert_eq!(
            WorkerCommand::read_from(&mut frame.as_slice()).unwrap(),
            command
        );
        for bytes in WorkerCommand::WIRE_BYTES..frame.len() {
            assert!(WorkerCommand::read_from(&mut &frame[..bytes]).is_err());
        }
    }

    #[test]
    fn transport_process_tags_preserve_fixed_frame_and_refuse_control_activity() {
        use mondrian_core::TimelineTransportActivity::{Playing, Stopped};
        for (transport_activity, tag) in [(None, 2_u32), (Some(Stopped), 17), (Some(Playing), 18)] {
            let command = WorkerCommand {
                transport_activity,
                kind: CommandKind::Process,
                start_sample: -12,
                frames: 63,
                event_count: 7,
                note_count: 9,
            };
            let mut bytes = Vec::new();
            command.write_to(&mut bytes).unwrap();
            assert_eq!(bytes.len(), 32);
            assert_eq!(&bytes[8..12], &tag.to_le_bytes());
            assert_eq!(&bytes[12..16], &63_u32.to_le_bytes());
            assert_eq!(&bytes[16..24], &(-12_i64).to_le_bytes());
            assert_eq!(&bytes[24..28], &7_u32.to_le_bytes());
            assert_eq!(&bytes[28..32], &9_u32.to_le_bytes());
            assert_eq!(
                WorkerCommand::read_from(&mut bytes.as_slice()).unwrap(),
                command
            );
            for unknown in [5_u32, 21, u32::MAX] {
                let mut invalid = bytes.clone();
                invalid[8..12].copy_from_slice(&unknown.to_le_bytes());
                assert!(WorkerCommand::read_from(&mut invalid.as_slice()).is_err());
            }
            if transport_activity.is_some() {
                for kind in [
                    CommandKind::EnterState,
                    CommandKind::PollPending,
                    CommandKind::Shutdown,
                    CommandKind::EditorOpen,
                    CommandKind::ServiceConfiguration,
                ] {
                    let mut output = Vec::new();
                    assert!(WorkerCommand { kind, note_count: 0, ..command }
                        .write_to(&mut output)
                        .is_err());
                    assert!(
                        output.is_empty(),
                        "invalid activity must be refused before the first write"
                    );
                }
            }
        }
    }

    #[test]
    fn tail_completion_preserves_note_and_configuration_metadata() {
        let pending = Some(crate::NativeObservedRequest::RequestOnly(
            NativeAudioReprepareRequest::ClapRestart,
        ));
        for (tail, raw, note_end_count) in [
            (AudioProcessorTail::None, 0_u32, None),
            (AudioProcessorTail::Finite(7), 7, Some(0_u32)),
            (AudioProcessorTail::Infinite, 2_147_483_647, Some(1)),
        ] {
            let response = WorkerResponse::TailChanged { tail, note_end_count, pending };
            let mut bytes = Vec::new();
            response.clone().write_to(&mut bytes).unwrap();
            let mut expected = vec![
                77, 65, 80, 82, V[0], V[1], V[2], V[3], 5, 0, 0, 0, 24, 0, 0, 0,
            ];
            expected.extend_from_slice(&note_end_count.unwrap_or(u32::MAX).to_le_bytes());
            expected.extend_from_slice(&raw.to_le_bytes());
            expected.extend_from_slice(&[1, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0]);
            assert_eq!(bytes, expected);
            assert_eq!(
                WorkerResponse::read_from(&mut bytes.as_slice()).unwrap(),
                response
            );
            for (offset, replacement) in [
                (12, 20_u32),
                (16, AUDIO_NOTE_ENDS_PER_BLOCK as u32 + 1),
                (20, 2_147_483_648),
                (24, 0),
            ] {
                let mut invalid = bytes.clone();
                invalid[offset..offset + 4].copy_from_slice(&replacement.to_le_bytes());
                assert!(WorkerResponse::read_from(&mut invalid.as_slice()).is_err());
            }
            assert!(WorkerResponse::read_from(&mut &bytes[..bytes.len() - 1]).is_err());
        }
    }

    #[test]
    fn notes_completed_fixed_bytes_preserve_none_clap_and_raw_vst_pending() {
        use crate::{NativeObservedRequest as Observed, NativeRequestCohort};
        for (pending, words) in [
            (None, [0_u32, 0, 0, 0]),
            (
                Some(Observed::RequestOnly(
                    NativeAudioReprepareRequest::ClapRestart,
                )),
                [1, 0, 2, 0],
            ),
            (
                Some(Observed::RequestOnly(
                    NativeAudioReprepareRequest::Vst3Restart { flags: 0x8000_0008 },
                )),
                [1, 0, 1, 0x8000_0008],
            ),
            (
                Some(Observed::Cohort(
                    NativeRequestCohort::new(
                        11,
                        NativeAudioReprepareRequest::Vst3Restart { flags: 4 },
                    )
                    .unwrap(),
                )),
                [2, 11, 1, 4],
            ),
            (
                Some(Observed::Cohort(
                    NativeRequestCohort::new(u32::MAX, NativeAudioReprepareRequest::ClapRestart)
                        .unwrap(),
                )),
                [2, u32::MAX, 2, 0],
            ),
        ] {
            let response = WorkerResponse::NotesCompleted { note_end_count: 4096, pending };
            let mut bytes = Vec::new();
            response.clone().write_to(&mut bytes).unwrap();
            assert_eq!(bytes.len(), 36);
            assert_eq!(
                &bytes[..16],
                &[77, 65, 80, 82, V[0], V[1], V[2], V[3], 4, 0, 0, 0, 20, 0, 0, 0]
            );
            assert_eq!(&bytes[16..20], &4096_u32.to_le_bytes());
            for (index, word) in words.into_iter().enumerate() {
                assert_eq!(&bytes[20 + 4 * index..24 + 4 * index], &word.to_le_bytes());
            }
            assert_eq!(
                WorkerResponse::read_from(&mut bytes.as_slice()).unwrap(),
                response
            );
        }
        let response = WorkerResponse::NotesCompleted { note_end_count: 0, pending: None };
        let mut bytes = Vec::new();
        response.clone().write_to(&mut bytes).unwrap();
        assert_eq!(
            WorkerResponse::read_from(&mut bytes.as_slice()).unwrap(),
            response
        );
    }

    #[test]
    fn notes_completed_rejects_count_extent_old_version_and_noncanonical_pending() {
        use crate::NativeObservedRequest::RequestOnly;
        let mut bytes = Vec::new();
        WorkerResponse::NotesCompleted { note_end_count: 1, pending: None }
            .write_to(&mut bytes)
            .unwrap();
        for (offset, value) in [(12, 12_u32), (16, 4097), (20, 3), (24, 1), (28, 1), (32, 1)]
            .into_iter()
            .chain(unsupported_protocol_versions().map(|version| (4, version)))
        {
            let mut invalid = bytes.clone();
            invalid[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
            assert!(WorkerResponse::read_from(&mut invalid.as_slice()).is_err());
        }
        for (kind, flags) in [(1_u32, 0_u32), (2, 1), (0, 9)] {
            let mut invalid = bytes.clone();
            invalid[20..24].copy_from_slice(&1_u32.to_le_bytes());
            invalid[28..32].copy_from_slice(&kind.to_le_bytes());
            invalid[32..36].copy_from_slice(&flags.to_le_bytes());
            assert!(WorkerResponse::read_from(&mut invalid.as_slice()).is_err());
        }
        assert!(
            WorkerResponse::NotesCompleted { note_end_count: 4097, pending: None }
                .write_to(&mut Vec::new())
                .is_err()
        );
        assert!(WorkerResponse::NotesCompleted {
            note_end_count: 0,
            pending: Some(RequestOnly(NativeAudioReprepareRequest::Vst3Restart {
                flags: 0
            }))
        }
        .write_to(&mut Vec::new())
        .is_err());
    }

    #[test]
    fn shared_note_scalar_and_end_reserved_checks_refuse_invalid_data() {
        let canonical = SharedNoteEvent::capture(event(), 2, 1).unwrap();
        for invalid in [
            SharedNoteEvent { sample_offset: 2, ..canonical },
            SharedNoteEvent { native_id: -1, ..canonical },
            SharedNoteEvent { port_index: -1, ..canonical },
            SharedNoteEvent { channel: 16, ..canonical },
            SharedNoteEvent { ump_group: 16, ..canonical },
            SharedNoteEvent { key: 128, ..canonical },
            SharedNoteEvent { kind: u8::MAX, ..canonical },
            SharedNoteEvent { modulation_lane: 1, ..canonical },
            SharedNoteEvent { onset_semitones: 0.25, ..canonical },
            SharedNoteEvent { value: f64::NAN, ..canonical },
            SharedNoteEvent { value: 1.01, ..canonical },
        ] {
            assert!(invalid.realize(2, 1).is_err());
        }
        let event = AudioNoteEvent {
            payload: AudioNoteInputPayload::ParameterModulation { lane: 101, amount: -8.5 },
            ..event()
        };
        let packed = SharedNoteEvent::capture(event, 2, 1).unwrap();
        assert_eq!(packed.realize(2, 1).unwrap(), event);
        assert!(SharedNoteEvent { value: f64::INFINITY, ..packed }.realize(2, 1).is_err());
        let end = AudioNoteEndEvent {
            native_note_id: i32::MAX,
            port_index: -1,
            channel: -1,
            key: -1,
            flags: 3,
        };
        let packed = SharedNoteEnd::capture(end, 1).unwrap();
        assert_eq!(packed.realize(1).unwrap(), end);
        assert!(SharedNoteEnd { reserved: 1, ..packed }.realize(1).is_err());
        assert!(SharedNoteEnd { native_id: -1, ..packed }.realize(1).is_err());
        assert!(SharedNoteEnd { port_index: 1, ..packed }.realize(1).is_err());
        assert!(SharedNoteEnd { flags: 4, ..packed }.realize(1).is_err());
    }

    #[test]
    fn auxiliary_output_regions_are_disjoint_bounded_and_included_before_events_and_notes() {
        let old = SharedBlockLayout::uniform(7, 2, 2, 1).unwrap();
        let outputs = crate::AudioProcessorAuxiliaryOutputContract {
            buses: [AudioChannelLayout::Mono, AudioChannelLayout::Stereo]
                .into_iter()
                .enumerate()
                .map(
                    |(index, channel_layout)| crate::AudioProcessorAuxiliaryOutputBusContract {
                        bus_key: format!("output.{index}"),
                        channel_layout,
                    },
                )
                .collect(),
        };
        let layout = old
            .with_auxiliary_outputs(7, outputs.channel_count())
            .unwrap()
            .with_notes(3, 2)
            .unwrap();
        assert_eq!(
            auxiliary_output_ranges(&outputs, 4).map(|(_, range)| range).collect::<Vec<_>>(),
            [0..4, 4..12]
        );
        assert_eq!(layout.main_offset, 0);
        assert_eq!(layout.auxiliary_offset, old.auxiliary_offset);
        assert_eq!(layout.auxiliary_outputs_offset, old.events_offset);
        assert_eq!(layout.auxiliary_outputs_samples, 21);
        assert_eq!(
            layout.events_offset,
            align_up(
                old.events_offset + 21 * size_of::<f32>(),
                align_of::<SharedParameterEvent>()
            )
            .unwrap()
        );
        assert!(
            layout.note_events_offset
                >= layout.events_offset + layout.event_capacity * size_of::<SharedParameterEvent>()
        );
        assert!(
            layout.note_ends_offset >= layout.note_events_offset + 3 * size_of::<SharedNoteEvent>()
        );
        assert_eq!(
            layout.total_bytes,
            layout.note_ends_offset + 2 * size_of::<SharedNoteEnd>()
        );
        assert!(old.with_auxiliary_outputs(7, usize::MAX).is_err());
        assert!(old.with_auxiliary_outputs(7, 1).unwrap().with_auxiliary_outputs(7, 1).is_err());
        assert!(old.with_notes(1, 1).unwrap().with_auxiliary_outputs(7, 1).is_err());
        let too_many = crate::AudioProcessorAuxiliaryOutputContract {
            buses: vec![outputs.buses[0].clone(); MAX_AUXILIARY_OUTPUT_BUSES + 1],
        };
        assert!(validate_auxiliary_outputs(&too_many).is_err());
        assert!(SharedBlockLayout::uniform(usize::MAX / 16, 2, 0, 0)
            .unwrap()
            .with_auxiliary_outputs(usize::MAX / 16, 62)
            .is_err());
    }

    #[test]
    fn current_protocol_note_contract_is_mandatory_in_prepare_and_ready_json() {
        let ready = ReadyWire {
            schema_version: crate::processor_isolation::protocol::PROTOCOL_VERSION,
            result: ReadyResultWire::Ready {
                prepared_musical_timeline: None,
                auxiliary_outputs: Vec::new(),
                execution_contract: ExecutionContractWire::capture(
                    AudioProcessorExecutionContract::new(
                        0,
                        AudioProcessorTail::None,
                        false,
                        true,
                        true,
                        0,
                    )
                    .unwrap(),
                )
                .unwrap(),
                auxiliary_buses: Vec::new(),
                input_names: Vec::new(),
                note_input_contract: AudioProcessorNoteInputContract::default(),
            },
        };
        let mut missing_outputs = serde_json::to_value(&ready).unwrap();
        missing_outputs["result"].as_object_mut().unwrap().remove("auxiliary_outputs");
        assert!(serde_json::from_value::<ReadyWire>(missing_outputs).is_err());
        let mut json = serde_json::to_value(&ready).unwrap();
        json["result"].as_object_mut().unwrap().remove("note_input_contract");
        assert!(serde_json::from_value::<ReadyWire>(json).is_err());
        assert_eq!(
            serde_json::from_value::<ReadyWire>(serde_json::to_value(&ready).unwrap()).unwrap(),
            ready
        );
        let prepare = PrepareWire {
            prepared_musical_timeline: None,
            auxiliary_outputs: Vec::new(),
            schema_version: crate::processor_isolation::protocol::PROTOCOL_VERSION,
            native_lane: super::super::native_worker_lane_wire::NativeWorkerLaneWire::capture(None)
                .unwrap(),
            nonce: "typed-only-test".to_owned(),
            payload_bytes: 0,
            execution_contract: ExecutionContractWire::capture(
                AudioProcessorExecutionContract::new(
                    0,
                    AudioProcessorTail::None,
                    false,
                    true,
                    true,
                    0,
                )
                .unwrap(),
            )
            .unwrap(),
            auxiliary_buses: Vec::new(),
            note_input_contract: AudioProcessorNoteInputContract::default(),
            generated_note_capacity: 0,
            parameter_ids: Vec::new(),
            parameter_event_capacity: 0,
            sample_rate: 48_000,
            channel_layout: AudioChannelLayout::Mono,
            max_block_frames: 2,
            realtime: false,
            shared_path: "not-opened".to_owned(),
            shared_bytes: 8,
        };
        let mut missing_outputs = serde_json::to_value(&prepare).unwrap();
        missing_outputs.as_object_mut().unwrap().remove("auxiliary_outputs");
        assert!(serde_json::from_value::<PrepareWire>(missing_outputs).is_err());
        let mut json = serde_json::to_value(&prepare).unwrap();
        json.as_object_mut().unwrap().remove("note_input_contract");
        assert!(serde_json::from_value::<PrepareWire>(json).is_err());
        assert_eq!(
            serde_json::from_value::<PrepareWire>(serde_json::to_value(&prepare).unwrap()).unwrap(),
            prepare
        );
    }
}
