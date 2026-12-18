//! Published CLAP oversampling change through the immutable PCM stem queue.

use super::native_transport_output::{decode_output_pcm, write_source_with_samples};
use super::*;
use mondrian_audio::{
    AudioProcessorResolver, DiscoveredClapAudioProcessorSpecResolver,
    IsolatedAudioProcessorResolver,
};
use mondrian_core::ExactAutomationCurve;
use mondrian_timeline::audio::{
    AudioChannelStrip, AudioChannelStripOutputPort, AudioProcessorInstance, AudioProgramOutput,
    AudioRoute, AudioRouteDestination, AudioRouteSource, ProgramOutputMainSource,
};

pub(super) const RATE: u32 = 48_000;
pub(super) const FRAME_RATE: Rational = Rational::FPS_25;
const IMPULSE_LEVEL: f32 = 0.125;
const IMPULSES: [usize; 3] = [173, 12_739, 34_907];

#[test]
#[ignore = "requires current Product, FFmpeg, and published Dusk Audio 4K EQ 2 CLAP 1.0.6"]
fn production_queue_published_clap_latency_change_publishes_two_aligned_stems() {
    let wet_pcm = render_eq_stems(None, 0.0);
    assert_sample_aligned_1x(&wet_pcm);
}

pub(super) fn assert_sample_aligned_1x(wet_pcm: &[[f32; 2]]) {
    let first = IMPULSES[0];
    let leading = wet_pcm[..first].iter().position(|frame| *frame != [0.0; 2]);
    assert_eq!(
        leading,
        None,
        "wet pre-impulse PCM: {:?}",
        &wet_pcm[first - 34..first + 6]
    );
    for index in IMPULSES {
        let [left, right] = wet_pcm[index];
        assert!(
            left > IMPULSE_LEVEL && right < -IMPULSE_LEVEL * 0.5,
            "author gain and sample alignment at {index}: {left}, {right}"
        );
        assert!(
            wet_pcm[index - 1][0].abs() < left * 0.01,
            "no early wet impulse at {index}"
        );
        assert!(
            wet_pcm[index + 1][0].abs() < left * 0.01,
            "wet impulse peak at {index}"
        );
    }
}

#[test]
#[ignore = "requires current Product, FFmpeg, published 4K EQ 2 CLAP 1.0.6 and captured 1x plugin state"]
fn production_queue_published_clap_latency_growth_matches_cold_stems() {
    let state = std::fs::read(
        std::env::var_os("MONDRIAN_DUSK_1X_STATE").expect("state saved by published CLAP at 1x"),
    )
    .unwrap();
    let cold = render_eq_stems(None, 2.0);
    let edited = render_eq_stems(Some(state), 2.0);
    let first_difference = cold.iter().zip(&edited).position(|(a, b)| a != b);
    let first_peak = |pcm: &[[f32; 2]]| {
        (0..2 * IMPULSES[0])
            .max_by(|&a, &b| pcm[a][0].abs().total_cmp(&pcm[b][0].abs()))
            .unwrap()
    };
    println!(
        "cold peak {}, changed peak {}",
        first_peak(&cold),
        first_peak(&edited)
    );
    assert_eq!(
        first_difference,
        None,
        "wet PCM differs from a cold 4x instance at {:?}",
        first_difference.map(|i| (i, cold[i], edited[i]))
    );
    assert!(cold[IMPULSES[0] - 3..=IMPULSES[0] + 3]
        .iter()
        .any(|frame| frame[0] > IMPULSE_LEVEL));
    println!("latency growth matches a cold 4x instance across 48,000 stereo frames");
}

fn render_eq_stems(state: Option<Vec<u8>>, oversampling: f64) -> Vec<[f32; 2]> {
    let (instance, resolver) = discover_eq(state);
    render_published_eq_stems(instance, resolver, oversampling, 6.0)
}

