use super::native_vst3_reprepare::{discover_vst3_sidechain_fixture, vst3_sidechain_configuration};
use super::{
    assert_healthy, discover_clap_sidechain_fixture, fill_to_watermark, input_sample,
    install_software_output, native_gain_media_fixture_with_samples,
    poll_audio_playback_at_for_test, reference_render_contract, start_software_playback,
    AudioPlaybackConfig, Scenario, INACTIVE_CALLBACK_FRAMES, RATE,
};
use crate::app::AppState;
use anyhow::{ensure, Context};
use mondrian_audio::{
    AudioMeterTarget, AudioProcessorResolver, DiscoveredClapAudioProcessorSpecResolver,
    DiscoveredVst3AudioProcessorSpecResolver, InstalledClapAudioProcessorSpecResolver,
    InstalledVst3AudioProcessorSpecResolver, IsolatedAudioProcessorResolver,
};
use mondrian_core::{AudioChannelLayout, ProgramOutputId};
use mondrian_media::{AudioPlaybackSnapshot, AudioPlaybackState, RealtimeAudioOutputSnapshot};
use mondrian_playback::ClockMaster;
use mondrian_timeline::audio::{
    AudioChannelStripOutputPort, AudioProcessorInstance, AudioRoute, AudioRouteDestination,
    AudioRouteSource,
};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

const REFILLS: usize = 128;
const GAINS: [f32; 2] = [0.25, 0.375];

#[test]
#[ignore = "requires the normal Product and owned CLAP sidechain fixture"]
fn native_clap_playback_refill_baseline() {
    let catalog = Arc::new(discover_clap_sidechain_fixture());
    let resolver = Arc::new(IsolatedAudioProcessorResolver::new(catalog.clone()));
    for count in 1..=GAINS.len() {
        measure_refills(
            "CLAP",
            clap_chain(&catalog, &GAINS[..count]),
            resolver.clone(),
        );
    }
}

#[test]
#[ignore = "requires the normal Product, owned CLAP sidechain fixture, and an audio output device; emits a quiet test tone"]
fn native_clap_device_playback() -> anyhow::Result<()> {
    let catalog = Arc::new(discover_clap_sidechain_fixture());
    let processors = clap_chain(&catalog, &GAINS);
    verify_device_playback(
        "CLAP",
        &GAINS,
        processors,
        AppState::with_audio_processor_resolver(Arc::new(IsolatedAudioProcessorResolver::new(
            catalog,
        ))),
        3,
    )
}

fn clap_sidechain_configuration(gain: f32) -> Vec<u8> {
    let mut state = vec![0];
    state.extend_from_slice(&gain.to_le_bytes());
    state
}

fn clap_chain(
    catalog: &DiscoveredClapAudioProcessorSpecResolver,
    gains: &[f32],
) -> Vec<AudioProcessorInstance> {
    gains
        .iter()
        .map(|gain| {
            catalog
                .create_instance(
                    "org.mondrian.fixture.sidechain",
                    reference_render_contract(),
                    Some(clap_sidechain_configuration(*gain)),
                )
                .expect("owned CLAP latency fixture")
        })
        .collect()
}

#[test]
#[ignore = "requires the normal Product and owned VST3 sidechain fixture"]
fn native_vst3_playback_refill_baseline() {
    let catalog = Arc::new(discover_vst3_sidechain_fixture());
    let resolver = Arc::new(IsolatedAudioProcessorResolver::new(catalog.clone()));
    for count in 1..=GAINS.len() {
        measure_refills(
            "VST3",
            vst3_chain(&catalog, &GAINS[..count]),
            resolver.clone(),
        );
    }
}

#[test]
#[ignore = "requires the normal Product, owned VST3 sidechain fixture, and an audio output device; emits a quiet test tone"]
fn native_vst3_device_playback() -> anyhow::Result<()> {
    let catalog = Arc::new(discover_vst3_sidechain_fixture());
    let processors = vst3_chain(&catalog, &GAINS);
    verify_device_playback(
        "VST3",
        &GAINS,
        processors,
        AppState::with_audio_processor_resolver(Arc::new(IsolatedAudioProcessorResolver::new(
            catalog,
        ))),
        3,
    )
}

