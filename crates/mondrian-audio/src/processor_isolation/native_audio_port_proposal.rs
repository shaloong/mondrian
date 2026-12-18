//! Bounded inactive port observations for the retained graph transaction.
use super::{NativeAudioPortNameRows, NativePortNameUpdate, NativeRequestCohort};
use crate::{AudioProcessorHostError, AudioProcessorPortName};
use mondrian_core::{AudioChannelLayout, NativeAudioReprepareRequest};
use std::num::NonZeroU64;

pub(super) const MAX_PORTS: usize = 32;
pub(super) const CLAP_PORT_NAME_BYTES: usize = clap_sys::string_sizes::CLAP_NAME_SIZE as usize;
const INPUT_KEY: &str = "clap.audio-input.";
const OUTPUT_KEY: &str = "clap.audio-output.";
const VST3_INPUT_KEY: &str = "vst3.audio-input.";
const VST3_OUTPUT_KEY: &str = "vst3.audio-output.";

fn key_len(prefix: &str, id: u32) -> usize {
    prefix.len() + id.checked_ilog10().unwrap_or(0) as usize + 1
}

pub(super) fn input_key(id: u32) -> Result<String, AudioProcessorHostError> {
    port_key(INPUT_KEY, id)
}

fn port_key(prefix: &str, id: u32) -> Result<String, AudioProcessorHostError> {
    use std::fmt::Write as _;
    let allocation_error = || super::invalid_contract("native port key allocation failed");
    let len = key_len(prefix, id);
    let mut key = String::new();
    key.try_reserve_exact(len).map_err(|_| allocation_error())?;
    if key.capacity() != len {
        return Err(allocation_error());
    }
    write!(&mut key, "{prefix}{id}").map_err(|_| allocation_error())?;
    Ok(key)
}

/// An observed native port in direction-local index order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeAudioPort {
    /// The CLAP port ID or the VST3 bus index, according to the callback format.
    pub native_id: u32,
    /// Host-facing layout independently validated by the native adapter.
    pub channel_layout: AudioChannelLayout,
    /// Whether this is the fixed Main route of the graph at native index zero.
    pub is_main: bool,
}

/// Same-instance inactive observation awaiting coordinated resource admission.
///
/// This inline bounded value owns no heap. It neither consumes the request nor
/// authorizes activation, mapping replacement, seed commit or old-shape DSP.
/// The Main contract stays fixed. An empty output list retains the original
/// outputs. A nonempty list includes the fixed Main at index zero followed by
/// the complete auxiliary topology in native order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeAudioPortProposal {
    /// Still-pending native generation; this has not been retired.
    pub observed_cohort: NativeRequestCohort,
    /// Original stopped service attempt which observed these native ports.
    pub control_token: NonZeroU64,
    inputs: [Option<NativeAudioPort>; MAX_PORTS],
    input_len: u8,
    outputs: [Option<NativeAudioPort>; MAX_PORTS],
    output_len: u8,
}

impl NativeAudioPortProposal {
    pub(crate) const fn is_clap(&self) -> bool {
        matches!(
            self.observed_cohort.request,
            NativeAudioReprepareRequest::ClapRestart
        )
    }

