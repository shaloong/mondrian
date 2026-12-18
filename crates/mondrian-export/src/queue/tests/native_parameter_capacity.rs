//! Actual high-parameter native processing through the production export owner.
//! This qualifies delivery PCM, not encoded artifacts, GUI, physical RT or speed.

use super::*;
use mondrian_audio::{
    probe_clap_note_processing_offer, AudioProcessorResolver,
    DiscoveredClapAudioProcessorSpecResolver, DiscoveredVst3AudioProcessorSpecResolver,
    IsolatedAudioProcessorResolver,
};
use mondrian_core::{AudioNoteId, AudioNoteLaneId, AuthoringList, MusicalTimeReference};
use mondrian_timeline::audio::{AudioNote, AudioNoteLane, AudioNoteTarget, AudioProcessorInstance};
use mondrian_timeline::{
    AudioProcessorOutputPort, AudioRoute, AudioRouteDestination, AudioRouteSource,
};

fn native_path(name: &str) -> PathBuf {
    PathBuf::from(std::env::var_os(name).expect("native qualification input"))
}

#[test]
#[ignore = "current normal Product, real Surge XT VST3, original native process-tree supervisor"]
fn production_export_delivery_keeps_high_parameter_native_state_and_note_pcm() {
    let catalog = Arc::new(
        DiscoveredVst3AudioProcessorSpecResolver::discover(
            native_path("MONDRIAN_VST3_TEST_HELPER"),
            [native_path("MONDRIAN_SURGE_XT_VST3_DLL")],
        )
        .expect("real native descriptor discovery"),
    );
    let descriptor = catalog
        .descriptors()
        .into_iter()
        .find(|p| p.name == "Surge XT")
        .expect("supplied third-party instrument")
        .clone();
    let instance = catalog
        .create_instance(
            &descriptor.class_id,
            reference_plugin_export_contract(),
            None,
        )
        .expect("capture native default state with the full parameter directory");
    assert_production_export_note_pcm(
        instance,
        &IsolatedAudioProcessorResolver::new(catalog),
        (&descriptor.name, descriptor.version.as_deref()),
        "vst3.note-input.0",
        "production-export-high-parameter-vst3",
    );
}

#[test]
#[ignore = "current normal Product, real Surge XT CLAP, original native process-tree supervisor"]
fn production_export_delivery_keeps_high_parameter_clap_state_and_note_pcm() {
    let helper = native_path("MONDRIAN_CLAP_TEST_HELPER");
    let library = native_path("MONDRIAN_SURGE_XT_CLAP_DLL");
    let catalog = Arc::new(
        DiscoveredClapAudioProcessorSpecResolver::discover(helper.clone(), [library.clone()])
            .expect("real native CLAP descriptor discovery"),
    );
    let descriptor = catalog
        .descriptors()
        .into_iter()
        .find(|p| p.name == "Surge XT")
        .expect("supplied third-party CLAP instrument")
        .clone();
    let render = reference_plugin_export_contract();
    let instance = catalog
        .create_instance(&descriptor.plugin_id, render, None)
        .expect("capture full native CLAP state and parameter directory");
    let offer = probe_clap_note_processing_offer(
        &helper,
        &library,
        &descriptor.plugin_id,
        render,
        instance.opaque_state.as_deref().map(Vec::as_slice),
    )
    .expect("probe this restored CLAP instance's actual Note ports and completion contract");
    let port = offer.notes.contract.ports.first().expect("negotiated native Note input");
    assert_production_export_note_pcm(
        instance,
        &IsolatedAudioProcessorResolver::new(catalog),
        (&descriptor.name, descriptor.version.as_deref()),
        &port.port_key,
        "production-export-high-parameter-clap",
    );
}