#[test]
#[ignore = "requires the normal Product, owned CLAP/VST3 sidechain fixtures, and an audio output device; emits a quiet test tone for one minute"]
fn native_mixed_device_playback_soak() -> anyhow::Result<()> {
    const SOAK_GAINS: [f32; 4] = [0.25, 0.375, 0.4375, 0.3125];
    let file = |name| -> anyhow::Result<PathBuf> {
        let path = PathBuf::from(std::env::var_os(name).with_context(|| format!("set {name}"))?);
        ensure!(
            path.is_absolute() && path.is_file(),
            "{name} must name an absolute file"
        );
        Ok(path)
    };
    let helper = file("MONDRIAN_CLAP_TEST_HELPER")?;
    ensure!(
        helper == file("MONDRIAN_VST3_TEST_HELPER")?,
        "use one normal Product"
    );
    let clap = Arc::new(InstalledClapAudioProcessorSpecResolver::new(
        helper.clone(),
    )?);
    let vst3 = Arc::new(InstalledVst3AudioProcessorSpecResolver::new(helper)?);
    let clap_classes = clap.install_library(file("MONDRIAN_CLAP_SIDECHAIN_TEST_PLUGIN")?)?;
    let vst3_classes = vst3.install_plugin(file("MONDRIAN_VST3_SIDECHAIN_TEST_PLUGIN")?)?;
    let [clap_class] = clap_classes.as_slice() else {
        anyhow::bail!("expected one CLAP sidechain class");
    };
    let [vst3_class] = vst3_classes.as_slice() else {
        anyhow::bail!("expected one VST3 sidechain class");
    };
    ensure!(clap_class.plugin_id == "org.mondrian.fixture.sidechain");
    ensure!(vst3_class.name == "Mondrian Sidechain Fixture");
    let render = reference_render_contract();
    let mut processors = Vec::with_capacity(SOAK_GAINS.len());
    for [clap_gain, vst3_gain] in SOAK_GAINS.as_chunks::<2>().0 {
        processors.push(clap.create_instance(
            &clap_class.plugin_id,
            render,
            Some(clap_sidechain_configuration(*clap_gain)),
        )?);
        processors.push(vst3.create_instance(
            &vst3_class.class_id,
            render,
            Some(vst3_sidechain_configuration(0, f64::from(*vst3_gain))),
        )?);
    }
    verify_device_playback(
        "CLAP/VST3",
        &SOAK_GAINS,
        processors,
        AppState::with_native_audio_catalogs(clap, vst3),
        60,
    )
}

fn vst3_chain(
    catalog: &DiscoveredVst3AudioProcessorSpecResolver,
    gains: &[f32],
) -> Vec<AudioProcessorInstance> {
    gains
        .iter()
        .map(|gain| {
            catalog
                .create_instance(
                    &catalog.descriptors()[0].class_id,
                    reference_render_contract(),
                    Some(vst3_sidechain_configuration(0, f64::from(*gain))),
                )
                .expect("owned VST3 latency fixture")
        })
        .collect()
}

