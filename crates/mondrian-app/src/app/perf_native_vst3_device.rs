use super::perf_native_eq::{eq_test_material, verify_published_eq_archive, PublishedEq};
use super::*;
use crate::app::product_action::{AudioNativeEditorPayload, AudioProductAction, ProductAction};
use mondrian_audio::{
    AudioContinuityEvidenceVisitor, AudioExecutionError, AudioProcessorCursorEvidence,
    AudioSessionCursorEvidence,
};
use mondrian_core::{AuthoringTimeDomain, DomainTime, TimelineTimeRange};
use mondrian_timeline::{
    AudioChannelStripOwner, AudioChannelStripRack, AudioProcessorRackAddress,
    AudioProcessorRackEdit, AudioProcessorRackEditRequest,
};

#[test]
#[ignore = "requires physical output, current Product, published 4K EQ 2 VST3 1.0.6 and external stereo audio"]
fn playback_published_vst3_eq_rack_edit_inside_loop() -> anyhow::Result<()> {
    const TEST: &str =
        "app::perf_tests::perf_native_vst3_device::playback_published_vst3_eq_rack_edit_inside_loop";
    run_published_vst3_eq_device(TEST, false)
}

#[test]
#[ignore = "requires physical output, published 4K EQ 2 VST3 1.0.6, desktop interaction and archive reopening"]
fn playback_published_vst3_eq_native_editor_edit_inside_loop() -> anyhow::Result<()> {
    const TEST: &str =
        "app::perf_tests::perf_native_vst3_device::playback_published_vst3_eq_native_editor_edit_inside_loop";
    run_published_vst3_eq_device(TEST, true)
}

#[test]
#[ignore = "requires current Product, published 4K EQ 2 VST3 1.0.6, a desktop and external stereo audio"]
fn published_vst3_eq_archive_reopens_with_fresh_controller_display() -> anyhow::Result<()> {
    #[cfg(target_os = "macos")]
    if run_macos_graphics_test_entry(
        "app::perf_tests::perf_native_vst3_device::published_vst3_eq_archive_reopens_with_fresh_controller_display",
    )? {
        return Ok(());
    }
    PublishedEq::vst3()?.verify_archive()
}