pub(super) fn discover_eq(
    state: Option<Vec<u8>>,
) -> (AudioProcessorInstance, Arc<dyn AudioProcessorResolver>) {
    let asset_path = |key| PathBuf::from(std::env::var_os(key).expect("native test material"));
    let catalog = Arc::new(
        DiscoveredClapAudioProcessorSpecResolver::discover(
            asset_path("MONDRIAN_CLAP_TEST_HELPER"),
            [asset_path("MONDRIAN_DUSK_EQ_CLAP")],
        )
        .unwrap(),
    );
    let [descriptor]: [_; 1] = catalog.descriptors().try_into().expect("one published plugin");
    assert!(descriptor.name.contains("4K EQ"), "{descriptor:?}");
    assert_eq!(descriptor.version.as_deref(), Some("1.0.6"));
    let instance = catalog
        .create_instance(
            &descriptor.plugin_id,
            reference_plugin_export_contract(),
            state,
        )
        .unwrap();
    (
        instance,
        Arc::new(IsolatedAudioProcessorResolver::new(catalog)),
    )
}

#[test]
#[ignore = "requires published 4K EQ 2 CLAP 1.0.6 and a matching REAPER PCM24 reference"]
fn production_queue_published_clap_matches_reference_host_pcm() {
    let (instance, resolver) = discover_eq(None);
    assert_reference_host_pcm(instance, resolver, "CLAP");
}

pub(super) fn assert_reference_host_pcm(
    instance: AudioProcessorInstance,
    resolver: Arc<dyn AudioProcessorResolver>,
    format: &str,
) {
    let reference = PathBuf::from(
        std::env::var_os("MONDRIAN_DUSK_EQ_REAPER_REFERENCE").expect("REAPER PCM24 directory"),
    );
    let expected = decode_output_pcm(&reference.join(format!("{format}.wav")));
    let wet = render_published_processor_stems(instance, resolver, FRAME_RATE.num, input, false);
    assert_eq!(expected.len(), wet.len() * 2 * size_of::<f32>());
    assert!(wet.iter().flatten().any(|sample| *sample != 0.0));
    const PCM24_LSB: f32 = 1.0 / 8_388_608.0;
    let mut max_error = 0.0_f32;
    for (sample, (actual, expected)) in
        wet.iter().flatten().zip(expected.chunks_exact(4)).enumerate()
    {
        let expected = f32::from_le_bytes(expected.try_into().unwrap());
        let error = (actual - expected).abs();
        assert!(
            error <= PCM24_LSB,
            "{format} sample {sample}: {actual} vs {expected}"
        );
        max_error = max_error.max(error);
    }
    println!(
        "{format} matches the reference host at all {} frames (max error {} PCM24 LSB)",
        wet.len(),
        max_error / PCM24_LSB
    );
}

pub(super) fn render_published_eq_stems(
    mut instance: AudioProcessorInstance,
    resolver: Arc<dyn AudioProcessorResolver>,
    oversampling: f64,
    output_gain: f64,
) -> Vec<[f32; 2]> {
    for (label, value) in [("Oversampling", oversampling), ("Output Gain", output_gain)] {
        let (id, parameter) = instance
            .parameters
            .iter_mut()
            .find(|(_, parameter)| parameter.ui.display_name.as_deref() == Some(label))
            .expect("published EQ author parameter");
        parameter
            .set_automation(ExactAutomationCurve::new(id.clone(), value).unwrap())
            .unwrap();
    }
    render_published_processor_stems(instance, resolver, FRAME_RATE.num, input, true)
}

