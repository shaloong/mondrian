use super::*;
use anyhow::{ensure, Context};
use mondrian_audio::{
    probe_clap_plugin_registration, probe_vst3_plugin_registration, AudioDeliveryMappingKind,
    AudioRenderContract, DiscoveredVst3AudioProcessorSpecResolver,
};
use mondrian_core::{AudioSourceComponentId, ExactAutomationCurve, MediaFileFingerprint};
use mondrian_timeline::AudioProcessorInstance;
use std::path::PathBuf;

const LAYOUT: AudioChannelLayout = AudioChannelLayout::Surround71;
const IMPULSE_SPACING: usize = 1024;
// The private PipeWire ALSA endpoint interleaves rear positions before center/LFE.
const DEVICE_LANES: [usize; 8] = [0, 1, 4, 5, 2, 3, 6, 7];

fn material(name: &str) -> PathBuf {
    PathBuf::from(std::env::var_os(name).expect("surround test material"))
}

fn surround_contract() -> AudioRenderContract {
    AudioRenderContract {
        sample_rate: RATE,
        channel_layout: LAYOUT,
        ..reference_render_contract()
    }
}

#[test]
#[ignore = "requires released ADB Room Mics Surround CLAP and a paced PipeWire 7.1 capture PCM"]
fn published_clap_surround_reaches_the_device_without_channel_substitution() -> anyhow::Result<()> {
    let (resolver, instance) = room_mics(false)?;
    let pcm = capture_published_surround(resolver, instance, 1)?;
    let impulses: Vec<_> = pcm
        .iter()
        .enumerate()
        .filter(|(_, channels)| channels.iter().any(|&sample| sample != 0.0))
        .collect();
    ensure!(
        impulses.len() == DEVICE_LANES.len(),
        "observed {} impulses",
        impulses.len()
    );
    for (channel, (&lane, &(at, frame))) in DEVICE_LANES.iter().zip(&impulses).enumerate() {
        let mut expected = [0.0; 8];
        expected[lane] = 0.125;
        ensure!(*frame == expected, "speaker {channel}: {frame:?}");
        ensure!(
            at - impulses[0].0 == channel * IMPULSE_SPACING,
            "speaker {channel} timing"
        );
    }
    Ok(())
}

#[test]
#[ignore = "requires released ADB Room Mics Surround CLAP and a paced PipeWire 7.1 capture PCM"]
fn published_clap_surround_delivers_wet_side_audio_while_the_device_advances() -> anyhow::Result<()>
{
    let (resolver, instance) = room_mics(true)?;
    let pcm = capture_published_surround(resolver, instance, 4)?;
    ensure!(
        pcm.iter().flatten().all(|sample| sample.is_finite()),
        "non-finite wet PCM"
    );
    let side_peak = pcm.iter().map(|frame| frame[6].abs().max(frame[7].abs())).fold(0.0, f32::max);
    // The authored media excites only front-left. Side output proves wet DSP.
    ensure!(side_peak > 1e-4, "no wet side response: {side_peak}");
    println!("Room Mics 4.16 wet side peak {side_peak:.8}");
    Ok(())
}

fn room_mics(
    wet: bool,
) -> anyhow::Result<(Arc<dyn AudioProcessorResolver>, AudioProcessorInstance)> {
    const CLASS: &str = "com.adbrecords.roommics.surround";
    let product = material("MONDRIAN_CLAP_TEST_HELPER");
    let plugin = material("MONDRIAN_ADB_ROOM_MICS_CLAP");
    let catalog = Arc::new(DiscoveredClapAudioProcessorSpecResolver::discover(
        product.clone(),
        [plugin.clone()],
    )?);
    let render = surround_contract();
    let registration = probe_clap_plugin_registration(&product, &plugin, CLASS, render, None)?;
    let mix = registration
        .parameters
        .iter()
        .find(|parameter| parameter.name == "Mix")
        .context("Room Mics Mix parameter")?;
    let mix_id = mix.parameter_id()?;
    let value = if wet { mix.max_value } else { mix.min_value };
    let mut instance = catalog.create_instance(CLASS, render, None)?;
    instance
        .parameters
        .get_mut(&mix_id)
        .context("Room Mics authored Mix")?
        .set_automation(ExactAutomationCurve::new(mix_id, value)?)?;
    Ok((
        Arc::new(IsolatedAudioProcessorResolver::new(catalog)),
        instance,
    ))
}

