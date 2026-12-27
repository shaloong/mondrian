use super::vst3_processing_metadata::Vst3EventBusContractV1;
use crate::{AudioProcessorHostError, AUDIO_NOTE_INPUT_PORTS};
use std::sync::Mutex;
use vst3_host::{midi::NoteExpressionType, Plugin};

pub(crate) type TuningChannels = [u16; AUDIO_NOTE_INPUT_PORTS];

#[derive(Clone, Copy)]
struct DeclaredRange {
    min: f64,
    max: f64,
}

/// Prepared by the restored instance's control owner. DSP holds an immutable
/// borrow and only compares the generation from that instance's handler.
pub(super) struct PreparedTuning {
    revision: Option<u64>,
    ranges: [[Option<DeclaredRange>; 16]; AUDIO_NOTE_INPUT_PORTS],
}

impl PreparedTuning {
    pub(super) const EMPTY: Self = Self {
        revision: None,
        ranges: [[None; 16]; AUDIO_NOTE_INPUT_PORTS],
    };

    pub(super) fn observe(
        plugin: &Plugin,
        topology: &Vst3EventBusContractV1,
    ) -> Result<Self, AudioProcessorHostError> {
        Self::observe_controller(
            topology,
            || plugin.note_expression_revision(),
            |bus, channel| plugin.note_expressions_for(bus, channel),
        )
    }

    pub(super) fn observe_live(
        editor: &vst3_host::plugin::PluginEditorControl<'_>,
        topology: &Vst3EventBusContractV1,
    ) -> Result<Self, AudioProcessorHostError> {
        Self::observe_controller(
            topology,
            || editor.note_expression_revision(),
            |bus, channel| editor.note_expressions_for(bus, channel),
        )
    }

    fn observe_controller(
        topology: &Vst3EventBusContractV1,
        read_revision: impl Fn() -> vst3_host::Result<Option<u64>>,
        read_channel: impl Fn(i32, i16) -> vst3_host::Result<Vec<vst3_host::midi::NoteExpressionInfo>>,
    ) -> Result<Self, AudioProcessorHostError> {
        topology.validate()?;
        let revision = || {
            read_revision()
                .map_err(|error| invalid(format!("VST3 Note Expression revision failed: {error}")))
        };
        let begin = revision()?;
        let mut result = Self { revision: begin, ..Self::EMPTY };
        for input in topology.inputs.as_slice().iter().filter(|bus| bus.host_active) {
            let bus = input.native_index;
            for channel in 0..input.channel_count.min(16) as u8 {
                if let Some(tuning) = read_channel(i32::from(bus), i16::from(channel))
                    .map_err(|error| invalid(format!("VST3 tuning declaration failed: {error}")))?
                    .into_iter()
                    .find(|entry| entry.kind == NoteExpressionType::Tuning)
                {
                    result.ranges[usize::from(bus)][usize::from(channel)] =
                        Some(DeclaredRange { min: tuning.min, max: tuning.max });
                }
            }
        }
        if revision()? != begin {
            return Err(invalid(
                "VST3 tuning declarations changed during preparation",
            ));
        }
        if begin.is_none() && result.channels() != [0; AUDIO_NOTE_INPUT_PORTS] {
            return Err(invalid(
                "VST3 tuning declaration has no owning controller revision",
            ));
        }
        Ok(result)
    }

    pub(super) fn channels(&self) -> TuningChannels {
        std::array::from_fn(|index| {
            self.ranges[index].iter().enumerate().fold(0, |mask, (channel, range)| {
                mask | (u16::from(range.is_some()) << channel)
            })
        })
    }

    pub(super) fn revision(&self) -> Option<u64> {
        self.revision
    }