pub(super) fn render_published_processor_stems(
    instance: AudioProcessorInstance,
    resolver: Arc<dyn AudioProcessorResolver>,
    end_frame_exclusive: i64,
    signal: impl Fn(usize) -> [f32; 2],
    include_dry: bool,
) -> Vec<[f32; 2]> {
    assert!(ffmpeg_is_available_for_test());
    // Whole-second sources keep the original clip extent for short work areas.
    // Require an exact sample grid rather than rounding the expected stem.
    assert!(end_frame_exclusive > 0);
    let ticks = end_frame_exclusive * FRAME_RATE.den * i64::from(RATE);
    assert_eq!(ticks % FRAME_RATE.num, 0);
    let sample_count = usize::try_from(ticks / FRAME_RATE.num).unwrap();
    let seconds = u32::try_from(sample_count.div_ceil(RATE as usize)).unwrap();
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source.wav");
    let output = directory.path().join("output.wavstems");
    write_source_with_samples(&source, RATE, seconds, &signal);
    let mut config = dummy_config(&output.to_string_lossy());
    config.timeline.range = TimelineExportRange::WorkArea { start_frame: 0, end_frame_exclusive };
    config.preset = crate::preset::ExportPreset::audio_stems_pcm24();
    let sequence = &mut config.timeline.sequence;
    sequence.settings.frame_rate = FRAME_RATE;
    sequence.settings.audio_sample_rate = RATE;
    sequence.settings.audio_channel_layout = AudioChannelLayout::Stereo;
    let track = sequence.audio_tracks[0].id;
    let asset = AssetId::new();
    let component = AudioSourceComponentId::primary();
    let duration = TimelineTime::new(i64::from(seconds), 1).unwrap();
    sequence
        .add_media_audio_clip(
            track,
            Clip::new(asset, TimelineTime::ZERO, duration).unwrap(),
            component,
        )
        .unwrap();
    let dry = include_dry.then_some(sequence.audio_program.outputs[0].id);
    let wet = if include_dry {
        let wet = mondrian_core::ProgramOutputId::new();
        let mut strip = AudioChannelStrip::default();
        strip.pre_fader.processors.push(instance);
        sequence.audio_program.outputs.push(AudioProgramOutput {
            id: wet,
            name: "4K EQ 2 wet".into(),
            main_source: ProgramOutputMainSource::RoutedInputs,
            strip,
        });
        sequence.audio_program.routes.push(AudioRoute::new(
            AudioRouteSource::Track {
                track_id: track,
                port: AudioChannelStripOutputPort::PostMute,
            },
            AudioRouteDestination::Output(wet),
        ));
        wet
    } else {
        let output = &mut sequence.audio_program.outputs[0];
        output.strip.pre_fader.processors.push(instance);
        output.id
    };
    let mut dependency = test_media_dependency(
        source.clone(),
        None,
        AssetMediaInterpretation::default(),
        None,
    );
    dependency.audio_components.insert(
        component,
        mondrian_media::AudioSourceSelection::new(
            0,
            mondrian_media::info::ChannelLayout::Stereo,
            MediaFileFingerprint::capture(&source),
        ),
    );
    config.timeline.media.insert(asset, dependency);

    let queue = RenderQueue::new_with_audio_processor_resolver(resolver);
    let job = queue.enqueue(RenderJob::new(config)).expect("immutable audio-stem queue job");
    assert!(wait_until(30_000, || queue.list_jobs().iter().any(
        |candidate| candidate.id == job && candidate.status.is_terminal()
    )));
    let report = queue.list_jobs().into_iter().find(|candidate| candidate.id == job).unwrap();
    let shutdown = queue.shutdown_and_wait(Duration::from_secs(2));
    assert!(
        matches!(report.status, JobStatus::Completed),
        "{:?}",
        report.status
    );
    assert!(shutdown.all_resources_released(), "{shutdown:?}");
    assert_eq!(shutdown.audio_source_owners_started, 1);
    assert_eq!(shutdown.audio_source_owners_closed, 1);
    let native_children = shutdown.audio_native_children.children_registered;
    if include_dry {
        assert!(native_children > 0);
    } else {
        assert_eq!(
            native_children, 2,
            "one capability probe and one processing Worker for the only Program"
        );
    }

    let manifest: serde_json::Value = serde_json::from_slice(
        &std::fs::read(output.join(crate::audio_stems::AUDIO_STEM_MANIFEST_FILE_NAME)).unwrap(),
    )
    .unwrap();
    let wet_index = usize::from(include_dry);
    assert_eq!(manifest["stems"].as_array().unwrap().len(), wet_index + 1);
    let samples = |index, id| {
        let bytes = decode_output_pcm(&output.join(crate::audio_stems::stem_file_name(index, id)));
        assert_eq!(bytes.len(), sample_count * 2 * size_of::<f32>());
        bytes
            .chunks_exact(8)
            .map(|frame| {
                [
                    f32::from_le_bytes(frame[..4].try_into().unwrap()),
                    f32::from_le_bytes(frame[4..].try_into().unwrap()),
                ]
            })
            .collect::<Vec<_>>()
    };
    if let Some(dry) = dry {
        for (frame, pcm) in samples(0, dry).into_iter().enumerate() {
            assert_eq!(pcm, signal(frame), "dry source sample {frame}");
        }
    }
    let wet_pcm = samples(wet_index, wet);
    assert!(wet_pcm.iter().flatten().all(|sample| sample.is_finite()));
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 2);
    wet_pcm
}

fn input(frame: usize) -> [f32; 2] {
    if IMPULSES.contains(&frame) {
        [IMPULSE_LEVEL, -IMPULSE_LEVEL * 0.5]
    } else {
        [0.0; 2]
    }
}