    fn input_prefix(&self) -> &'static str {
        if self.is_clap() {
            INPUT_KEY
        } else {
            VST3_INPUT_KEY
        }
    }

    fn output_prefix(&self) -> &'static str {
        if self.is_clap() {
            OUTPUT_KEY
        } else {
            VST3_OUTPUT_KEY
        }
    }

    fn valid_native_id(&self, id: u32, index: usize) -> bool {
        if self.is_clap() {
            id != u32::MAX
        } else {
            id == index as u32
        }
    }

    pub(super) fn vst3_masks(
        &self,
        input: &mut [vst3_host::audio::SpeakerArrangement; MAX_PORTS],
        output: &mut [vst3_host::audio::SpeakerArrangement; MAX_PORTS],
    ) -> Option<()> {
        for (to, from) in
            input.iter_mut().zip(self.inputs()).chain(output.iter_mut().zip(self.outputs()))
        {
            *to = super::vst3_speaker_layout::arrangement(from.channel_layout)?;
        }
        Some(())
    }

    fn supports_layout(&self, layout: AudioChannelLayout) -> bool {
        if self.is_clap() {
            super::clap_speaker_layout::layout_port_type(layout).is_some()
        } else {
            super::vst3_speaker_layout::arrangement(layout).is_some()
        }
    }

    pub(crate) fn auxiliary_inputs(&self) -> impl ExactSizeIterator<Item = &NativeAudioPort> {
        self.inputs().skip(usize::from(
            self.inputs().next().is_some_and(|port| port.is_main),
        ))
    }

    pub(super) fn input_metadata_bytes(&self) -> Option<usize> {
        self.auxiliary_inputs().try_fold(0usize, |bytes, port| {
            bytes
                .checked_add(size_of::<crate::AudioProcessorAuxiliaryInputBusContract>())?
                .checked_add(key_len(self.input_prefix(), port.native_id))
        })
    }

    pub(super) fn input_contract(
        &self,
    ) -> Result<crate::AudioProcessorAuxiliaryInputContract, crate::AudioProcessorHostError> {
        let allocation_error = || super::invalid_contract("CLAP input topology allocation failed");
        let ports = self.auxiliary_inputs();
        let mut buses = Vec::new();
        buses.try_reserve_exact(ports.len()).map_err(|_| allocation_error())?;
        if buses.capacity() != ports.len() {
            return Err(allocation_error());
        }
        for port in ports {
            buses.push(crate::AudioProcessorAuxiliaryInputBusContract {
                bus_key: port_key(self.input_prefix(), port.native_id)?,
                channel_layout: port.channel_layout,
            });
        }
        Ok(crate::AudioProcessorAuxiliaryInputContract { buses })
    }
    /// Compare an existing ordered table's native IDs, independently of width.
    pub(crate) fn preserves_input_keys(
        &self,
        before: &crate::AudioProcessorAuxiliaryInputContract,
    ) -> bool {
        let mut ports = self.inputs().filter(|p| !p.is_main);
        before.buses.iter().all(|bus| {
            ports.next().is_some_and(|p| {
                super::clap_metadata::canonical_port_key(
                    &bus.bus_key,
                    self.input_prefix(),
                    p.native_id,
                ) && self.supports_layout(bus.channel_layout)
            })
        }) && ports.next().is_none()
    }

    pub(crate) fn matches_reconfigured_inputs(
        &self,
        after: &crate::AudioProcessorAuxiliaryInputContract,
    ) -> bool {
        self.preserves_input_keys(after)
            && after
                .buses
                .iter()
                .zip(self.auxiliary_inputs())
                .all(|(bus, port)| bus.channel_layout == port.channel_layout)
    }

    pub(crate) fn native_scratch_bytes(
        &self,
        original: usize,
        frames: usize,
        before: &crate::AudioProcessorAuxiliaryInputContract,
        outputs: &crate::AudioProcessorAuxiliaryOutputContract,
    ) -> Option<usize> {
        if !self.is_clap() {
            // Fixed-index widths retain the installed native lane storage bound.
            return Some(original);
        }
        use super::clap_audio_port_buffers::plane_heap_reservation;
        let old_channels = before.buses.iter().try_fold(0_usize, |n, bus| {
            n.checked_add(bus.channel_layout.channel_count())
        })?;
        let (new_ports, new_channels) = self
            .inputs()
            .filter(|port| !port.is_main)
            .fold((0, 0), |(count, channels), port| {
                (count + 1, channels + port.channel_layout.channel_count())
            });
        // Main is unchanged. Subtract and add only the auxiliary portions of
        // the native PCM planes and SDK rows; the transport has its own layout.
        let old_input = plane_heap_reservation(before.buses.len(), old_channels, frames)?;
        let new_input = plane_heap_reservation(new_ports, new_channels, frames)?;
        let old_metadata = super::input_contract_bytes(before, false)?;
        let mut bytes = original
            .checked_sub(old_input)?
            .checked_sub(old_metadata)?
            .checked_add(new_input)?
            .checked_add(self.input_metadata_bytes()?)?;
        if self.output_len != 0 {
            let old_planes =
                plane_heap_reservation(outputs.buses.len(), outputs.channel_count(), frames)?;
            let next_planes = plane_heap_reservation(
                self.auxiliary_outputs().len(),
                self.output_channels(0),
                frames,
            )?;
            let old_metadata =
                super::isolated_output_contract_clone_reservation_bytes(outputs).ok()?;
            bytes = bytes
                .checked_sub(old_planes)?
                .checked_sub(old_metadata)?
                .checked_add(next_planes)?
                .checked_add(self.output_metadata_bytes()?)?;
        }
        Some(bytes)
    }

    pub(crate) fn isolated_scratch_bytes(
        &self,
        original: usize,
        render: crate::AudioRenderContract,
        before: &crate::AudioProcessorAuxiliaryInputContract,
        outputs: &crate::AudioProcessorAuxiliaryOutputContract,
    ) -> Option<usize> {
        use super::protocol::SharedBlockLayout;
        let frames = render.max_block_frames;
        let layout_bytes = |inputs: usize, outputs| {
            // Parameter lanes and events do not change. Read only the PCM and
            // padding contribution from the exact same transport layout.
            SharedBlockLayout::with_auxiliary_samples(
                frames,
                render.channel_count(),
                inputs.checked_mul(frames)?,
                0,
            )
            .ok()?
            .with_auxiliary_outputs(frames, outputs)
            .ok()
            .map(|l| l.total_bytes)
        };
        let old_inputs = before.buses.iter().map(|bus| bus.channel_layout.channel_count()).sum();
        let new_inputs = self
            .inputs()
            .filter(|port| !port.is_main)
            .map(|port| port.channel_layout.channel_count())
            .sum();
        let old_outputs = outputs.channel_count();
        let bytes = self
            .native_scratch_bytes(original, frames, before, outputs)?
            .checked_sub(layout_bytes(old_inputs, old_outputs)?)?
            .checked_add(layout_bytes(new_inputs, self.output_channels(old_outputs))?)?
            .checked_sub(super::input_contract_bytes(before, false)?.checked_mul(2)?)?
            .checked_add(self.input_metadata_bytes()?.checked_mul(2)?)?;
        if self.output_len == 0 {
            return Some(bytes);
        }
        // The isolated parent and child transport each own a separate table.
        let old_metadata = super::isolated_output_contract_clone_reservation_bytes(outputs).ok()?;
        bytes
            .checked_sub(old_metadata.checked_mul(2)?)?
            .checked_add(self.output_metadata_bytes()?.checked_mul(2)?)
    }

    pub(super) fn new(
        observed_cohort: NativeRequestCohort,
        control_token: NonZeroU64,
    ) -> Result<Self, &'static str> {
        let supported = match observed_cohort.request {
            NativeAudioReprepareRequest::ClapRestart => true,
            NativeAudioReprepareRequest::Vst3ObservedLatencyChange => false,
            request @ NativeAudioReprepareRequest::Vst3Restart { flags } => {
                const IO_CHANGED: u32 = 1 << 1;
                let io_changed = flags & IO_CHANGED != 0;
                io_changed
                    && super::NativeConfigurationFormat::for_retained_restart(request).is_some()
            }
        };
        if !supported || observed_cohort.serial == 0 || observed_cohort.exhausted() {
            return Err("invalid native port proposal cohort");
        }
        Ok(Self {
            observed_cohort,
            control_token,
            inputs: [None; MAX_PORTS],
            input_len: 0,
            outputs: [None; MAX_PORTS],
            output_len: 0,
        })
    }

    /// Complete ordered native input list, including Main when present.
    pub fn inputs(&self) -> impl ExactSizeIterator<Item = &NativeAudioPort> {
        // Private construction and push preserve a dense initialized prefix.
        self.inputs[..usize::from(self.input_len)]
            .iter()
            .map(|port| port.as_ref().unwrap())
    }

    /// Complete ordered output list when geometry changes, including fixed Main.
    pub fn outputs(&self) -> impl ExactSizeIterator<Item = &NativeAudioPort> {
        self.outputs[..usize::from(self.output_len)]
            .iter()
            .map(|port| port.as_ref().unwrap())
    }

    pub(crate) fn auxiliary_outputs(&self) -> impl ExactSizeIterator<Item = &NativeAudioPort> {
        self.outputs().skip(1)
    }

    pub(super) fn push_output(&mut self, port: NativeAudioPort) -> Result<(), &'static str> {
        let index = usize::from(self.output_len);
        if index >= MAX_PORTS
            || !self.valid_native_id(port.native_id, index)
            || port.is_main != (index == 0)
            || !self.supports_layout(port.channel_layout)
            || self.outputs().any(|other| other.native_id == port.native_id)
        {
            return Err("invalid native output proposal port");
        }
        self.outputs[index] = Some(port);
        self.output_len += 1;
        Ok(())
    }

    pub(super) fn retain_outputs(&mut self) {
        self.outputs = [None; MAX_PORTS];
        self.output_len = 0;
    }

    pub(crate) fn output_channels(&self, unchanged: usize) -> usize {
        if self.output_len == 0 {
            unchanged
        } else {
            self.auxiliary_outputs().map(|port| port.channel_layout.channel_count()).sum()
        }
    }

    pub(crate) fn retains_input_route(&self, bus_key: &str) -> bool {
        self.auxiliary_inputs().any(|port| {
            super::clap_metadata::canonical_port_key(bus_key, self.input_prefix(), port.native_id)
        })
    }

    pub(crate) fn retains_output_route(&self, bus_key: &str) -> bool {
        self.output_len == 0
            || self.auxiliary_outputs().any(|port| {
                super::clap_metadata::canonical_port_key(
                    bus_key,
                    self.output_prefix(),
                    port.native_id,
                )
            })
    }

    pub(crate) fn output_metadata_bytes(&self) -> Option<usize> {
        self.auxiliary_outputs().try_fold(0_usize, |bytes, port| {
            bytes
                .checked_add(std::mem::size_of::<
                    crate::AudioProcessorAuxiliaryOutputBusContract,
                >())?
                .checked_add(key_len(self.output_prefix(), port.native_id))
        })
    }

    pub(super) fn output_contract(
        &self,
    ) -> Result<Option<crate::AudioProcessorAuxiliaryOutputContract>, crate::AudioProcessorHostError>
    {
        if self.output_len == 0 {
            return Ok(None);
        }
        let allocation_error = || super::invalid_contract("CLAP output topology allocation failed");
        let ports = self.auxiliary_outputs();
        let mut buses = Vec::new();
        buses.try_reserve_exact(ports.len()).map_err(|_| allocation_error())?;
        if buses.capacity() != ports.len() {
            return Err(allocation_error());
        }
        for port in ports {
            buses.push(crate::AudioProcessorAuxiliaryOutputBusContract {
                bus_key: port_key(self.output_prefix(), port.native_id)?,
                channel_layout: port.channel_layout,
            });
        }
        Ok(Some(crate::AudioProcessorAuxiliaryOutputContract { buses }))
    }

    pub(crate) fn matches_reconfigured_outputs(
        &self,
        before: &crate::AudioProcessorAuxiliaryOutputContract,
        after: &crate::AudioProcessorAuxiliaryOutputContract,
    ) -> bool {
        if self.output_len == 0 {
            return before == after;
        }
        after.buses.len() == self.auxiliary_outputs().len()
            && after.buses.iter().zip(self.auxiliary_outputs()).all(|(bus, port)| {
                bus.channel_layout == port.channel_layout
                    && super::clap_metadata::canonical_port_key(
                        &bus.bus_key,
                        self.output_prefix(),
                        port.native_id,
                    )
            })
    }

    pub(super) fn push(&mut self, port: NativeAudioPort) -> Result<(), &'static str> {
        let index = usize::from(self.input_len);
        let main_present = self.inputs().any(|port| port.is_main);
        let auxiliary_count = index - usize::from(main_present);
        if index >= MAX_PORTS
            || !self.valid_native_id(port.native_id, index)
            || !self.supports_layout(port.channel_layout)
            || (port.is_main && index != 0)
            || (!port.is_main && auxiliary_count >= MAX_PORTS - 1)
            || self.inputs().any(|other| other.native_id == port.native_id)
        {
            return Err("invalid native input proposal port");
        }
        self.inputs[index] = Some(port);
        self.input_len += 1;
        Ok(())
    }
}

