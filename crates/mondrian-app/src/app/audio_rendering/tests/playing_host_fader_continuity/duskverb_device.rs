use super::surge_note_release::observe_device_windows;
use super::*;
use anyhow::{ensure, Context};
use mondrian_audio::{
    probe_clap_plugin_registration, AudioProcessorTail, InstalledClapAudioProcessorSpecResolver,
    InstalledVst3AudioProcessorSpecResolver,
};
use mondrian_core::{
    AudioSourceComponentId, AutomationSegmentInterpolation, ExactAutomationCurve,
    ExactAutomationKeyframe, TimelineTime,
};
use std::path::PathBuf;

#[test]
#[ignore = "requires normal Product, DuskVerb 2 v1.0.3 and a 48 kHz output device"]
fn published_duskverb_freeze_reaches_the_device_clock_after_the_finite_clip_tail(
) -> anyhow::Result<()> {
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_CLAP_TEST_HELPER").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_DUSKVERB_CLAP").unwrap());
    let clap = Arc::new(InstalledClapAudioProcessorSpecResolver::new(
        helper.clone(),
    )?);
    let vst3 = Arc::new(InstalledVst3AudioProcessorSpecResolver::new(
        helper.clone(),
    )?);
    clap.install_library(binary.clone())?;

    let render = reference_render_contract();
    let plugin = "com.duskaudio.duskverb2";
    let instance = clap.create_instance(plugin, render, None)?;
    let definition = probe_clap_plugin_registration(
        &helper,
        &binary,
        plugin,
        render,
        instance.opaque_state.as_ref().map(AsRef::as_ref),
    )?;
    let AudioProcessorTail::Finite(tail_samples) = definition.execution_contract.tail() else {
        anyhow::bail!("expected a finite tail before the authored Freeze change");
    };
    ensure!(tail_samples > 0);
    let parameter = |name| {
        definition
            .parameters
            .iter()
            .find(|parameter| parameter.name == name)
            .with_context(|| format!("missing DuskVerb parameter {name}"))
    };
    let freeze = parameter("Freeze")?;
    let algorithm = parameter("Algorithm")?.parameter_id()?;
    let rate = i64::from(render.sample_rate);
    let time = |sample| TimelineTime::new(sample, rate);
    let clip_end = rate / 2;
    let finite_end = clip_end + i64::try_from(tail_samples)?;
    let last_observation = finite_end + 2 * rate;
    let sequence_end = last_observation + rate;
    let windows = [
        clip_end..clip_end + rate / 2,
        finite_end + rate..last_observation,
    ];

    let (_directory, library, mut sequence) =
        native_gain_media_fixture_with_samples(usize::try_from(sequence_end)?, |sample| {
            if sample == 0 {
                [0.5; 2]
            } else {
                [0.0; 2]
            }
        });
    sequence.settings.frame_rate = Rational::FPS_24;
    sequence.settings.audio_sample_rate = render.sample_rate;
    sequence.settings.audio_channel_layout = render.channel_layout;
    let track = &mut sequence.audio_tracks[0];
    let track_id = track.id;
    let asset = track.clips[0].media_asset_id().context("impulse asset")?;
    track.clips[0].duration = time(clip_end)?;
    let scope = sequence.audio_program.processing_scopes[0].id;

    // Author actual duration after the impulse Clip. The second Clip refers
    // exclusively to the silent portion of the same source file.
    let mut silence =
        mondrian_timeline::Clip::new(asset, time(clip_end)?, time(sequence_end - clip_end)?)?;
    silence.set_source_origin(time(clip_end)?)?;
    sequence.add_media_audio_clip(track_id, silence, AudioSourceComponentId::primary())?;
    let output = &mut sequence.audio_program.outputs[0];
    output.strip.fader_db = -24.0;
    let program = output.id;

    for hold in [false, true] {
        let mut sequence = sequence.clone();
        let mut authored = instance.clone();
        // Hall is the explicitly selected algorithm for the released fixture.
        authored.set_parameter_automation(ExactAutomationCurve::new(algorithm.clone(), 10.0)?)?;
        let mut automation = ExactAutomationCurve::new(freeze.parameter_id()?, freeze.min_value)?;
        for (at, value) in [
            (0, freeze.min_value),
            (clip_end / 2, freeze.max_value),
            (
                3 * clip_end / 4,
                if hold {
                    freeze.max_value
                } else {
                    freeze.min_value
                },
            ),
        ] {
            let mut key = ExactAutomationKeyframe::linear(time(at)?, value);
            key.interpolation_to_next = AutomationSegmentInterpolation::Hold;
            automation.set_keyframe(key)?;
        }
        authored.set_parameter_automation(automation)?;
        sequence
            .audio_program
            .processing_scopes
            .iter_mut()
            .find(|candidate| candidate.id == scope)
            .context("impulse Clip scope")?
            .processors
            .processors
            .push(authored);

        let mut state = AppState::with_native_audio_catalogs(clap.clone(), vst3.clone());
        state.test_set_sequence(Some(sequence));
        state.test_set_asset_library(Some(library.clone()));
        let observed = (|| {
            state.play()?;
            finish_software_video_preroll(&mut state);
            observe_device_windows(&mut state, program, windows.clone(), 0)
        })();
        let shutdown = state.shutdown_audio_playback_and_wait();
        ensure!(
            shutdown.all_workers_terminated(),
            "device shutdown: {shutdown:?}"
        );
        let ([near, late], stream, _) =
            observed.with_context(|| format!("DuskVerb Freeze={hold}"))?;
        ensure!(
            near > 1e-7,
            "Clip tail did not reach the Program meter: {near:e}"
        );
        if hold {
            ensure!(
                late > 1e-7,
                "frozen tail faded before the measured device interval: {late:e}"
            );
        } else {
            ensure!(
                late == 0.0,
                "unfreezing left wet PCM past its finite horizon: {late:e}"
            );
        }
        println!("DuskVerb Freeze={hold}, device stream {stream}, Program peak {near:e}/{late:e}");
    }
    Ok(())
}
