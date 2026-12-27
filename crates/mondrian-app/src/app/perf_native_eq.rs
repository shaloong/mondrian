//! Published 4K EQ 2 controls shared by the physical and archive gates.
use super::*;
use crate::app::product_action::{AudioNativeEditorPayload, AudioProductAction, ProductAction};
use mondrian_audio::{
    AudioProcessingMode, AudioProcessorResolver, AudioRenderContract,
    DiscoveredClapAudioProcessorSpecResolver, DiscoveredVst3AudioProcessorSpecResolver,
    IsolatedAudioProcessorResolver,
};
use mondrian_core::{AudioChannelLayout, AuthoringTimeDomain, DomainTime, ParameterId};
use mondrian_timeline::{
    audio::AudioProcessorInstance, AudioChannelStripOwner, AudioChannelStripRack,
    AudioProcessorRackAddress,
};

pub(super) fn eq_test_material(key: &str) -> anyhow::Result<PathBuf> {
    std::env::var_os(key)
        .map(PathBuf::from)
        .with_context(|| format!("{key} is required"))
}

pub(super) fn eq_contract() -> AudioRenderContract {
    AudioRenderContract {
        sample_rate: 48_000,
        channel_layout: AudioChannelLayout::Stereo,
        max_block_frames: crate::app::audio_rendering::MAX_AUDIO_RENDER_BLOCK_FRAMES,
        processing_mode: AudioProcessingMode::Realtime,
        processor_session_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
        public_output_lookahead_budget_frames:
            AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
        compensation_delay_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
    }
}

pub(super) struct PublishedEq {
    pub(super) instance: AudioProcessorInstance,
    pub(super) resolver: Arc<dyn AudioProcessorResolver>,
    pub(super) oversampling: ParameterId,
}

impl PublishedEq {
    pub(super) fn clap() -> anyhow::Result<Self> {
        let catalog = Arc::new(DiscoveredClapAudioProcessorSpecResolver::discover(
            eq_test_material("MONDRIAN_CLAP_TEST_HELPER")?,
            [eq_test_material("MONDRIAN_DUSK_EQ_CLAP")?],
        )?);
        let [descriptor]: [_; 1] = catalog
            .descriptors()
            .try_into()
            .map_err(|_| anyhow::anyhow!("expected one Dusk Audio plugin"))?;
        anyhow::ensure!(
            descriptor.name.contains("4K EQ") && descriptor.version.as_deref() == Some("1.0.6"),
            "{descriptor:?}"
        );
        let instance = catalog.create_instance(&descriptor.plugin_id, eq_contract(), None)?;
        Self::new(
            instance,
            Arc::new(IsolatedAudioProcessorResolver::new(catalog)),
        )
    }

    pub(super) fn vst3() -> anyhow::Result<Self> {
        let catalog = Arc::new(DiscoveredVst3AudioProcessorSpecResolver::discover(
            eq_test_material("MONDRIAN_VST3_TEST_HELPER")?,
            [eq_test_material("MONDRIAN_DUSK_EQ_VST3")?],
        )?);
        let descriptors = catalog.descriptors();
        let [descriptor] = descriptors.as_slice() else {
            anyhow::bail!("expected one published VST3 plugin class");
        };
        anyhow::ensure!(
            descriptor.name == "4K EQ 2" && descriptor.version.as_deref() == Some("1.0.6"),
            "{descriptor:?}"
        );
        let instance = catalog.create_instance(&descriptor.class_id, eq_contract(), None)?;
        Self::new(
            instance,
            Arc::new(IsolatedAudioProcessorResolver::new(catalog)),
        )
    }

    fn new(
        instance: AudioProcessorInstance,
        resolver: Arc<dyn AudioProcessorResolver>,
    ) -> anyhow::Result<Self> {
        let oversampling = instance
            .parameters
            .iter()
            .find_map(|(id, parameter)| {
                (parameter.ui.display_name.as_deref() == Some("Oversampling")).then(|| id.clone())
            })
            .context("published Oversampling parameter")?;
        Ok(Self { instance, resolver, oversampling })
    }