fn measure_refills(
    format: &str,
    processors: Vec<AudioProcessorInstance>,
    resolver: Arc<dyn AudioProcessorResolver>,
) {
    let config = AudioPlaybackConfig {
        sample_rate: RATE,
        channel_layout: AudioChannelLayout::Stereo,
        ..AudioPlaybackConfig::product_default()
    };
    let chunk = config.chunk_frames;
    let warm_chunks = config.high_watermark_frames / chunk;
    let scenario = Scenario {
        mode: 0,
        chunk,
        watermark: warm_chunks * chunk,
        capture_windows: warm_chunks + REFILLS,
        capture_clears: 8,
        output_capacity: config.high_watermark_frames,
        lookahead: 3 * processors.len() as i64,
    };
    // The fixtures delay 2 * gain * main by three samples per instance.
    // In the public output the prepared chain compensates the full delay.
    let gain: f32 = GAINS[..processors.len()].iter().map(|gain| 2. * gain).product();
    let count = processors.len();
    let (_directory, library, mut sequence) = native_gain_media_fixture_with_samples(
        scenario.watermark + (REFILLS + 1) * chunk,
        input_sample,
    );
    sequence.settings.audio_sample_rate = RATE;
    sequence.settings.audio_channel_layout = AudioChannelLayout::Stereo;
    sequence.audio_program.outputs[0].strip.pre_fader.processors = processors.into();

    let mut state = AppState::with_audio_processor_resolver(resolver);
    let output = install_software_output(&mut state, config, scenario);
    state.test_set_sequence(Some(sequence));
    state.test_set_asset_library(Some(library));
    let generation = start_software_playback(&mut state, &output);
    let warmed = fill_to_watermark(&mut state, generation, scenario);
    assert_eq!(warmed.media_anchor.unwrap().sample(), 0);
    assert_eq!(warmed.next_start_sample, scenario.watermark as i64);
    let observed_at = state.playback_observation_instant_anchor;

    // The consumer is deterministic. Wall time measures App/Media refill
    // turnaround, including poll observation, with real native processors.
    let mut costs = Vec::with_capacity(REFILLS);
    let mut consumed = 0;
    for round in 1..=REFILLS {
        while consumed < round * chunk {
            let callback = (round * chunk - consumed).min(INACTIVE_CALLBACK_FRAMES);
            let frames = output.lock().consume(callback, observed_at);
            for frame in frames {
                for (actual, input) in frame.into_iter().zip(input_sample(consumed)) {
                    assert!(
                        (actual - input * gain).abs() <= 1e-6,
                        "{format} x{count} public sample {consumed}: {actual} != {}",
                        input * gain,
                    );
                }
                consumed += 1;
            }
        }
        let started = Instant::now();
        loop {
            let snapshot = poll_audio_playback_at_for_test(&mut state, observed_at, false).unwrap();
            let complete = snapshot.in_flight == 0
                && snapshot.output.unwrap().buffered_frames == scenario.watermark;
            if complete {
                costs.push(started.elapsed());
            }
            assert_healthy(snapshot, generation);
            if complete {
                assert_eq!(
                    snapshot.next_start_sample,
                    warmed.next_start_sample + (round * chunk) as i64
                );
                break;
            }
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "{format} refill stalled: {snapshot:?}"
            );
            std::thread::yield_now();
        }
    }
    assert_eq!(output.lock().windows.len(), scenario.capture_windows);
    assert!(state.shutdown_audio_playback_and_wait().all_workers_terminated());

    costs.sort_unstable();
    let chunk_time = Duration::from_secs_f64(chunk as f64 / f64::from(RATE));
    let percentile = |percent: usize| costs[(costs.len() * percent).div_ceil(100) - 1].as_micros();
    println!(
        "native Playback {format} x{count}: {REFILLS} refills, {consumed} PCM frames matched, \
         chunk={chunk}, buffered={}, P50/P95/P99/max={}/{}/{}/{}us, above-chunk={}",
        scenario.watermark,
        percentile(50),
        percentile(95),
        percentile(99),
        costs.last().unwrap().as_micros(),
        costs.iter().filter(|&&cost| cost > chunk_time).count(),
    );
}

fn verify_device_playback(
    format: &str,
    gains: &[f32],
    processors: Vec<AudioProcessorInstance>,
    mut state: AppState,
    active_seconds: usize,
) -> anyhow::Result<()> {
    const AMPLITUDE: f32 = 1.0 / 64.0;
    let count = processors.len();
    assert_eq!(count, gains.len());
    let expected_peak = AMPLITUDE * gains.iter().map(|gain| 2. * gain).product::<f32>();
    let source_frames = (active_seconds + 9) * RATE as usize;
    let (_directory, library, mut sequence) =
        native_gain_media_fixture_with_samples(source_frames, |frame| {
            let phase = (frame % 120) as f32 / 120.0;
            let sample = AMPLITUDE * (std::f32::consts::TAU * phase).sin();
            [sample, -sample]
        });
    sequence.settings.audio_sample_rate = RATE;
    sequence.settings.audio_channel_layout = AudioChannelLayout::Stereo;
    let track = sequence.audio_tracks[0].id;
    let track_strip = &mut sequence.audio_program.track_channels.get_mut(&track).unwrap().strip;
    track_strip.input_trim_db = 0.0;
    track_strip.fader_db = 0.0;
    track_strip.fader_automation = None;
    let output = &mut sequence.audio_program.outputs[0];
    let output_id = output.id;
    output.strip.input_trim_db = 0.0;
    output.strip.fader_db = 0.0;
    output.strip.fader_automation = None;
    output.strip.pre_fader.processors = processors.into();
    sequence.audio_program.routes = vec![AudioRoute::new(
        AudioRouteSource::Track {
            track_id: track,
            port: AudioChannelStripOutputPort::PostMute,
        },
        AudioRouteDestination::Output(output_id),
    )]
    .into();
    state.test_set_sequence(Some(sequence));
    state.test_set_asset_library(Some(library));

    let observation = (|| {
        let start = Instant::now();
        state.play()?;
        let play_time = start.elapsed();
        observe_device_playback(&mut state, output_id, expected_peak, active_seconds as u64)
            .with_context(|| {
                format!(
                    "Play returned after {play_time:?}; observation ended at {:?}",
                    start.elapsed()
                )
            })
    })();
    let pause = state.pause();
    let shutdown = state.shutdown_audio_playback_and_wait();
    let observation = observation.with_context(|| format!("{format} x{count} device playback"));
    ensure!(
        shutdown.all_workers_terminated(),
        "{shutdown:?}; observation: {observation:?}"
    );
    let observation = observation?;
    pause?;
    println!("native device Playback {format} x{count}: {observation}");
    Ok(())
}

