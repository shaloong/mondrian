//! CLAP prepares fresh DSP continuity through the actual retained object.
//! The selected author prefix is acknowledged only after root installation.

use super::*;
use crate::{
    NativeAudioAuthorDeliveryState as Delivery, NativeAudioAuthorObservation,
    NativeAudioAuthorSourceStatus, NativeAudioAuthorStateEntryOutcome as Outcome,
    NativeAudioAuthorStateEntryReceipt as Receipt, NativeAudioAuthorStateEntryRefusal as Refusal,
    NativeAudioAuthorStateEntryRequest as Request, NativeAudioAuthorStateEntrySource as Source,
    NativeAudioReenteredAuthorAcknowledgement,
};
use sha2::{Digest, Sha256};
use std::io::{self, Write};

pub(super) struct PreparedClapAuthorEntry {
    receipt: Receipt,
    acknowledgement_pending: bool,
}

impl PreparedClapAuthorEntry {
    pub(super) fn awaiting_ack(&self) -> bool {
        self.acknowledgement_pending
    }

    /// The receipt remains responsible for the first signal coordinate, but
    /// a published and acknowledged state permits idle native controls.
    pub(super) fn installed(&self, binding: Option<crate::NativeAudioObjectBindReceipt>) -> bool {
        !self.acknowledgement_pending
            && binding.is_some_and(|binding| {
                binding.object() == self.receipt.object
                    && binding.binding() != self.receipt.source_binding.binding
            })
    }

    pub(super) fn delivery(&self) -> Delivery {
        match self.receipt.source {
            Source::SelectedTerminal { revision } if self.acknowledgement_pending => {
                Delivery::AwaitingAcknowledgement {
                    binding: self.receipt.source_binding,
                    revision: revision.get(),
                    request_cohort: None,
                }
            }
            _ => Delivery::Preserved,
        }
    }
}

/// Verify an actual native save against the request without allocating another
/// state buffer, including plugins that write the stream in multiple chunks.
struct StateComparison<'a> {
    expected: &'a [u8],
    written: usize,
    mismatch: bool,
}