fn assert_production_export_note_pcm(
    instance: AudioProcessorInstance,
    resolver: &dyn AudioProcessorResolver,
    plugin: (&str, Option<&str>),
    input_port_key: &str,
    case: &str,
) {
    let parameter_count = instance.parameters.len();
    assert!(
        parameter_count > 64,
        "the supplied instrument must cover the original dense export conflict"
    );
    let state_bytes = instance.opaque_state.as_ref().expect("captured native state").len();
    assert!(
        instance.parameters.values().all(|p| p.automation.is_none()),
        "retain native ownership; do not clear parameters or synthesize constants"
    );
    let processor_id = instance.id;
    let mut timeline = dummy_config("unused-native-delivery.wav").timeline;
    let rate = 48_000;
    timeline.sequence.settings.frame_rate = Rational::FPS_24;
    timeline.sequence.settings.audio_sample_rate = rate;
    timeline.sequence.settings.audio_channel_layout = AudioChannelLayout::Stereo;
    timeline.range = TimelineExportRange::WorkArea { start_frame: 0, end_frame_exclusive: 24 };
    timeline.sequence.audio_program.set_constant_musical_time_reference(Some(
        MusicalTimeReference::new(TimelineTime::ZERO, TimelineTime::new(1, 2).unwrap()).unwrap(),
    ));
    let track = timeline.sequence.audio_tracks[0].id;
    timeline
        .sequence
        .audio_program
        .track_channels
        .get_mut(&track)
        .unwrap()
        .strip
        .pre_fader
        .processors
        .push(instance);
    let on = rate / 16;
    let off = rate / 4;
    let time = |sample| TimelineTime::new(i64::from(sample), i64::from(rate)).unwrap();
    timeline.sequence.audio_program.note_lanes.push(AudioNoteLane {
        schema_version: 1,
        id: AudioNoteLaneId::new(),
        target: AudioNoteTarget {
            track_id: track,
            processor_id,
            // Format-specific identity comes from the caller; actual preparation
            // still revalidates the restored native port and completion contract.
            input_port_key: input_port_key.to_owned(),
        },
        notes: AuthoringList::from(vec![AudioNote {
            id: AudioNoteId::new(),
            start: time(on),
            end: time(off),
            channel: 0,
            key: 60,
            on_velocity: 0.75,
            off_velocity: 0.25,
            initial_pressure: None,
            pressure_points: None,
            initial_tuning: None,
            parameter_modulations: None,
            tuning_points: None,
        }]),
    });
    let output_id = timeline.sequence.audio_program.outputs[0].id;
    timeline.sequence.audio_program.routes.clear();
    timeline.sequence.audio_program.routes.push(AudioRoute::new(
        AudioRouteSource::ProcessorOutput { processor_id, port: AudioProcessorOutputPort::Main },
        AudioRouteDestination::Output(output_id),
    ));
    refresh_test_execution_snapshot(&mut timeline, true);
    let prepared = timeline
        .prepared_execution()
        .and_then(|snapshot| snapshot.audio())
        .and_then(|audio| audio.outputs().next())
        .expect("actual frozen export output");
    let range = compute_timeline_render_range(&timeline).unwrap();
    let grant = service::ExportExecutionResourcePolicy::default().audio_runtime_grant;
    let delivery = prepare_timeline_audio_delivery(
        &timeline,
        prepared,
        range,
        rate,
        AudioChannelLayout::Stereo,
        &Arc::new(AudioSourceCache::new(rate)),
        grant,
        resolver,
        None,
    )
    .expect("prepare the production export delivery within the original default grant");
    let contract = delivery.program_render_contract();
    let footprint = delivery.resource_footprint();
    let cancellation = ExecutionCancellationToken::new();
    let mut owned = audio_delivery::ExportAudioDelivery::new(delivery, &cancellation).unwrap();
    owned
        .enter_state(0, &cancellation)
        .expect("original Source and Fresh state entry");
    let mut pcm = vec![f32::NAN; rate as usize * 2];
    let mut start = 0;
    let mut calls = 0;
    while start < rate as usize {
        let frames = contract.max_block_frames.min(rate as usize - start);
        owned
            .render_into_cancellable(
                AudioRenderRequest {
                    transport_activity: None,
                    start_sample: start as i64,
                    frames,
                },
                &mut pcm[start * 2..(start + frames) * 2],
                &cancellation,
            )
            .expect("original export owner must execute every requested native block");
        start += frames;
        calls += 1;
    }
    assert!(
        pcm.iter().all(|sample| sample.is_finite()),
        "all requested PCM must be produced"
    );
    assert!(
        pcm[..on as usize * 2].iter().all(|sample| *sample == 0.0),
        "the known captured patch must not sound before its authored Note"
    );
    assert!(
        pcm[on as usize * 2..off as usize * 2].iter().any(|sample| *sample != 0.0),
        "native Note processing must reach export Main PCM"
    );
    drop(owned);
    println!(
        "{}",
        serde_json::json!({
            "case":case, "plugin":plugin.0, "version":plugin.1,
            "parameters":parameter_count, "state_bytes":state_bytes,
            "note_port_key":input_port_key,
            "rate":rate, "frames":rate, "max_block_frames":contract.max_block_frames,
            "native_calls":calls, "native_owned_parameters":true, "default_grant":true,
            "host_processor_session_bytes":footprint.processor_session_bytes,
            "whole_native_heap_qualified":false, "encoded_artifacts_qualified":false,
            "realtime_qualified":false,
        })
    );
}