fn observe_device_playback(
    state: &mut AppState,
    program: ProgramOutputId,
    expected_peak: f32,
    active_seconds: u64,
) -> anyhow::Result<serde_json::Value> {
    let deadline = Instant::now() + Duration::from_secs(active_seconds + 27);
    let mut first: Option<(AudioPlaybackSnapshot, RealtimeAudioOutputSnapshot)> = None;
    let (audio, output, before, consumed) = loop {
        state.advance_playback_clock_at(Instant::now());
        state.pump_audio_output().with_context(|| {
            let audio = state.audio_playback_snapshot();
            format!(
                "device startup/playback: priming={}, master={:?}, audio={:?}, next_sample={}, in_flight={}, device_buffer_callbacks={:?}",
                state.is_playback_priming(), state.playback_clock_master(), audio.state,
                audio.next_start_sample, audio.in_flight, audio.output.map(|o| (o.buffered_frames, o.callback_count)),
            )
        })?;
        let audio = state.audio_playback_snapshot();
        ensure!(
            audio.render_substitution_count == 0
                && audio.render_generation_recovery_count == 0
                && audio.underrun_recovery_count == 0
                && audio.active_interval_underrun_frames == 0
                && audio.output_lifecycle.lost_count == 0
                && audio.output.is_none_or(
                    |output| !output.stream_failed && output.stream_underrun_frames == 0
                ),
            "device playback reported a failure or underrun: {audio:?}"
        );
        let clock = state.playback_clock_master();
        let active = audio.output.filter(|output| {
            output.active
                && output.active_callback_consumed_frames > 0
                && audio.state == AudioPlaybackState::Active
                && clock == Some(ClockMaster::AudioDevice)
        });
        match (first, active) {
            (None, Some(output)) => first = Some((audio, output)),
            (Some((initial, before)), Some(output)) => {
                ensure!(
                    audio.generation == initial.generation
                        && output.stream_generation == before.stream_generation
                        && output.contract == before.contract,
                    "device stream or PCM generation changed: {audio:?}"
                );
                let consumed = output
                    .active_callback_consumed_frames
                    .checked_sub(before.active_callback_consumed_frames)
                    .context("active device frame counter regressed")?;
                if consumed >= active_seconds * u64::from(output.contract.sample_rate) {
                    ensure!(
                        output.callback_count > before.callback_count
                            && audio.next_start_sample > initial.next_start_sample,
                        "missing callback or refill progress: {audio:?}"
                    );
                    break (audio, output, before, consumed);
                }
            }
            (Some(_), None) => anyhow::bail!("lost the running device clock: {audio:?}, {clock:?}"),
            (None, None) => {}
        }
        ensure!(
            Instant::now() < deadline,
            "device playback did not converge: {audio:?}, {clock:?}"
        );
        std::thread::sleep(Duration::from_millis(2));
    };
    let path = state
        .active_audio_monitoring_path_evidence()
        .context("missing program-to-device delivery evidence")?;
    ensure!(
        path.stream_generation == output.stream_generation,
        "{audio:?}"
    );
    let frame = state.latest_audio_meter_frame().context("missing native program meter frame")?;
    let readings = &frame
        .target(AudioMeterTarget::ProgramOutput(program))
        .context("missing prepared Program Output meter")?
        .channels;
    ensure!(
        readings.len() == 2
            && readings
                .iter()
                .all(|reading| (reading.sample_peak_linear - expected_peak).abs() < 1e-6),
        "native Program Output peak: {readings:?}, expected {expected_peak}"
    );
    Ok(serde_json::json!({
        "host": path.device.host_name,
        "rate": output.contract.sample_rate,
        "stream_rate": path.device.stream_sample_rate,
        "buffer_frames": path.device.buffer_frames,
        "last_callback_frames": output.last_callback_frames,
        "callbacks": output.callback_count - before.callback_count,
        "consumed_frames": consumed,
        "underrun_frames": output.underrun_frames(),
        "program_peak": readings[0].sample_peak_linear,
    }))
}