impl Write for StateComparison<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.expected.get(self.written..).is_some_and(|rest| rest.starts_with(bytes)) {
            self.written += bytes.len();
            Ok(bytes.len())
        } else {
            self.mismatch = true;
            Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "CLAP restore state differs",
            ))
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl ClapWorker {
    fn state_entry_source_ready(&self, request: &Request<'_>) -> bool {
        if !self.native_editor_binding_matches(request.binding)
            || self.processor.is_none()
            || !matches!(
                self.configuration_phase,
                super::super::native_configuration_control::NativeConfigurationPhase::Admitted
            )
        {
            return false;
        }
        let pending = self.pending_reprepare();
        if pending.is_some()
            && !(matches!(request.source, Source::SelectedTerminal { .. })
                && matches!(pending, Some(crate::NativeObservedRequest::Cohort(cohort))
                    if cohort.request == mondrian_core::NativeAudioReprepareRequest::ClapRestart && !cohort.exhausted()))
        {
            return false;
        }
        match request.source {
            Source::SelectedTerminal { .. } => self.retained_state_entry_prefix_matches(request),
            Source::CanonicalPeer { revision } => {
                let status = self.author_source_status();
                status.closed_empty()
                    && status.revision() == revision
                    && self.native_author_delivery.is_none()
            }
        }
    }

    fn restored_configuration_matches(&mut self, configuration: &[u8]) -> bool {
        let handle = self.instance.plugin_handle();
        let Some(state) = ClapProjectState::query(&handle) else {
            return false;
        };
        let mut comparison = StateComparison {
            expected: configuration,
            written: 0,
            mismatch: false,
        };
        state.save(&handle, &mut comparison).is_ok()
            && !comparison.mismatch
            && comparison.written == configuration.len()
    }

    pub(super) fn prepare_clap_author_state_entry(
        &mut self,
        request: Request<'_>,
    ) -> Result<Outcome, AudioProcessorHostError> {
        if request.format != super::super::NativeConfigurationFormat::ClapState
            || request.configuration.len() > crate::NATIVE_AUDIO_AUTHOR_CONFIGURATION_BYTES
        {
            return Ok(Outcome::Refused(Refusal::ConfigurationRejected));
        }
        let digest = Sha256::digest(request.configuration).into();
        if let Some(prepared) = &self.prepared_author_entry {
            let receipt = prepared.receipt;
            if receipt.source_binding == request.binding
                && receipt.source == request.source
                && receipt.configuration_sha256 == digest
                && receipt.configuration_bytes == request.configuration.len()
                && self.configuration_seed.as_deref() == Some(request.configuration)
                && self.native_object == receipt.object
            {
                return Ok(
                    if self.author_source_status().closed_empty()
                        && self.pending_reprepare().is_none()
                    {
                        Outcome::Prepared(receipt)
                    } else {
                        Outcome::Refused(Refusal::SourcePending)
                    },
                );
            }
            // Further native edits may arrive while Playback is stopped,
            // before the previous installed state ever produces a sample.
            // Keep the old first-signal receipt until a new preparation succeeds.
            if !prepared.installed(self.native_binding) {
                return Ok(Outcome::Refused(Refusal::DeliveryChanged));
            }
        }
        let Some(profile) = self.native_lane else {
            return Ok(Outcome::Refused(Refusal::UnsupportedAdapter));
        };
        if self.note_inputs.is_some() || self.generated_note_outputs.is_some() {
            return Ok(Outcome::Refused(Refusal::UnsupportedAdapter));
        }
        if !self.native_editor_binding_matches(request.binding) {
            return Ok(Outcome::Refused(Refusal::OwnerChanged));
        }
        if !self.state_entry_source_ready(&request) {
            return Ok(Outcome::Refused(Refusal::SourcePending));
        }

        let selected = matches!(request.source, Source::SelectedTerminal { .. });
        let mut seed = Vec::new();
        if !selected {
            // The selected source already owns its retained configuration;
            // only a peer needs a new allocation for its future state seed.
            profile.admit_control_overlap(crate::NativeWorkerControlOverlapLayout {
                decoded_input: crate::NativeHostBufferLayout { bytes: 0, alignment: 1 },
                reply_storage: crate::NativeHostBufferLayout { bytes: 0, alignment: 1 },
                staged_seed: crate::NativeHostBufferLayout {
                    bytes: request.configuration.len(),
                    alignment: 1,
                },
            })?;
            seed.try_reserve_exact(request.configuration.len())
                .map_err(|_| unavailable("CLAP author state allocation failed"))?;
            profile.admit_control_overlap(crate::NativeWorkerControlOverlapLayout {
                decoded_input: crate::NativeHostBufferLayout { bytes: 0, alignment: 1 },
                reply_storage: crate::NativeHostBufferLayout { bytes: 0, alignment: 1 },
                staged_seed: crate::NativeHostBufferLayout { bytes: seed.capacity(), alignment: 1 },
            })?;
            if seed.capacity() > crate::NATIVE_AUDIO_AUTHOR_CONFIGURATION_BYTES {
                return Ok(Outcome::Refused(Refusal::ConfigurationRejected));
            }
            seed.extend_from_slice(request.configuration);
        }
        match self.close_native_audio_editor(request.binding)? {
            crate::NativeAudioEditorOutcome::Closed { .. } => {}
            crate::NativeAudioEditorOutcome::ClosePending { .. } => {
                return Ok(Outcome::Refused(Refusal::EditorCleanupPending));
            }
            _ => return Ok(Outcome::Refused(Refusal::OwnerChanged)),
        }
        if !self.state_entry_source_ready(&request) {
            return Ok(Outcome::Refused(Refusal::SourcePending));
        }
        if selected {
            seed = match self.prepare_terminal_state_seed(&request) {
                Ok(seed) => seed,
                Err(reason) => return Ok(Outcome::Refused(reason)),
            };
        }
        // From this point a failure leaves the worker unavailable. Never
        // advertise restored state after only a subset of the native calls.
        self.restore_author_dsp_state(request.configuration, selected)?;
        self.configuration_seed = Some(seed);
        self.parameter_observation_revision = None;
        self.last_end = None;
        self.fresh_activation_available = false;
        self.activity = ClapProcessingActivity::Running;
        self.steady_sample = 0;
        let receipt = Receipt {
            source_binding: request.binding,
            source: request.source,
            format: request.format,
            object: self.native_object,
            configuration_sha256: digest,
            configuration_bytes: request.configuration.len(),
            contract: self.contract,
            observed_tail: self.native_tail,
        };
        self.prepared_author_entry =
            Some(PreparedClapAuthorEntry { receipt, acknowledgement_pending: selected });
        Ok(Outcome::Prepared(receipt))
    }

    fn restore_author_dsp_state(
        &mut self,
        configuration: &[u8],
        selected: bool,
    ) -> Result<(), AudioProcessorHostError> {
        let mut processor =
            self.processor.take().ok_or_else(|| unavailable("CLAP processor closed"))?;
        {
            let _audio_role = self.shared.enter_audio_thread();
            processor.ensure_processing_stopped();
        }
        drop(processor);
        deactivate_clap(&mut self.instance).map_err(|error| {
            unavailable(format!("CLAP author state deactivation failed: {error}"))
        })?;
        if !selected {
            let handle = self.instance.plugin_handle();
            let extension = ClapProjectState::query(&handle)
                .ok_or_else(|| unavailable("CLAP author state extension unavailable"))?;
            let mut reader = configuration;
            extension.load(&handle, &mut reader).map_err(|error| {
                unavailable(format!("CLAP author state restore failed: {error}"))
            })?;
        }
        self.shared.service_callbacks(&mut self.instance)?;
        configure_render_mode(&self.instance.plugin_handle(), self.render.processing_mode)?;
        self.shared.service_callbacks(&mut self.instance)?;
        let flushed = super::super::clap_main_services::flush_cold_parameter_notifications(
            &mut self.instance,
            &mut self.output_events,
        )?;
        self.shared.service_callbacks(&mut self.instance)?;
        let mut scratch = super::super::clap_metadata::MetadataScanScratch::new();
        if !super::super::clap_metadata::revalidate_parameter_structure(
            &self.instance.plugin_handle(),
            &self.expected_parameters,
            &mut scratch,
        )? {
            return Err(invalid("CLAP author state changed the parameter contract"));
        }
        let observed = self.shared.parameter_source.snapshot();
        if observed.pending_controls != 0
            && (!self.restored_configuration_matches(configuration)
                || self.shared.parameter_source.snapshot() != observed
                || !self.instance.access_handler(|main| {
                    main.acknowledge_verified_restore_notifications(observed, flushed)
                }))
        {
            return Err(unavailable(
                "CLAP author state restore notifications are unresolved",
            ));
        }
        if !self.author_source_status().closed_empty() {
            return Err(unavailable(
                "CLAP author state source not closed after restore",
            ));
        }
        let restart = self.shared.restart_cohort();
        let (port_revision, installed) =
            super::super::clap_main_services::scan_audio_port_revision(
                &mut self.instance,
                |handle| {
                    super::super::clap_metadata::inspect_audio_port_configuration(
                        handle,
                        self.render.channel_layout,
                        self.main_audio_input,
                        &self.auxiliary_inputs,
                        self.main_audio_output_id,
                        &self.auxiliary_outputs,
                        &mut scratch,
                        |_, _, _| {},
                    )
                },
            )?;
        if !installed.main
            || !installed.auxiliary_inputs
            || !installed.auxiliary_outputs
            || installed.lane_orders != self.lane_orders
        {
            return Err(invalid("CLAP author state changed the audio port contract"));
        }
        let activation = PluginAudioConfiguration {
            sample_rate: f64::from(self.render.sample_rate),
            min_frames_count: 1,
            max_frames_count: u32::try_from(self.render.max_block_frames)
                .map_err(|_| invalid("CLAP author state frame extent exceeds u32"))?,
        };
        let (mut processor, latency) = activate_clap(
            &mut self.instance,
            activation,
            port_revision,
            "CLAP author state activation",
        )?;
        let tail = {
            let _audio_role = self.shared.enter_audio_thread();
            processor.reset();
            match processor
                .plugin_handle()
                .get_extension::<PluginTail>()
                .map(|extension| extension.get(&processor.plugin_handle()))
                .unwrap_or(TailLength::Finite(0))
            {
                TailLength::Finite(0) => crate::AudioProcessorTail::None,
                TailLength::Finite(frames) => crate::AudioProcessorTail::Finite(frames as usize),
                TailLength::Infinite => crate::AudioProcessorTail::Infinite,
            }
        };
        self.processor = Some(processor);
        self.native_tail = tail;
        if latency as usize != self.contract.algorithmic_latency_frames() {
            return Err(invalid(
                "CLAP author state changed latency and requires a new schedule",
            ));
        }
        self.shared.service_callbacks(&mut self.instance)?;
        if restart.pending() && !self.shared.retire_restart_cohort(restart) {
            return Err(unavailable(
                "CLAP author state restart changed during activation",
            ));
        }
        if self.pending_reprepare().is_some() || !self.author_source_status().closed_empty() {
            return Err(unavailable("CLAP author state restore did not settle"));
        }
        Ok(())
    }

    pub(super) fn acknowledge_reentered_clap_author(
        &mut self,
        ack: NativeAudioReenteredAuthorAcknowledgement,
        source: NativeAudioAuthorSourceStatus,
    ) -> NativeAudioAuthorObservation {
        let refusal = NativeAudioAuthorObservation {
            source,
            delivery: Delivery::Refused(crate::NativeAudioAuthorRefusal::StaleDelivery),
        };
        if !self.native_editor_binding_matches(ack.installed_binding)
            || ack.installed_binding.binding == ack.preparation.source_binding.binding
            || !source.closed_empty()
            || self.pending_reprepare().is_some()
        {
            return refusal;
        }
        let Some(entry) = self.prepared_author_entry.as_mut() else {
            return refusal;
        };
        if entry.receipt != ack.preparation || !entry.acknowledgement_pending {
            return refusal;
        }
        entry.acknowledgement_pending = false;
        NativeAudioAuthorObservation {
            source,
            delivery: Delivery::ReenteredAcknowledged(ack),
        }
    }

    pub(super) fn enter_prepared_clap_author_state(
        &mut self,
        start_sample: i64,
    ) -> Result<bool, AudioProcessorHostError> {
        let Some(entry) = self.prepared_author_entry.as_ref() else {
            return Ok(false);
        };
        if !entry.installed(self.native_binding)
            || self.native_object != entry.receipt.object
            || !self.author_source_status().closed_empty()
            || self.pending_reprepare().is_some()
        {
            return Err(unavailable(
                "CLAP author state entry is not installed and acknowledged",
            ));
        }
        self.prepared_author_entry = None;
        self.last_end = Some(start_sample);
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_comparison_accepts_chunked_exact_bytes_and_latches_mismatch() {
        let mut comparison = StateComparison {
            expected: b"saved data",
            written: 0,
            mismatch: false,
        };
        comparison.write_all(b"saved ").unwrap();
        comparison.write_all(b"data").unwrap();
        assert_eq!(comparison.written, comparison.expected.len());
        assert!(!comparison.mismatch);
        assert!(comparison.write_all(b"suffix").is_err());
        assert!(comparison.mismatch);
    }
}