impl NativeAudioPortNameRows {
    pub(crate) fn matches(&self, proposal: &NativeAudioPortProposal) -> bool {
        self.rows().len() == proposal.auxiliary_inputs().len()
    }

    pub(super) fn realize(
        &self,
        proposal: &NativeAudioPortProposal,
    ) -> Result<Vec<AudioProcessorPortName>, AudioProcessorHostError> {
        Self::realize_rows(self.rows(), proposal.auxiliary_inputs(), |port| {
            input_key(port.native_id)
        })
    }

    pub(super) fn reservation(proposal: &NativeAudioPortProposal) -> Option<usize> {
        proposal.auxiliary_inputs().try_fold(0usize, |bytes, port| {
            bytes
                .checked_add(size_of::<AudioProcessorPortName>())?
                .checked_add(key_len(proposal.input_prefix(), port.native_id))?
                .checked_add(CLAP_PORT_NAME_BYTES)
        })
    }
}

impl NativePortNameUpdate {
    pub(super) fn push(&mut self, is_input: bool, port: NativeAudioPort, name: &[u8]) {
        if !is_input {
            self.outputs.push_native_name(name);
        } else if port.is_main {
            self.capture_main_input(name);
        } else {
            self.inputs.push_native_name(name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_input_width_fee_matches_actual_plane_owners_in_both_directions() {
        use super::super::clap_audio_port_buffers::{reservation, StagedClapAudioPorts};
        use super::super::NativeAudioPortBufferRequest;
        use crate::{
            AudioProcessorAuxiliaryInputBusContract, AudioProcessorAuxiliaryInputContract,
        };
        let before = AudioProcessorAuxiliaryInputContract {
            buses: vec![
                AudioProcessorAuxiliaryInputBusContract {
                    bus_key: "clap.audio-input.11".into(),
                    channel_layout: AudioChannelLayout::Mono,
                },
                AudioProcessorAuxiliaryInputBusContract {
                    bus_key: "clap.audio-input.7".into(),
                    channel_layout: AudioChannelLayout::Stereo,
                },
            ],
        };
        let cohort = NativeRequestCohort::new(3, NativeAudioReprepareRequest::ClapRestart).unwrap();
        for frames in [1, 4, 64] {
            for next in [AudioChannelLayout::Mono, AudioChannelLayout::Stereo] {
                let mut old =
                    NativeAudioPortProposal::new(cohort, NonZeroU64::new(1).unwrap()).unwrap();
                let mut new = old;
                for p in [&mut old, &mut new] {
                    p.push(NativeAudioPort {
                        native_id: 0,
                        channel_layout: AudioChannelLayout::Stereo,
                        is_main: true,
                    })
                    .unwrap();
                }
                for (id, layout) in [
                    (11, AudioChannelLayout::Mono),
                    (7, AudioChannelLayout::Stereo),
                ] {
                    old.push(NativeAudioPort {
                        native_id: id,
                        channel_layout: layout,
                        is_main: false,
                    })
                    .unwrap();
                    new.push(NativeAudioPort {
                        native_id: id,
                        channel_layout: next,
                        is_main: false,
                    })
                    .unwrap();
                }
                let prepare = |proposal| {
                    StagedClapAudioPorts::prepare(NativeAudioPortBufferRequest {
                        proposal,
                        max_block_frames: frames,
                        buffer_grant_bytes: reservation(&proposal, frames).unwrap(),
                    })
                    .unwrap()
                };
                let a = prepare(old);
                let b = prepare(new);
                assert_eq!(
                    new.native_scratch_bytes(10000, frames, &before, &Default::default()),
                    10000usize
                        .checked_sub(a.receipt.allocated_bytes)
                        .and_then(|n| n.checked_add(b.receipt.allocated_bytes))
                );
                assert!(new
                    .native_scratch_bytes(0, frames, &before, &Default::default())
                    .is_none());
                assert!(new
                    .native_scratch_bytes(10000, usize::MAX, &before, &Default::default())
                    .is_none());
                let mut changed = before.clone();
                changed.buses[0].bus_key = "clap.audio-input.12".into();
                assert!(!new.preserves_input_keys(&changed));
                let mut reordered = before.clone();
                reordered.buses.reverse();
                assert!(!new.preserves_input_keys(&reordered));
            }
        }
    }

    #[test]
    fn auxiliary_input_roster_reservation_tracks_native_rows_and_routes() {
        use super::super::clap_audio_port_buffers::{reservation, StagedClapAudioPorts};
        use super::super::NativeAudioPortBufferRequest;
        use crate::{
            AudioProcessorAuxiliaryInputBusContract, AudioProcessorAuxiliaryInputContract,
        };

        let mut original = proposal();
        original.push(port(0, true)).unwrap();
        original.push(port(11, false)).unwrap();
        let mut expanded = proposal();
        expanded.push(port(0, true)).unwrap();
        expanded
            .push(NativeAudioPort {
                native_id: 19,
                channel_layout: AudioChannelLayout::Mono,
                is_main: false,
            })
            .unwrap();
        expanded.push(port(11, false)).unwrap();
        let original_inputs = AudioProcessorAuxiliaryInputContract {
            buses: vec![AudioProcessorAuxiliaryInputBusContract {
                bus_key: "clap.audio-input.11".into(),
                channel_layout: original.inputs().nth(1).unwrap().channel_layout,
            }],
        };
        let mut expanded_inputs = original_inputs.clone();
        expanded_inputs.buses.insert(
            0,
            AudioProcessorAuxiliaryInputBusContract {
                bus_key: "clap.audio-input.19".into(),
                channel_layout: AudioChannelLayout::Mono,
            },
        );
        for (old, source, next) in [
            (original, &original_inputs, expanded),
            (expanded, &expanded_inputs, original),
        ] {
            let bytes = |proposal| {
                let max_block_frames = 16;
                StagedClapAudioPorts::prepare(NativeAudioPortBufferRequest {
                    proposal,
                    max_block_frames,
                    buffer_grant_bytes: reservation(&proposal, max_block_frames).unwrap(),
                })
                .unwrap()
                .receipt
                .allocated_bytes
            };
            assert_eq!(
                next.native_scratch_bytes(bytes(old), 16, source, &Default::default()),
                Some(bytes(next)),
            );
            assert!(next.retains_input_route("clap.audio-input.11"));
            assert!(!next.retains_input_route("clap.audio-input.0"));
            assert_eq!(
                next.retains_input_route("clap.audio-input.19"),
                next == expanded
            );
        }
    }

    fn proposal() -> NativeAudioPortProposal {
        NativeAudioPortProposal::new(
            NativeRequestCohort::new(1, NativeAudioReprepareRequest::ClapRestart).unwrap(),
            NonZeroU64::new(17).unwrap(),
        )
        .unwrap()
    }

    fn port(id: u32, main: bool) -> NativeAudioPort {
        NativeAudioPort {
            native_id: id,
            channel_layout: AudioChannelLayout::Stereo,
            is_main: main,
        }
    }

    #[test]
    fn native_ids_roles_and_bounded_prefix_are_preserved() {
        for main in [false, true] {
            let mut proposal = proposal();
            if main {
                proposal.push(port(0, true)).unwrap();
            }
            for id in 1..=31 {
                proposal.push(port(id, false)).unwrap();
            }
            let before = proposal;
            assert!(proposal.push(port(32, false)).is_err());
            assert_eq!(proposal, before);
            assert_eq!(proposal.inputs().len(), 31 + usize::from(main));
            assert_eq!(
                proposal.inputs().filter(|port| port.is_main).count(),
                usize::from(main)
            );
        }
    }

    #[test]
    fn invalid_rows_and_non_clap_or_exhausted_cohorts_cannot_be_issued() {
        let mut proposal = proposal();
        proposal.push(port(7, false)).unwrap();
        let before = proposal;
        for invalid in [
            port(7, false),
            port(11, true),
            port(u32::MAX, false),
            NativeAudioPort {
                channel_layout: AudioChannelLayout::discrete(2).unwrap(),
                ..port(12, false)
            },
        ] {
            assert!(proposal.push(invalid).is_err());
            assert_eq!(proposal, before);
        }
        for (serial, request) in [
            (1, NativeAudioReprepareRequest::Vst3Restart { flags: 8 }),
            (u32::MAX, NativeAudioReprepareRequest::ClapRestart),
        ] {
            let cohort = NativeRequestCohort::new(serial, request).unwrap();
            assert!(NativeAudioPortProposal::new(cohort, NonZeroU64::new(1).unwrap()).is_err());
        }
    }

    #[test]
    fn an_input_observation_cannot_issue_a_configuration_seed_or_unblock_dsp() {
        use super::super::native_configuration_control::NativeConfigurationPhase;
        let proposal = proposal();
        let phase = NativeConfigurationPhase::AudioPortsProposed(proposal);
        assert_eq!(
            phase.blocked_request(),
            Some(proposal.observed_cohort.request)
        );
        assert_eq!(phase.ready_token(), None);
        assert_eq!(phase.seed_ticket(), None);
    }
}
