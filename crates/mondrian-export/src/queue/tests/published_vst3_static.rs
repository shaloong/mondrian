//! Published VST3 parameter preparation and automation through Export.

use super::published_clap_reprepare::{
    assert_reference_host_pcm, assert_sample_aligned_1x, render_published_eq_stems,
    render_published_processor_stems,
};
use super::*;
use mondrian_audio::{DiscoveredVst3AudioProcessorSpecResolver, IsolatedAudioProcessorResolver};
use mondrian_core::{
    AutomationSegmentInterpolation, ExactAutomationCurve, ExactAutomationKeyframe,
};

fn discover_eq() -> Arc<DiscoveredVst3AudioProcessorSpecResolver> {
    let path = |key| PathBuf::from(std::env::var_os(key).expect("native test material"));
    Arc::new(
        DiscoveredVst3AudioProcessorSpecResolver::discover(
            path("MONDRIAN_VST3_TEST_HELPER"),
            [path("MONDRIAN_DUSK_EQ_VST3")],
        )
        .unwrap(),
    )
}

fn create_effect(
    catalog: &DiscoveredVst3AudioProcessorSpecResolver,
) -> mondrian_timeline::AudioProcessorInstance {
    let [descriptor]: [_; 1] = catalog.descriptors().try_into().expect("one published plugin");
    assert_eq!(descriptor.name, "4K EQ 2");
    assert_eq!(descriptor.version.as_deref(), Some("1.0.6"));
    catalog
        .create_instance(
            &descriptor.class_id,
            reference_plugin_export_contract(),
            None,
        )
        .unwrap()
}

#[test]
#[ignore = "requires current Product, FFmpeg, and published Dusk Audio 4K EQ 2 VST3 1.0.6"]
fn production_queue_published_vst3_static_latency_change_publishes_aligned_stems() {
    let catalog = discover_eq();
    let wet = render_published_eq_stems(
        create_effect(&catalog),
        Arc::new(IsolatedAudioProcessorResolver::new(catalog)),
        0.0,
        0.625,
    );
    assert_sample_aligned_1x(&wet);
}

#[test]
#[ignore = "requires published 4K EQ 2 VST3 1.0.6 and a matching REAPER PCM24 reference"]
fn production_queue_published_vst3_matches_reference_host_pcm() {
    let catalog = discover_eq();
    assert_reference_host_pcm(
        create_effect(&catalog),
        Arc::new(IsolatedAudioProcessorResolver::new(catalog)),
        "VST3",
    );
}

#[test]
#[ignore = "requires current Product, FFmpeg and both published 4K EQ 2 1.0.6 formats"]
fn production_queue_sustained_eq_agrees_across_formats() {
    use super::published_clap_reprepare::{discover_eq as discover_clap, FRAME_RATE, RATE};

    // Match the 60 s reference workload on the PCM24 grid. Identical input
    // across architectures does not imply identical vendor DSP across CPUs.
    let signal = |sample: usize| {
        let phase = (sample % RATE as usize) as f64 * std::f64::consts::TAU;
        let pcm24 = |v: f64| (v * 8_388_608.0).round_ties_even() as f32 / 8_388_608.0;
        [
            pcm24((phase * 440.0 / f64::from(RATE)).sin() * 0.25),
            pcm24((phase * 977.0 / f64::from(RATE)).cos() * 0.125),
        ]
    };
    let end = 60 * FRAME_RATE.num / FRAME_RATE.den;
    let (clap, resolver) = discover_clap(None);
    let reference = render_published_processor_stems(clap, resolver, end, signal, false);
    assert_eq!(reference.len(), 60 * RATE as usize);
    for (second, frames) in reference.chunks_exact(RATE as usize).enumerate() {
        for channel in 0..2 {
            assert!(
                frames.iter().any(|f| f[channel] != 0.0),
                "silent channel {channel} at second {second}"
            );
        }
        assert!(
            frames.iter().enumerate().any(|(i, frame)| *frame != signal(i)),
            "unexpected dry output at second {second}"
        );
    }

    let catalog = discover_eq();
    let actual = render_published_processor_stems(
        create_effect(&catalog),
        Arc::new(IsolatedAudioProcessorResolver::new(catalog)),
        end,
        signal,
        false,
    );
    assert_eq!(actual.len(), reference.len());
    for (sample, (clap, vst3)) in reference.iter().zip(&actual).enumerate() {
        assert_eq!(clap, vst3, "4K EQ 2 stereo frame {sample}");
    }
}

#[test]
#[ignore = "requires current Product, published 4K EQ 2 VST3 1.0.6 and independent offline SDK PCM"]
fn production_queue_published_vst3_automation_matches_offline_sdk_pcm() {
    const END_FRAME: i64 = 11;
    // 25 fps on the WAV stem fixture's 48 kHz grid: two 9,600-sample
    // requests followed by a 1,920-sample remainder.
    const SAMPLES: usize = 21_120;
    const PCM24_LSB: f32 = 1.0 / 8_388_608.0;
    let oracle = PathBuf::from(
        std::env::var_os("MONDRIAN_DUSK_EQ_DENSE_REFERENCE")
            .expect("offline SDK reference directory"),
    );
    let reference = std::fs::read(oracle.join("offline.f32le")).unwrap();
    assert_eq!(reference.len(), SAMPLES * size_of::<f32>());
    let latency: usize = std::fs::read_to_string(oracle.join("offline-latency.txt"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(
        latency > 0
            && latency <= reference_plugin_export_contract().public_output_lookahead_budget_frames
    );

    let catalog = discover_eq();
    let mut effect = create_effect(&catalog);
    let id = effect
        .parameters
        .iter()
        .find(|(_, parameter)| parameter.ui.display_name.as_deref() == Some("Output Gain"))
        .expect("published Output Gain parameter")
        .0
        .clone();
    let gain = |sample: usize| f64::from(0.375 + (sample % 96) as f32 / 384.0);
    let mut curve = ExactAutomationCurve::new(id, gain(0)).unwrap();
    let keys: Vec<_> = (0..SAMPLES + latency)
        .map(|sample| {
            let time = TimelineTime::new(sample as i64, 48_000).unwrap();
            let mut key = ExactAutomationKeyframe::linear(time, gain(sample));
            key.interpolation_to_next = AutomationSegmentInterpolation::Hold;
            key
        })
        .collect();
    curve.paste_keyframes(&keys).unwrap();
    effect.set_parameter_automation(curve).unwrap();

    let actual = render_published_processor_stems(
        effect,
        Arc::new(IsolatedAudioProcessorResolver::new(catalog)),
        END_FRAME,
        |sample| [((sample % 59) as i32 - 29) as f32 / 512.0; 2],
        true,
    );
    assert_eq!(actual.len(), SAMPLES);
    let mut peak = 0.0_f32;
    let mut max_error = 0.0_f32;
    for (sample, (frame, bytes)) in actual.iter().zip(reference.chunks_exact(4)).enumerate() {
        let expected = f32::from_le_bytes(bytes.try_into().unwrap());
        assert!(expected.is_finite());
        peak = peak.max(expected.abs());
        for channel in frame {
            let error = (channel - expected).abs();
            assert!(
                error <= PCM24_LSB,
                "sample {sample}: expected {expected}, got {channel}"
            );
            max_error = max_error.max(error);
        }
    }
    assert!(peak > 1e-4);
    println!("offline VST3 PCM24: {SAMPLES} stereo frames, max error {max_error}, reference latency {latency}");
}