    pub(super) fn verify_archive(self) -> anyhow::Result<()> {
        let _guard = perf_lock().lock().expect("perf lock poisoned");
        let media = eq_test_material("MONDRIAN_AUDIO_EXTERNAL_MEDIA_PATH")?;
        // Use each format's own author range. The middle step distinguishes
        // CLAP plain values from VST3 normalized controller coordinates.
        let numeric = self.instance.parameters[&self.oversampling]
            .schema
            .numeric
            .as_ref()
            .context("published Oversampling range")?;
        anyhow::ensure!(numeric.len() == 1);
        let range = numeric[0].hard_range;
        for (position, label) in [(0.0, "1x"), (0.5, "2x"), (1.0, "4x")] {
            let value = range.value_at_normalized_position(position).context("invalid EQ range")?;
            let mut instance = self.instance.clone();
            instance.set_parameter_automation(mondrian_core::ExactAutomationCurve::new(
                self.oversampling.clone(),
                value,
            )?)?;
            let files = tempfile::tempdir()?;
            let mut original = build_professional_cpal_av_state(
                files.path(),
                &media,
                probe_media_info(&media)?,
                60,
                Some(NativeCpalSmokeProcessor {
                    instance,
                    resolver: self.resolver.clone(),
                    startup_reprepare: None,
                    note: None,
                    playback_loop: None,
                }),
            )?;
            if let Err(error) = self.verify_step(&mut original, files.path(), value, label) {
                anyhow::ensure!(original
                    .shutdown_audio_playback_and_wait()
                    .all_workers_terminated());
                return Err(error.context(format!("published Oversampling {label}")));
            }
        }
        Ok(())
    }

    fn verify_step(
        &self,
        original: &mut AppState,
        root: &Path,
        value: f64,
        label: &str,
    ) -> anyhow::Result<()> {
        let processor_id = self.instance.id;
        let parameter = &self.oversampling;
        let (previous, expected) =
            observe_eq_archive_editor(original, processor_id, parameter, None)?;
        anyhow::ensure!(
            expected.display.as_deref() == Some(label)
                && expected.author_value_bits == Some(value.to_bits()),
            "authored {value}, received {expected:?}"
        );
        // This release ships at 4x. CLAP applies a different cold override on
        // first process, while VST3 negotiates it during static preparation.
        let restart = (matches!(
            self.instance.definition,
            mondrian_timeline::audio::AudioProcessorDefinitionRef::Clap { .. }
        ) && label != "4x")
            .then_some(mondrian_core::NativeAudioReprepareRequest::ClapRestart);
        verify_published_eq_archive(
            original,
            root,
            self.resolver.clone(),
            processor_id,
            restart,
            |fresh| {
                anyhow::ensure!(fresh
                    .native_audio_parameter_presentation(&previous, parameter)
                    .is_none());
                let (_, current) =
                    observe_eq_archive_editor(fresh, processor_id, parameter, Some(&previous))?;
                anyhow::ensure!(
                    current.display == expected.display
                        && current.value_bits == expected.value_bits
                        && current.author_value_bits == expected.author_value_bits,
                    "{expected:?} -> {current:?}"
                );
                anyhow::ensure!(fresh
                    .native_audio_parameter_presentation(&previous, parameter)
                    .is_none());
                Ok(())
            },
        )?;
        println!("Reopened published Oversampling: {label}, author={value}, PCM matched");
        Ok(())
    }
}

