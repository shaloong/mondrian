use super::perf_native_eq::{eq_test_material, verify_published_eq_archive, PublishedEq};
use super::*;
use mondrian_audio::{
    AudioProcessingMode, AudioRenderContract, DiscoveredClapAudioProcessorSpecResolver,
    IsolatedAudioProcessorResolver,
};
use mondrian_core::AudioChannelLayout;
use std::sync::atomic::{AtomicUsize, Ordering};
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::{Context as LayerContext, SubscriberExt};
use tracing_subscriber::Layer;

#[test]
#[ignore = "requires a physical output, native Product, CLAP Sleep fixture and 48 kHz stereo pulse WAV"]
fn playback_native_clap_sleep_physical_output_smoke() -> anyhow::Result<()> {
    const TEST: &str =
        "app::perf_tests::perf_native_clap_device::playback_native_clap_sleep_physical_output_smoke";
    #[cfg(target_os = "macos")]
    if run_macos_graphics_test_entry(TEST)? {
        return Ok(());
    }

    let path = |key: &str| {
        std::env::var_os(key)
            .map(PathBuf::from)
            .with_context(|| format!("{key} is required"))
    };
    let catalog = Arc::new(DiscoveredClapAudioProcessorSpecResolver::discover(
        path("MONDRIAN_CLAP_TEST_HELPER")?,
        [path("MONDRIAN_CLAP_SIDECHAIN_TEST_PLUGIN")?],
    )?);
    let contract = AudioRenderContract {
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
    };
    let mut state = vec![26]; // Native Sleep probe.
    state.extend_from_slice(&0.5_f32.to_le_bytes());
    let instance =
        catalog.create_instance("org.mondrian.fixture.sidechain", contract, Some(state))?;
    let native = NativeCpalSmokeProcessor {
        instance,
        resolver: Arc::new(IsolatedAudioProcessorResolver::new(catalog)),
        startup_reprepare: None,
        note: None,
        playback_loop: None,
    };
    let requests = Arc::new(AtomicUsize::new(0));
    let subscriber = tracing_subscriber::registry().with(WakeRequests(Arc::clone(&requests)));
    let _guard = tracing::subscriber::set_default(subscriber);
    run_cpal_av_external_smoke(
        path("MONDRIAN_AUDIO_EXTERNAL_MEDIA_PATH")?,
        TEST,
        CpalAvProbe::Smoke,
        Some(native),
        |_, _| Ok(()),
        |_, _, _, generation| Ok((generation, serde_json::Value::Null)),
    )?;
    // The fixture only calls native Main after its fifth start and stop.
    // Observe the existing App diagnostic sink to prove the actual worker
    // received repeated non-silent demand and entered Sleep on the device run.
    assert_eq!(
        requests.load(Ordering::Relaxed),
        1,
        "one native main-thread request_process from the Sleep probe"
    );
    Ok(())
}

#[test]
#[ignore = "requires physical output, current Product, published 4K EQ 2 CLAP 1.0.6 and external stereo audio"]
fn playback_published_clap_eq_reprepares_before_physical_output() -> anyhow::Result<()> {
    const TEST: &str =
        "app::perf_tests::perf_native_clap_device::playback_published_clap_eq_reprepares_before_physical_output";
    run_published_clap_eq_device(TEST, PublishedEqEdit::Startup)
}

#[test]
#[ignore = "requires physical output, current Product, published 4K EQ 2 CLAP 1.0.6 and external stereo audio"]
fn playback_published_clap_eq_rack_edit_reprepares_active_device() -> anyhow::Result<()> {
    const TEST: &str =
        "app::perf_tests::perf_native_clap_device::playback_published_clap_eq_rack_edit_reprepares_active_device";
    run_published_clap_eq_device(TEST, PublishedEqEdit::Rack)
}

#[test]
#[ignore = "requires physical output, current Product, published 4K EQ 2 CLAP 1.0.6 and external stereo audio"]
fn playback_published_clap_eq_rack_edit_reprepares_inside_loop() -> anyhow::Result<()> {
    const TEST: &str =
        "app::perf_tests::perf_native_clap_device::playback_published_clap_eq_rack_edit_reprepares_inside_loop";
    run_published_clap_eq_device(TEST, PublishedEqEdit::RackLoop)
}