fn run_published_vst3_eq_device(test: &str, native_editor: bool) -> anyhow::Result<()> {
    #[cfg(target_os = "macos")]
    if run_macos_graphics_test_entry(test)? {
        return Ok(());
    }
    let PublishedEq { instance, resolver, oversampling: parameter } = PublishedEq::vst3()?;
    let processor_id = instance.id;
    let playback_loop = TimelineTimeRange::new(TimelineTime::new(1, 2)?, TimelineTime::new(2, 1)?)?;
    let definition = instance.definition.clone();
    let editor_cue = native_editor
        .then(|| eq_test_material("MONDRIAN_NATIVE_WINDOW_RESTART_CUE"))
        .transpose()?;
    run_cpal_av_external_smoke(
        eq_test_material("MONDRIAN_AUDIO_EXTERNAL_MEDIA_PATH")?,
        test,
        CpalAvProbe::Smoke,
        Some(NativeCpalSmokeProcessor {
            instance,
            resolver: resolver.clone(),
            startup_reprepare: None,
            note: None,
            playback_loop: Some(playback_loop),
        }),
        |state, root| {
            if native_editor {
                verify_published_eq_archive(state, root, resolver, processor_id, None, |_| Ok(()))?;
            }
            Ok(())
        },
        |state, realtime, gpu_summary, stream| {
            let range = state.playback_engine.sample_loop().context("VST3 EQ playback loop")?;
            verify_physical_loop_wrap(state, realtime, gpu_summary, range, stream)?;
            let before_session = observe_program_session(state)?;
            anyhow::ensure!(
                before_session.public_output_lookahead_frames > 0,
                "fixture must start with active oversampling latency"
            );
            let sequence = state.active_sequence().context("active EQ Sequence")?;
            let sequence_id = sequence.id;
            let address = AudioProcessorRackAddress::ChannelStrip {
                owner: AudioChannelStripOwner::ProgramOutput {
                    output_id: sequence.audio_program.outputs[0].id,
                },
                rack: AudioChannelStripRack::PreFader,
            };
            let editor = if editor_cue.is_some() {
                let editor = AudioNativeEditorPayload {
                    session_id: state.authoring_session_id().context("active authoring session")?,
                    sequence_id,
                    address,
                    occurrence: None,
                    processor_id,
                    definition,
                    sequence_time: DomainTime::new(
                        AuthoringTimeDomain::Sequence(sequence_id),
                        TimelineTime::ZERO,
                    ),
                    open: true,
                };
                state.dispatch_product_action(ProductAction::Audio(
                    AudioProductAction::NativeEditor(editor.clone()),
                ))?;
                let deadline = Instant::now() + Duration::from_secs(10);
                while state.native_audio_editor_surface_state(&editor) != (true, false) {
                    anyhow::ensure!(
                        Instant::now() < deadline,
                        "published VST3 editor did not attach"
                    );
                    realtime.run_production_av_interval(
                        state,
                        gpu_summary,
                        deadline.saturating_duration_since(Instant::now()),
                    )?;
                }
                verify_physical_loop_wrap(state, realtime, gpu_summary, range, stream)?;
                Some(editor)
            } else {
                None
            };
            let before_sample = loop_output_sample(state, range)?;
            let before = state.audio_playback_snapshot();
            let before_output =
                before.output.context("physical output before oversampling edit")?;
            let authored_value = |state: &AppState| {
                state.active_sequence()?.audio_program.outputs[0]
                    .strip
                    .pre_fader
                    .processors
                    .iter()
                    .find(|processor| processor.id == processor_id)?
                    .parameters
                    .get(&parameter)?
                    .automation
                    .as_ref()
                    .map(|curve| curve.default_value)
            };
            if let Some(cue) = &editor_cue {
                use std::io::Write as _;
                fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(cue)?
                    .write_all(b"Click OS: 4x in the attached 4K EQ 2 VST3 editor")?;
            } else {
                state.dispatch_product_action(ProductAction::Audio(
                    AudioProductAction::EditProcessorRack(AudioProcessorRackEditRequest {
                        address,
                        edit: AudioProcessorRackEdit::SetParameterStaticValue {
                            processor_id,
                            parameter_id: parameter.clone(),
                            value: 0.0,
                        },
                    }),
                ))?;
            }
            // The edit settles through the resident A/V driver.
            // Keep its playback demand alive while the new PCM pre-rolls.
            let deadline = Instant::now() + Duration::from_secs(30);
            let after = loop {
                realtime.run_production_av_interval(
                    state,
                    gpu_summary,
                    deadline.saturating_duration_since(Instant::now()),
                )?;
                let audio = state.audio_playback_snapshot();
                let output = audio.output.context("physical output after oversampling edit")?;
                anyhow::ensure!(
                    output.stream_generation == stream
                        && output.contract == before_output.contract
                        && !output.stream_failed
                        && output.stream_underrun_frames == 0,
                    "oversampling edit disturbed the existing device: {audio:?}"
                );
                if audio.generation != before.generation
                    && audio.state == mondrian_media::AudioPlaybackState::Active
                    && output.active
                    && output.active_callback_consumed_frames
                        > before_output.active_callback_consumed_frames
                    && state.playback_clock_master()
                        == Some(mondrian_playback::ClockMaster::AudioDevice)
                {
                    break audio;
                }
                if Instant::now() >= deadline {
                    let lookahead = observe_program_session(state)
                        .map(|session| session.public_output_lookahead_frames);
                    anyhow::bail!(
                        "oversampling edit did not resume the new PCM: authored={:?}, lookahead={lookahead:?}, generation={}, stream={stream}",
                        authored_value(state),
                        audio.generation,
                    );
                }
            };
            anyhow::ensure!(authored_value(state) == Some(0.0));
            let after_session = observe_program_session(state)?;
            anyhow::ensure!(
                after_session.identity != before_session.identity
                    && after_session.public_output_lookahead_frames == 0,
                "the new VST3 Session did not adopt the 1x latency: {after_session:?}"
            );
            let after_sample = loop_output_sample(state, range)?;
            anyhow::ensure!(
                after_sample >= before_sample,
                "unwrapped PCM regressed after Rack edit"
            );
            verify_physical_loop_wrap(state, realtime, gpu_summary, range, stream)?;
            if let Some(editor) = editor {
                anyhow::ensure!(
                    state.native_audio_editor_surface_state(&editor) == (false, false),
                    "native reprepare did not settle the original VST3 editor attachment"
                );
            }
            Ok((
                stream,
                serde_json::json!({
                    "lookahead": [before_session.public_output_lookahead_frames,
                                  after_session.public_output_lookahead_frames],
                    "pcm_generations": [before.generation, after.generation],
                    "loop_samples": [before_sample, after_sample, loop_output_sample(state, range)?],
                }),
            ))
        },
    )
}

fn observe_program_session(state: &AppState) -> anyhow::Result<AudioSessionCursorEvidence> {
    #[derive(Default)]
    struct ProgramSession(Option<AudioSessionCursorEvidence>);
    impl AudioContinuityEvidenceVisitor for ProgramSession {
        fn session(
            &mut self,
            evidence: AudioSessionCursorEvidence,
        ) -> Result<(), AudioExecutionError> {
            if self.0.replace(evidence).is_some() {
                return Err(AudioExecutionError::BufferTooLarge);
            }
            Ok(())
        }

        fn processor(
            &mut self,
            _: AudioProcessorCursorEvidence,
        ) -> Result<(), AudioExecutionError> {
            Ok(())
        }
    }
    let renderer = state
        .native_audio_renderer
        .as_ref()
        .and_then(|owner| owner.upgrade())
        .context("the current native PCM renderer")?;
    let mut session = ProgramSession::default();
    renderer.with_delivery_observation_for_test(|delivery| {
        delivery.visit_continuity_evidence(&mut session)
    })?;
    session.0.context("the current Program Session")
}