fn observe_eq_archive_editor(
    state: &mut AppState,
    processor_id: mondrian_core::AudioProcessorInstanceId,
    parameter: &mondrian_core::ParameterId,
    previous: Option<&AudioNativeEditorPayload>,
) -> anyhow::Result<(
    AudioNativeEditorPayload,
    mondrian_core::NativeAudioParameterFact,
)> {
    let sequence = state.active_sequence().context("stopped EQ Sequence")?;
    let output = &sequence.audio_program.outputs[0];
    let instance = output
        .strip
        .pre_fader
        .processors
        .iter()
        .find(|processor| processor.id == processor_id)
        .context("EQ rack instance")?;
    let payload = AudioNativeEditorPayload {
        session_id: state.authoring_session_id().context("active EQ session")?,
        sequence_id: sequence.id,
        address: AudioProcessorRackAddress::ChannelStrip {
            owner: AudioChannelStripOwner::ProgramOutput { output_id: output.id },
            rack: AudioChannelStripRack::PreFader,
        },
        occurrence: None,
        processor_id,
        definition: instance.definition.clone(),
        sequence_time: DomainTime::new(
            AuthoringTimeDomain::Sequence(sequence.id),
            TimelineTime::ZERO,
        ),
        open: true,
    };
    state.synchronize_playback_authoring_binding()?;
    anyhow::ensure!(state.native_audio_parameter_presentation(&payload, parameter).is_none());
    state.dispatch_product_action(ProductAction::Audio(AudioProductAction::NativeEditor(
        payload.clone(),
    )))?;
    let deadline = Instant::now() + Duration::from_secs(15);
    let fact = loop {
        state.pump_audio_output()?;
        if state.native_audio_editor_surface_state(&payload) == (true, false)
            && let Some(fact) = state.native_audio_parameter_presentation(&payload, parameter)
        {
            anyhow::ensure!(matches!(
                fact.origin,
                mondrian_core::NativeAudioParameterObservationOrigin::MainQuery { .. }
            ));
            break fact.clone();
        }
        anyhow::ensure!(
            Instant::now() < deadline,
            "published EQ editor produced no current controller fact"
        );
        std::thread::sleep(Duration::from_millis(2));
    };
    // Check while a fresh presentation actually exists. Before attach and
    // after close even a lookup that ignores session identity can return None.
    if let Some(previous) = previous {
        anyhow::ensure!(state.native_audio_parameter_presentation(previous, parameter).is_none());
    }
    let mut close = payload.clone();
    close.open = false;
    state.dispatch_product_action(ProductAction::Audio(AudioProductAction::NativeEditor(
        close,
    )))?;
    let deadline = Instant::now() + Duration::from_secs(15);
    while state.native_audio_editor_surface_state(&payload) != (false, false) {
        state.pump_audio_output()?;
        anyhow::ensure!(
            Instant::now() < deadline,
            "published EQ editor did not close"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    Ok((payload, fact))
}

pub(super) fn verify_published_eq_archive(
    state: &mut AppState,
    root: &Path,
    resolver: Arc<dyn mondrian_audio::AudioProcessorResolver>,
    processor_id: mondrian_core::AudioProcessorInstanceId,
    expected_restart: Option<mondrian_core::NativeAudioReprepareRequest>,
    observe: impl FnOnce(&mut AppState) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    use crate::app::audio_rendering::capture_cold_preroll_pcm;

    let sequence = state.active_sequence().context("edited EQ sequence")?.clone();
    let instance = |sequence: &Sequence| {
        sequence.audio_program.outputs[0]
            .strip
            .pre_fader
            .processors
            .iter()
            .find(|processor| processor.id == processor_id)
            .cloned()
            .context("edited EQ instance")
    };
    let expected = instance(&sequence)?;
    let author = state.authoring.as_ref().context("edited EQ project")?;
    let (project, session) = (author.project_id(), author.session_id());

    // Cold-start from the edited in-memory project as the PCM reference. Both
    // runs use fresh DSP instances with no accumulated filter history.
    let mut reference = AppState::with_audio_processor_resolver(resolver.clone());
    reference.test_set_asset_library(state.asset_library_handle());
    reference.test_set_sequence(Some(sequence));
    let reference_pcm = capture_cold_preroll_pcm(&mut reference, expected_restart);
    let closed = reference.close_project();
    anyhow::ensure!(reference.shutdown_audio_playback_and_wait().all_workers_terminated());
    let reference_pcm = reference_pcm?;
    closed?;

    let archive = root.join("native-editor-edit.mdp");
    state.save_project_file_as(archive.clone())?;
    state.close_project()?;
    anyhow::ensure!(state.shutdown_audio_playback_and_wait().all_workers_terminated());

    let mut reopened = AppState::with_audio_processor_resolver(resolver);
    reopened.open_project_file(archive)?;
    let author = reopened.authoring.as_ref().context("reopened EQ project")?;
    anyhow::ensure!(author.project_id() == project && author.session_id() != session);
    let restored = instance(reopened.active_sequence().context("reopened EQ sequence")?)?;
    anyhow::ensure!(
        restored == expected,
        "reopened EQ instance changed the edited contents"
    );
    let result = (|| {
        observe(&mut reopened)?;
        let pcm = capture_cold_preroll_pcm(&mut reopened, expected_restart)?;
        reopened.close_project()?;
        Ok::<_, anyhow::Error>(pcm)
    })();
    anyhow::ensure!(reopened.shutdown_audio_playback_and_wait().all_workers_terminated());
    anyhow::ensure!(
        result? == reference_pcm,
        "first PCM differs after reopening the edited EQ"
    );
    Ok(())
}