#[test]
#[ignore = "requires current Product, physical output, published 4K EQ 2 CLAP 1.0.6 and native editor interaction"]
fn playback_published_clap_eq_editor_edit_reprepares_active_device() -> anyhow::Result<()> {
    const TEST: &str =
        "app::perf_tests::perf_native_clap_device::playback_published_clap_eq_editor_edit_reprepares_active_device";
    run_published_clap_eq_device(TEST, PublishedEqEdit::NativeEditor)
}

#[path = "../../../mondrian-audio/tests/fixtures/steppe_script.rs"]
mod steppe_script;

#[test]
#[ignore = "requires physical output, Product, the upstream Steppe Script Player and a temporary script library"]
fn playback_steppe_clap_adds_sidechain_during_physical_output() -> anyhow::Result<()> {
    use mondrian_core::NativeAudioReprepareRequest;
    use mondrian_media::AudioPcmRenderer;
    use steppe_script::{write_steppe_script, STEPPE_PLUGIN_ID};

    const TEST: &str =
        "app::perf_tests::perf_native_clap_device::playback_steppe_clap_adds_sidechain_during_physical_output";
    #[cfg(target_os = "macos")]
    if run_macos_graphics_test_entry(TEST)? {
        return Ok(());
    }

    let path = |key: &str| {
        std::env::var_os(key)
            .map(PathBuf::from)
            .with_context(|| format!("{key} is required"))
    };
    let library = path("SUPPLE_SCRIPT_LIBRARY")?;
    anyhow::ensure!(
        fs::read_dir(&library)?.next().is_none(),
        "use a fresh Steppe test library"
    );
    let script = library.join("switch/switch.cpp");
    write_steppe_script(&script, false)?;
    let catalog = Arc::new(DiscoveredClapAudioProcessorSpecResolver::discover(
        path("MONDRIAN_CLAP_TEST_HELPER")?,
        [path("MONDRIAN_STEPPE_CLAP")?],
    )?);
    let contract = AudioRenderContract {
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
    };
    let instance = catalog.create_instance(STEPPE_PLUGIN_ID, contract, None)?;
    run_cpal_av_external_smoke(
        path("MONDRIAN_AUDIO_EXTERNAL_MEDIA_PATH")?,
        TEST,
        CpalAvProbe::Smoke,
        Some(NativeCpalSmokeProcessor {
            instance,
            resolver: Arc::new(IsolatedAudioProcessorResolver::new(catalog)),
            startup_reprepare: None,
            note: None,
            playback_loop: None,
        }),
        |_, _| Ok(()),
        |state, realtime, gpu_summary, generation| {
            let before = state.audio_playback_snapshot();
            let device = before.output.context("Steppe output before reload")?;
            anyhow::ensure!(
                device.contract.sample_rate == contract.sample_rate
                    && device.contract.channel_layout == contract.channel_layout
                    && device.stream_underrun_frames == 0
                    && device.active_callback_consumed_frames > 0,
                "physical output did not start with clean stereo PCM: {device:?}"
            );
            let renderer = state
                .native_audio_renderer
                .as_ref()
                .and_then(|owner| owner.upgrade())
                .context("Steppe renderer before reload")?;
            let original = renderer.owner_installation_verifier().context("Steppe Source")?;
            drop(renderer);
            let original_claim = original.current_claim()?;
            let sequence = state.active_sequence().context("active Steppe Sequence")?;
            anyhow::ensure!(sequence.audio_program.sidechain_routes.is_empty());
            let project_audio = serde_json::to_value(&sequence.audio_program)?;
            let frame_before = state.current_frame();

            realtime.finish_realtime()?;
            let stimulus = Instant::now();
            write_steppe_script(&script, true)?;
            let authority = wait_for_native_cpal_reprepare(
                state,
                Instant::now() + Duration::from_secs(30),
                NativeAudioReprepareRequest::ClapRestart,
                None,
                None,
                None,
            )?;
            authority.verifier.validate(&authority.resumed)?;
            anyhow::ensure!(
                authority.verifier.same_source(&original)
                    && authority.verifier.same_registration(&original)
                    && original.validate(&original_claim).is_err(),
                "Script Player did not restart on the same installed playback Source"
            );
            anyhow::ensure!(
                authority.retirement.is_some(),
                "no physical quiescence receipt"
            );
            let notice = authority.required_output.context("physical output at restart notice")?;
            let installed =
                authority.installed_output.context("physical output at installation")?;

            gpu_summary.activation_readiness = Some(ActivationReadinessTiming::default());
            let resumed = wait_for_production_av_qualification(
                realtime,
                state,
                gpu_summary,
                Duration::from_secs(30),
            )?;
            let after = state.audio_playback_snapshot();
            let resumed_device = after.output.context("physical output after Steppe reload")?;
            anyhow::ensure!(
                resumed == generation
                    && after.generation != before.generation
                    && resumed_device.contract == device.contract
                    && resumed_device.stream_underrun_frames == 0
                    && state.current_frame() >= frame_before,
                "Steppe reload lost physical playback continuity: {after:?}"
            );
            anyhow::ensure!(
                serde_json::to_value(
                    &state.active_sequence().context("resumed Steppe Sequence")?.audio_program,
                )? == project_audio,
                "a disconnected native sidechain must leave the authored graph unchanged"
            );
            let activation = resumed_device
                .captured_at
                .checked_sub(
                    resumed_device.active_duration.context("resumed output activation age")?,
                )
                .context("resumed Steppe activation time")?;
            Ok((
                resumed,
                serde_json::json!({
                    "native_generations": authority.generations,
                    "inactive_callback_frames": resumed_device.inactive_callback_frames
                        .checked_sub(device.inactive_callback_frames)
                        .context("retained output callback counter regressed")?,
                    "sample_rate": resumed_device.contract.sample_rate,
                    "stimulus_to_notice_us": notice.captured_at
                        .checked_duration_since(stimulus).context("notice preceded the script update")?
                        .as_micros(),
                    "notice_to_install_us": installed.captured_at
                        .checked_duration_since(notice.captured_at).context("installation preceded notice")?
                        .as_micros(),
                    "install_to_activation_us": activation
                        .checked_duration_since(installed.captured_at).context("activation preceded installation")?
                        .as_micros(),
                }),
            ))
        },
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PublishedEqEdit {
    Startup,
    Rack,
    RackLoop,
    NativeEditor,
}

#[test]
#[ignore = "requires published 4K EQ 2 CLAP 1.0.6, a desktop and external stereo audio"]
fn published_clap_eq_archive_reopens_with_fresh_parameter_display() -> anyhow::Result<()> {
    #[cfg(target_os = "macos")]
    if run_macos_graphics_test_entry(
        "app::perf_tests::perf_native_clap_device::published_clap_eq_archive_reopens_with_fresh_parameter_display",
    )? {
        return Ok(());
    }
    PublishedEq::clap()?.verify_archive()
}

fn run_published_clap_eq_device(test: &str, edit: PublishedEqEdit) -> anyhow::Result<()> {
    use mondrian_core::NativeAudioReprepareRequest;
    use mondrian_media::AudioPcmRenderer;
    #[cfg(target_os = "macos")]
    if run_macos_graphics_test_entry(test)? {
        return Ok(());
    }
    let contract = super::perf_native_eq::eq_contract();
    let PublishedEq { mut instance, resolver, oversampling: parameter_id } = PublishedEq::clap()?;
    let processor_id = instance.id;
    if edit == PublishedEqEdit::Startup {
        instance.set_parameter_automation(mondrian_core::ExactAutomationCurve::new(
            parameter_id.clone(),
            0.0,
        )?)?;
    }
    let playback_loop = if edit == PublishedEqEdit::RackLoop {
        Some(mondrian_core::TimelineTimeRange::new(
            TimelineTime::new(1, 2)?,
            TimelineTime::new(2, 1)?,
        )?)
    } else {
        None
    };
    run_cpal_av_external_smoke(
        eq_test_material("MONDRIAN_AUDIO_EXTERNAL_MEDIA_PATH")?,
        test,
        CpalAvProbe::Smoke,
        Some(NativeCpalSmokeProcessor {
            instance,
            resolver: resolver.clone(),
            startup_reprepare: (edit == PublishedEqEdit::Startup)
                .then_some(NativeAudioReprepareRequest::ClapRestart),
            note: None,
            playback_loop,
        }),
        |state, root| {
            if edit == PublishedEqEdit::NativeEditor {
                verify_published_eq_archive(state, root, resolver, processor_id, None, |_| Ok(()))?;
            }
            Ok(())
        },
        |state, realtime, gpu_summary, generation| {
            let device = state.audio_playback_snapshot().output.context("physical EQ output")?;
            anyhow::ensure!(device.contract.sample_rate == contract.sample_rate);
            anyhow::ensure!(device.contract.channel_layout == contract.channel_layout);
            if edit == PublishedEqEdit::Startup {
                return Ok((generation, serde_json::Value::Null));
            }
            use crate::app::product_action::{
                AudioNativeEditorPayload, AudioProductAction, ProductAction,
            };
            use mondrian_timeline::{
                AudioChannelStripOwner, AudioChannelStripRack, AudioProcessorRackAddress,
                AudioProcessorRackEdit, AudioProcessorRackEditRequest,
            };

            anyhow::ensure!(
                device.stream_underrun_frames == 0 && device.active_callback_consumed_frames > 0,
                "old physical device must have consumed clean PCM: {device:?}"
            );
            let retained_loop = state.playback_engine.sample_loop();
            anyhow::ensure!(retained_loop.is_some() == playback_loop.is_some());
            if let Some(range) = retained_loop {
                verify_physical_loop_wrap(state, realtime, gpu_summary, range, generation)?;
            }
            let frame_before = state.current_frame();
            anyhow::ensure!(frame_before > 0, "edit must occur after playback advances");
            let output_sample_before =
                retained_loop.map(|range| loop_output_sample(state, range)).transpose()?;
            let pcm_before = state.audio_playback_snapshot().generation;
            let sequence = state.active_sequence().context("active EQ sequence")?;
            let output = &sequence.audio_program.outputs[0];
            let address = AudioProcessorRackAddress::ChannelStrip {
                owner: AudioChannelStripOwner::ProgramOutput { output_id: output.id },
                rack: AudioChannelStripRack::PreFader,
            };
            let editor = if edit == PublishedEqEdit::NativeEditor {
                let processor = &output.strip.pre_fader.processors[0];
                Some(AudioNativeEditorPayload {
                    session_id: state.authoring_session_id().context("active authoring session")?,
                    sequence_id: sequence.id,
                    address,
                    occurrence: None,
                    processor_id,
                    definition: processor.definition.clone(),
                    sequence_time: mondrian_core::DomainTime::new(
                        mondrian_core::AuthoringTimeDomain::Sequence(sequence.id),
                        TimelineTime::ZERO,
                    ),
                    open: true,
                })
            } else {
                None
            };
            realtime.finish_realtime()?;
            let mut dispatched_output = None;
            let mut outgoing_registration = None;
            let before_edit = if let Some(editor) = &editor {
                let cue = eq_test_material("MONDRIAN_NATIVE_WINDOW_RESTART_CUE")?;
                state.dispatch_product_action(ProductAction::Audio(
                    AudioProductAction::NativeEditor(editor.clone()),
                ))?;
                let deadline = Instant::now() + Duration::from_secs(10);
                loop {
                    state.pump_audio_output()?;
                    let (opened, pending) = state.native_audio_editor_surface_state(editor);
                    if opened && !pending {
                        break;
                    }
                    anyhow::ensure!(
                        pending && Instant::now() < deadline,
                        "actual 4K EQ 2 editor did not attach"
                    );
                    std::thread::sleep(Duration::from_millis(1));
                }
                let initial = state.audio_playback_snapshot();
                let initial_output =
                    initial.output.context("physical output after attaching editor")?;
                // Require sustained real PCM while idle before soliciting an edit.
                // The macOS repro outlasted the initial device FIFO.
                let required_frames = u64::from(contract.sample_rate) * 5;
                let deadline = Instant::now() + Duration::from_secs(10);
                loop {
                    state.pump_audio_output()?;
                    let snapshot = state.audio_playback_snapshot();
                    let output = snapshot.output.context("physical output during editor dwell")?;
                    anyhow::ensure!(
                        output.active
                            && output.stream_generation == generation
                            && output.stream_underrun_frames == 0
                            && snapshot.generation == initial.generation
                            && state.native_audio_editor_surface_state(editor) == (true, false),
                        "native editor idle changed playback continuity: {snapshot:?}"
                    );
                    if output
                        .active_callback_consumed_frames
                        .saturating_sub(initial_output.active_callback_consumed_frames)
                        >= required_frames
                    {
                        break;
                    }
                    anyhow::ensure!(Instant::now() < deadline, "physical editor idle stalled");
                    std::thread::sleep(Duration::from_millis(1));
                }
                // The lab waits for this file before interacting with the real
                // editor. Create a fresh cue so a stale run cannot trigger it.
                let before_edit = state
                    .audio_playback_snapshot()
                    .output
                    .context("physical device before native editor stimulus")?;
                use std::io::Write as _;
                fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(cue)?
                    .write_all(b"Click OS: 4x in the attached 4K EQ 2 editor")?;
                before_edit
            } else {
                let before_edit = state
                    .audio_playback_snapshot()
                    .output
                    .context("physical device before Rack edit")?;
                outgoing_registration = Some(
                    state
                        .native_audio_renderer
                        .as_ref()
                        .and_then(|source| source.upgrade())
                        .and_then(|source| source.owner_installation_verifier())
                        .context("outgoing Source before Rack edit")?,
                );
                state.dispatch_product_action(ProductAction::Audio(
                    AudioProductAction::EditProcessorRack(AudioProcessorRackEditRequest {
                        address,
                        edit: AudioProcessorRackEdit::SetParameterStaticValue {
                            processor_id,
                            parameter_id: parameter_id.clone(),
                            value: 0.0,
                        },
                    }),
                ))?;
                dispatched_output = state.audio_playback_snapshot().output;
                before_edit
            };
            let authority = wait_for_native_cpal_reprepare(
                state,
                Instant::now() + Duration::from_secs(30),
                NativeAudioReprepareRequest::ClapRestart,
                None,
                editor.as_ref(),
                outgoing_registration.as_ref(),
            )?;
            anyhow::ensure!(
                state.is_playing()
                    && (retained_loop.is_some() || state.current_frame() >= frame_before),
                "native installation moved playback behind the pre-edit frame"
            );
            gpu_summary.activation_readiness = Some(ActivationReadinessTiming::default());
            let resumed_generation = wait_for_production_av_qualification(
                realtime,
                state,
                gpu_summary,
                Duration::from_secs(30),
            )?;
            anyhow::ensure!(
                resumed_generation == generation,
                "latency change replaced the negotiated physical stream"
            );
            authority.verifier.validate(&authority.resumed)?;
            let after_edit = state
                .audio_playback_snapshot()
                .output
                .context("physical device after native reprepare")?;
            anyhow::ensure!(
                before_edit.active
                    && after_edit.active
                    && !before_edit.stream_failed
                    && !after_edit.stream_failed
                    && before_edit.stream_generation == generation
                    && after_edit.stream_generation == generation
                    && before_edit.contract == after_edit.contract,
                "edit timing requires one active physical stream before and after reprepare"
            );
            // Rack publication and native editor authoring can hold the stream
            // before the restart, so measure the complete edit interval.
            let inactive_callback_frames = after_edit
                .inactive_callback_frames
                .checked_sub(before_edit.inactive_callback_frames)
                .context("inactive callback counter regressed on the retained stream")?;
            let required = authority.required_output.context("device at restart notice")?;
            let installed = authority.installed_output.context("device at restart installation")?;
            let quiesced_at =
                authority.quiescence_observed_at.context("output quiescence receipt")?;
            let notice_to_quiescence = quiesced_at
                .checked_duration_since(required.captured_at)
                .context("quiescence preceded restart notice")?;
            let quiescence_to_install = installed
                .captured_at
                .checked_duration_since(quiesced_at)
                .context("restart installation preceded quiescence")?;
            let delta = |earlier: mondrian_media::RealtimeAudioOutputSnapshot,
                         later: mondrian_media::RealtimeAudioOutputSnapshot|
             -> anyhow::Result<u64> {
                anyhow::ensure!(
                    earlier.stream_generation == generation
                        && later.stream_generation == generation
                        && earlier.contract == later.contract
                        && !earlier.stream_failed
                        && !later.stream_failed
                        && earlier.captured_at <= later.captured_at,
                    "restart boundary changed output ownership or observation order"
                );
                later
                    .inactive_callback_frames
                    .checked_sub(earlier.inactive_callback_frames)
                    .context("inactive callback counter regressed between restart boundaries")
            };
            let readiness =
                gpu_summary.activation_readiness.take().context("activation readiness")?;
            let since_install = |at: Instant| {
                at.checked_duration_since(installed.captured_at)
                    .map(|elapsed| elapsed.as_micros())
            };
            let activation_at = after_edit
                .captured_at
                .checked_sub(after_edit.active_duration.context("resumed stream activation age")?)
                .context("resumed stream activation instant")?;
            let inactive_phases = serde_json::json!({
                "rack_dispatch": dispatched_output.map(|output| delta(before_edit, output)).transpose()?,
                "before_restart_notice": delta(before_edit, required)?,
                "restart_notice_to_install": delta(required, installed)?,
                "install_to_active": delta(installed, after_edit)?,
            });
            if let Some((range, before)) = retained_loop.zip(output_sample_before) {
                anyhow::ensure!(state.audio_playback_snapshot().generation != pcm_before);
                anyhow::ensure!(
                    loop_output_sample(state, range)? >= before,
                    "reprepare regressed the unwrapped device clock"
                );
                verify_physical_loop_wrap(state, realtime, gpu_summary, range, generation)?;
            }
            if let Some(editor) = &editor {
                anyhow::ensure!(
                    state.native_audio_editor_surface_state(editor) == (false, false),
                    "the native editor still owns a surface after reprepare"
                );
            }
            let active = state.active_sequence().context("resumed EQ sequence")?;
            let value = active.audio_program.outputs[0].strip.pre_fader.processors[0]
                .parameters
                .get(&parameter_id)
                .and_then(|parameter| parameter.automation.as_ref())
                .context("actual authored Oversampling override")?;
            anyhow::ensure!(
                value.default_value == 0.0
                    && (retained_loop.is_some() || state.current_frame() >= frame_before)
            );
            Ok((
                resumed_generation,
                serde_json::json!({
                    "old_stream": generation,
                    "old_consumed_frames": device.active_callback_consumed_frames,
                    "native_generations": authority.generations,
                    "inactive_callback_frames": inactive_callback_frames,
                    "inactive_callback_sample_rate": after_edit.contract.sample_rate,
                    "inactive_callback_phases": inactive_phases,
                    "notice_to_install_observed_us": installed.captured_at
                        .duration_since(required.captured_at).as_micros(),
                    "notice_to_install_poll_wait_us": authority.pending_poll_wait.as_micros(),
                    "notice_to_quiescence_observed_us": notice_to_quiescence.as_micros(),
                    "quiescence_to_install_observed_us": quiescence_to_install.as_micros(),
                    "install_to_pcm_ready_observed_us": readiness.pcm_ready_at.and_then(since_install),
                    "install_to_video_ready_observed_us": readiness.video_ready_at.and_then(since_install),
                    "install_to_activation_us": since_install(activation_at),
                    "frame_before": frame_before,
                    "frame_after": state.current_frame(),
                }),
            ))
        },
    )
}

#[test]
#[ignore = "requires physical output, current Product, CLAP NoteGate and external audio"]
fn playback_native_clap_note_restart_during_physical_output() -> anyhow::Result<()> {
    const TEST: &str =
        "app::perf_tests::perf_native_clap_device::playback_native_clap_note_restart_during_physical_output";
    run_native_clap_note_physical_output(TEST, false)
}

#[test]
#[ignore = "requires physical output, current Product, CLAP NoteGate and external audio"]
fn playback_native_clap_dirty_note_restart_during_physical_output() -> anyhow::Result<()> {
    const TEST: &str =
        "app::perf_tests::perf_native_clap_device::playback_native_clap_dirty_note_restart_during_physical_output";
    run_native_clap_note_physical_output(TEST, true)
}

fn run_native_clap_note_physical_output(test: &str, dirty: bool) -> anyhow::Result<()> {
    use mondrian_audio::probe_clap_note_processing_offer;
    #[cfg(target_os = "macos")]
    if run_macos_graphics_test_entry(test)? {
        return Ok(());
    }
    let path = |key: &str| {
        std::env::var_os(key)
            .map(PathBuf::from)
            .with_context(|| format!("{key} is required"))
    };
    let helper = path("MONDRIAN_CLAP_TEST_HELPER")?;
    let library = path("MONDRIAN_CLAP_NOTE_RESTART_PLUGIN")?;
    let catalog = Arc::new(DiscoveredClapAudioProcessorSpecResolver::discover(
        helper.clone(),
        [library.clone()],
    )?);
    let contract = AudioRenderContract {
        sample_rate: 48_000,
        channel_layout: AudioChannelLayout::Mono,
        max_block_frames: crate::app::audio_rendering::MAX_AUDIO_RENDER_BLOCK_FRAMES,
        processing_mode: AudioProcessingMode::Realtime,
        processor_session_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
        public_output_lookahead_budget_frames:
            AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
        compensation_delay_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
    };
    let mut state = b"MNR2".to_vec();
    state.extend_from_slice(&1.0_f64.to_le_bytes());
    state.extend_from_slice(&0_u32.to_le_bytes());
    state.extend_from_slice(&(2 * contract.sample_rate).to_le_bytes());
    let expected_opaque_state = dirty.then(|| {
        let mut saved = state.clone();
        saved.push(1); // Saved after the lifecycle change.
        saved
    });
    state.push(if dirty { 2 } else { 0 }); // Ask the fixture to mark state dirty.
    let plugin = if dirty {
        "org.mondrian.fixture.note-gate.grows-note-ends"
    } else {
        "org.mondrian.fixture.note-gate.retained-restart"
    };
    let instance = catalog.create_instance(plugin, contract, Some(state))?;
    let offer = probe_clap_note_processing_offer(
        &helper,
        &library,
        plugin,
        contract,
        instance.opaque_state.as_ref().map(AsRef::as_ref),
    )?;
    let note = NativeCpalNote {
        port_key: offer
            .notes
            .contract
            .ports
            .first()
            .context("CLAP Note input not offered")?
            .port_key
            .clone(),
        start: TimelineTime::new(1, 2)?,
        end: TimelineTime::new(3, 1)?,
        expected_opaque_state,
    };
    run_cpal_av_external_smoke(
        path("MONDRIAN_AUDIO_EXTERNAL_MEDIA_PATH")?,
        test,
        CpalAvProbe::Smoke,
        Some(NativeCpalSmokeProcessor {
            instance,
            resolver: Arc::new(IsolatedAudioProcessorResolver::new(catalog)),
            startup_reprepare: None,
            note: Some(note),
            playback_loop: None,
        }),
        |_, _| Ok(()),
        |_, _, _, generation| Ok((generation, serde_json::Value::Null)),
    )
}

struct WakeRequests(Arc<AtomicUsize>);

impl<S: Subscriber> Layer<S> for WakeRequests {
    fn on_event(&self, event: &Event<'_>, _: LayerContext<'_, S>) {
        if event.metadata().target().ends_with("::app::playback") {
            event.record(&mut WakeRequestVisitor(&self.0));
        }
    }
}

struct WakeRequestVisitor<'a>(&'a AtomicUsize);

impl Visit for WakeRequestVisitor<'_> {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "bytes"
            && format!("{value:?}") == format!("{:?}", b"sleep:requested-process-on-main")
        {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }
}