#[test]
#[ignore = "requires released IEM MultiEQ VST3 and a paced PipeWire 7.1 capture PCM"]
fn published_vst3_surround_filters_each_device_speaker() -> anyhow::Result<()> {
    let product = material("MONDRIAN_VST3_TEST_HELPER");
    let plugin = material("MONDRIAN_IEM_MULTIEQ_VST3");
    let catalog = Arc::new(DiscoveredVst3AudioProcessorSpecResolver::discover(
        product.clone(),
        [plugin.clone()],
    )?);
    let descriptor = catalog
        .descriptors()
        .into_iter()
        .find(|item| item.name == "MultiEQ")
        .context("published MultiEQ class")?;
    let render = surround_contract();
    let registration =
        probe_vst3_plugin_registration(&product, &plugin, &descriptor.class_id, render, None)?;
    let mut instance = catalog.create_instance(&descriptor.class_id, render, None)?;
    let mut set = |name: &str, value| -> anyhow::Result<()> {
        let parameter = registration
            .parameters
            .iter()
            .find(|p| p.name.trim() == name)
            .with_context(|| format!("MultiEQ parameter {name}"))?;
        let id = parameter.parameter_id()?;
        instance
            .parameters
            .get_mut(&id)
            .context("MultiEQ authored parameter")?
            .set_automation(ExactAutomationCurve::new(id, value)?)?;
        Ok(())
    };
    set("Bypass", 0.0)?;
    set("Number of input channels", 0.0)?;
    for band in 1..=6 {
        set(&format!("Filter Enablement {band}"), f64::from(band == 2))?;
    }
    set("Filter Type 2", 0.5)?;
    set("Filter Frequency 2", 0.375)?;
    set("Filter Q 2", 0.2)?;
    set("Filter Gain 2", 0.95)?;

    let pcm = capture_published_surround(
        Arc::new(IsolatedAudioProcessorResolver::new(catalog)),
        instance,
        1,
    )?;
    let epsilon = f32::EPSILON * 2.0;
    let first = pcm
        .iter()
        .position(|channel| channel[0].abs() > epsilon)
        .context("MultiEQ never reached the left output")?;
    ensure!(
        pcm[first + 1..].iter().take(127).any(|frame| frame[0].abs() > 1e-3),
        "missing EQ filter response"
    );
    for (speaker, &lane) in DEVICE_LANES.iter().enumerate() {
        let onset = first + speaker * IMPULSE_SPACING;
        for (frame, channels) in pcm.iter().enumerate() {
            let reference = frame.checked_sub(onset).map_or(0.0, |offset| pcm[first + offset][0]);
            let observed = channels[lane];
            ensure!(
                (observed - reference).abs() <= epsilon,
                "speaker {speaker} at {frame}: {observed} != {reference}"
            );
        }
    }
    Ok(())
}

fn capture_published_surround(
    resolver: Arc<dyn AudioProcessorResolver>,
    instance: AudioProcessorInstance,
    monitoring_seconds: u64,
) -> anyhow::Result<Vec<[f32; 8]>> {
    let source = material("MONDRIAN_SURROUND_SOURCE").canonicalize()?;
    let capture = material("MONDRIAN_ALSA_CAPTURE");
    let directory = tempfile::tempdir()?;
    let library = AssetLibrary::open(directory.path().join("library"))?;
    let asset_id = library.commit_media_probe(
        mondrian_assets::AssetMediaProbeCandidate::new(
            source.clone(),
            MediaFileFingerprint::capture(&source),
            mondrian_media::probe_media_info(&source)?,
        )?,
        None,
    )?;
    let mut sequence = Sequence::new("Native plugin surround monitoring");
    sequence.settings.audio_sample_rate = RATE;
    sequence.settings.audio_channel_layout = LAYOUT;
    let track = sequence.audio_tracks[0].id;
    sequence.add_media_audio_clip(
        track,
        mondrian_timeline::Clip::new(
            asset_id,
            TimelineTime::ZERO,
            TimelineTime::new(i64::try_from(monitoring_seconds)? + 2, 1)?,
        )?,
        AudioSourceComponentId::primary(),
    )?;
    sequence
        .audio_program
        .track_channels
        .get_mut(&track)
        .context("audio track")?
        .strip
        .pre_fader
        .processors
        .push(instance);
    let program = sequence.audio_program.outputs[0].id;
    let mut state = AppState::with_audio_processor_resolver_and_output_layout(resolver, LAYOUT);
    state.test_set_sequence(Some(sequence));
    state.test_set_asset_library(Some(library));
    let result: anyhow::Result<()> = (|| {
        state.play()?;
        finish_software_video_preroll(&mut state);
        let monitored_frames = monitoring_seconds * u64::from(RATE);
        let monitoring_window = 0..i64::try_from(monitored_frames)?;
        surge_note_release::observe_device_windows(
            &mut state,
            program,
            [monitoring_window],
            monitored_frames,
        )?;
        let path = state.active_audio_monitoring_path_evidence().context("surround device path")?;
        ensure!(path.delivery.target_layout == LAYOUT);
        ensure!(path.delivery.mapping_kind == AudioDeliveryMappingKind::Identity);
        ensure!(
            path.device.contract.channel_semantics
                == mondrian_media::RealtimeAudioChannelSemantics::LinuxAlsaSpeakerMap
        );
        ensure!(
            path.device.contract.sample_format == mondrian_media::RealtimeAudioSampleFormat::F32
        );
        Ok(())
    })();
    let shutdown = state.shutdown_audio_playback_and_wait();
    ensure!(
        shutdown.all_workers_terminated(),
        "device shutdown: {shutdown:?}"
    );
    result?;

    let raw = std::fs::read(capture)?;
    let frame_bytes = size_of::<[f32; 8]>();
    ensure!(raw.len().is_multiple_of(frame_bytes));
    Ok(raw
        .chunks_exact(frame_bytes)
        .map(|bytes| {
            std::array::from_fn::<_, 8, _>(|lane| {
                let start = lane * size_of::<f32>();
                f32::from_ne_bytes(bytes[start..start + size_of::<f32>()].try_into().unwrap())
            })
        })
        .collect())
}