    pub(super) fn normalize(
        &self,
        revision: Option<u64>,
        bus: u16,
        channel: u8,
        semitones: f64,
    ) -> Result<f64, AudioProcessorHostError> {
        if self.revision.is_none() || self.revision != revision {
            return Err(invalid("VST3 tuning declaration is no longer current"));
        }
        let range = self
            .ranges
            .get(usize::from(bus))
            .and_then(|channels| channels.get(usize::from(channel)))
            .copied()
            .flatten()
            .ok_or_else(|| invalid("VST3 tuning is unavailable on the prepared channel"))?;
        // Steinberg's standard Tuning ID uses a fixed full range of ±120 semitones.
        let value = semitones / 240.0 + 0.5;
        if !(range.min..=range.max).contains(&value) {
            return Err(invalid("VST3 tuning is outside the declared range"));
        }
        Ok(value)
    }
}

/// One replaceable controller publication. Both roles use try_lock and never
/// wait. No SDK call or range validation runs while the slot is held.
#[derive(Default)]
pub(super) struct TuningUpdateSlot {
    pending: Mutex<Option<PreparedTuning>>,
}

impl TuningUpdateSlot {
    pub(super) fn try_publish(&self, tuning: PreparedTuning) -> bool {
        let Ok(mut pending) = self.pending.try_lock() else {
            return false;
        };
        *pending = Some(tuning);
        true
    }

    pub(super) fn take(&self) -> Option<PreparedTuning> {
        self.pending.try_lock().ok()?.take()
    }

    pub(super) fn clear(&mut self) {
        *self.pending.get_mut().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }
}

pub(super) fn validate_channels(
    topology: &Vst3EventBusContractV1,
    masks: &TuningChannels,
) -> Result<(), AudioProcessorHostError> {
    for (index, &mask) in masks.iter().enumerate() {
        if mask != 0
            && !topology.inputs.as_slice().get(index).is_some_and(|bus| {
                bus.host_active && (u32::from(mask) >> bus.channel_count.min(16)) == 0
            })
        {
            return Err(invalid(
                "VST3 tuning channels exceed the active event bus declaration",
            ));
        }
    }
    Ok(())
}

pub(crate) fn validate_port_masks(
    contract: &crate::AudioProcessorNoteInputContract,
    masks: &TuningChannels,
) -> Result<(), AudioProcessorHostError> {
    contract.validate()?;
    if contract.ports.is_empty() {
        return Err(invalid("VST3 tuning restart has no prepared Note input"));
    }
    let mut unmatched = *masks;
    for port in &contract.ports {
        let mask = &mut unmatched[usize::from(port.native_index)];
        if port.completion != crate::AudioNoteCompletionPolicy::SuccessfulOffBlock
            || u32::from(*mask) >> port.channel_count != 0
        {
            return Err(invalid(
                "VST3 tuning restart exceeds the prepared Note port",
            ));
        }
        *mask = 0;
    }
    if unmatched != [0; AUDIO_NOTE_INPUT_PORTS] {
        return Err(invalid(
            "VST3 tuning restart addresses an unprepared Note port",
        ));
    }
    Ok(())
}

/// Uses masks already validated against this immutable port roster.
pub(crate) fn install_validated_port_masks(
    contract: &mut crate::AudioProcessorNoteInputContract,
    masks: &TuningChannels,
) {
    for port in &mut contract.ports {
        port.tuning_channels = masks[usize::from(port.native_index)];
    }
}

pub(super) fn matches_tuning_replacement(
    before: &crate::AudioProcessorNoteInputContract,
    after: &crate::AudioProcessorNoteInputContract,
    masks: &TuningChannels,
) -> bool {
    validate_port_masks(before, masks).is_ok()
        && before.limits == after.limits
        && before.ports.len() == after.ports.len()
        && after.validate().is_ok()
        && before.ports.iter().zip(&after.ports).all(|(old, new)| {
            new.tuning_channels == masks[usize::from(new.native_index)]
                && old.native_index == new.native_index
                && old.native_id == new.native_id
                && old.port_key == new.port_key
                && old.channel_count == new.channel_count
                && old.completion == new.completion
                && old.supports_pressure == new.supports_pressure
                && old.supports_choke == new.supports_choke
                && old.channel_input == new.channel_input
        })
}

