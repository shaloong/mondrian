use super::surge_note_release::observe_device_windows;
use super::*;
use anyhow::{ensure, Context};
use mondrian_audio::DiscoveredVst3AudioProcessorSpecResolver;
use mondrian_core::{
    AutomationSegmentInterpolation, ExactAutomationCurve, ExactAutomationKeyframe,
};
use std::path::PathBuf;

#[test]
#[ignore = "requires matching Product, published 4K EQ 2 VST3 1.0.6 and physical 48 kHz output"]
fn published_vst3_dense_automation_sustains_device_playback() -> anyhow::Result<()> {
    let material = |key| {
        std::env::var_os(key)
            .map(PathBuf::from)
            .with_context(|| format!("{key} is required"))
    };
    let catalog = Arc::new(DiscoveredVst3AudioProcessorSpecResolver::discover(
        material("MONDRIAN_VST3_TEST_HELPER")?,
        [material("MONDRIAN_DUSK_EQ_VST3")?],
    )?);
    let descriptors = catalog.descriptors();
    let [descriptor] = descriptors.as_slice() else {
        anyhow::bail!("expected a single entry from the published VST3 bundle");
    };
    ensure!(descriptor.name == "4K EQ 2" && descriptor.version.as_deref() == Some("1.0.6"));

    let render = reference_render_contract();
    let mut effect = catalog.create_instance(&descriptor.class_id, render, None)?;
    let parameter = effect
        .parameters
        .iter()
        .find(|(_, parameter)| parameter.ui.display_name.as_deref() == Some("Output Gain"))
        .context("published Output Gain parameter")?
        .0
        .clone();

    let rate = i64::from(render.sample_rate);
    let dense = [(rate / 2..rate, 0.125), (3 * rate / 2..2 * rate, 0.75)];
    let mut curve = ExactAutomationCurve::new(parameter, dense[0].1)?;
    let mut keys = Vec::new();
    for (range, gain) in &dense {
        for sample in range.clone() {
            let time = TimelineTime::new(sample, rate)?;
            // Vary every sample, including across the original render block
            // boundaries. The bands leave room for a robust meter assertion.
            let value = gain + (sample % 2) as f64 / 256.0;
            let mut key = ExactAutomationKeyframe::linear(time, value);
            key.interpolation_to_next = AutomationSegmentInterpolation::Hold;
            keys.push(key);
        }
    }
    curve.paste_keyframes(&keys)?;
    effect.set_parameter_automation(curve)?;

    let (_directory, library, mut sequence) =
        native_gain_media_fixture_with_samples(usize::try_from(3 * rate)?, |sample| {
            [(sample % 59) as f32 / 512.0 - 29.0 / 512.0; 2]
        });
    sequence.settings.frame_rate = Rational::FPS_24;
    sequence.settings.audio_sample_rate = render.sample_rate;
    sequence.settings.audio_channel_layout = render.channel_layout;
    let output = &mut sequence.audio_program.outputs[0];
    let program = output.id;
    output.strip.fader_db = -60.0;
    output.strip.pre_fader.processors.push(effect);
    let resolver = Arc::new(IsolatedAudioProcessorResolver::new(catalog));
    let mut state = AppState::with_audio_processor_resolver(resolver);
    state.test_set_asset_library(Some(library));
    state.test_set_sequence(Some(sequence));

    // Both meter windows lie wholly within a dense interval and are separated
    // from the band boundary to accommodate latency and meter block coverage.
    let margin = rate / 10;
    let windows = dense.map(|(range, _)| range.start + margin..range.end - margin);
    let result = (|| {
        state.play()?;
        finish_software_video_preroll(&mut state);
        observe_device_windows(&mut state, program, windows, 0)
    })();
    let shutdown = state.shutdown_audio_playback_and_wait();
    ensure!(
        shutdown.all_workers_terminated(),
        "VST3 device shutdown failed: {shutdown:?}"
    );
    let ([low, high], stream, _) = result?;
    ensure!(
        low.is_finite() && low > 0.0 && high.is_finite() && high > low * 1.5,
        "Output Gain bands did not reach the Program path: {low:e} / {high:e}"
    );
    println!(
        "4K EQ 2 dense automation: {} authored points, device stream {stream}, Program peaks {low:e} / {high:e}",
        keys.len()
    );
    Ok(())
}