fn invalid(detail: impl Into<String>) -> AudioProcessorHostError {
    AudioProcessorHostError::InvalidContract(detail.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latest_complete_update_replaces_pending_value_without_waiting() {
        let slot = TuningUpdateSlot::default();
        let snapshot =
            |revision| PreparedTuning { revision: Some(revision), ..PreparedTuning::EMPTY };
        assert!(slot.try_publish(snapshot(1)));
        let occupied = slot.pending.lock().unwrap();
        assert!(!slot.try_publish(snapshot(2)));
        assert!(slot.take().is_none());
        drop(occupied);
        assert!(slot.try_publish(snapshot(2)));
        assert_eq!(slot.take().unwrap().revision(), Some(2));
        assert!(slot.take().is_none());
    }

    #[test]
    fn normalizes_only_the_declared_channel_range_and_current_revision() {
        let mut tuning = PreparedTuning { revision: Some(7), ..PreparedTuning::EMPTY };
        tuning.ranges[3][1] = Some(DeclaredRange { min: 0.45, max: 0.55 });
        assert_eq!(tuning.channels()[3], 1 << 1);
        assert_eq!(tuning.normalize(Some(7), 3, 1, 0.0).unwrap(), 0.5);
        assert_eq!(tuning.normalize(Some(7), 3, 1, 12.0).unwrap(), 0.55);
        assert_eq!(tuning.normalize(Some(7), 3, 1, -12.0).unwrap(), 0.45);
        for semitones in [-13.0, 13.0, f64::NAN] {
            assert!(tuning.normalize(Some(7), 3, 1, semitones).is_err());
        }
        assert!(tuning.normalize(Some(8), 3, 1, 0.0).is_err());
        assert!(tuning.normalize(Some(7), 3, 0, 0.0).is_err());
        assert!(tuning.normalize(Some(7), 0, 1, 0.0).is_err());
    }

    #[test]
    #[ignore = "requires the Steinberg SDK Note Expression Synth reference binary"]
    fn product_vst3_tuning_reads_live_range_and_refuses_a_stale_generation() {
        let path = std::env::var_os("MONDRIAN_VST3_NOTE_EXPRESSION_TEST_PLUGIN")
            .expect("provide the SDK Note Expression Synth bundle path");
        let mut host = vst3_host::Vst3Host::builder()
            .with_process_isolation(false)
            .plugin_interfaces(super::super::vst3_worker::product_plugin_interfaces())
            .build()
            .unwrap();
        let mut plugin = host
            .load_plugin_class(
                std::path::Path::new(&path),
                "6EE65CD1B83A4AF480AA7929AEA6B8A0",
            )
            .unwrap();
        let tuning_mode = plugin.find_parameter("Tuning Range").unwrap();
        plugin.set_parameter(tuning_mode.id, 0.0).unwrap();
        let topology = Vst3EventBusContractV1::observe(&plugin).unwrap();
        let wide = PreparedTuning::observe(&plugin, &topology).unwrap();
        let rev = plugin.note_expression_revision().unwrap();
        assert_eq!(wide.channels()[0] & 1, 1);
        assert_eq!(wide.normalize(rev, 0, 0, 7.0).unwrap(), 0.5 + 7.0 / 240.0);

        plugin.set_parameter(tuning_mode.id, 1.0).unwrap();
        let changed = plugin.note_expression_revision().unwrap();
        assert_ne!(changed, rev);
        assert!(wide.normalize(changed, 0, 0, 0.0).is_err());
        let narrow = PreparedTuning::observe(&plugin, &topology).unwrap();
        assert_eq!(narrow.channels(), wide.channels());
        assert!(narrow.normalize(changed, 0, 0, 7.0).is_err());
        assert_eq!(narrow.normalize(changed, 0, 0, 0.0).unwrap(), 0.5);
    }
}
