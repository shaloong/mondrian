//! Verify the nondefault CLAP port preset and routed PCM after a public Project reopen.
use super::native_author_test_support::{
    initialize_nonzero_audio, prepare_app_native_control_with_instance, ColdNativeControl,
    GAIN_SOURCE_FRAMES,
};
use super::*;
use mondrian_audio::{AudioProcessingMode, AudioRenderContract};
use mondrian_core::ExecutionCancellationToken;
use mondrian_media::{
    AudioPcmContinuity, AudioPcmRenderGeneration, AudioPcmRenderOutcome, AudioPcmRenderRequest,
    AudioPcmRenderer,
};
use mondrian_timeline::audio::{
    AudioProcessorOutputPort, AudioProcessorSidechainRoute, AudioRoute, AudioRouteDestination,
    AudioRouteSource,
};

#[test]
#[ignore = "requires the normal Product and native CLAP surround relay fixture"]
fn app_clap_preset_reopen_preserves_auxiliary_routing_and_pcm() {
    let material =
        |name| std::path::PathBuf::from(std::env::var_os(name).expect("native test material"));
    let helper = material("MONDRIAN_CLAP_TEST_HELPER");
    let clap = Arc::new(
        mondrian_audio::InstalledClapAudioProcessorSpecResolver::new(helper.clone()).unwrap(),
    );
    let vst3 =
        Arc::new(mondrian_audio::InstalledVst3AudioProcessorSpecResolver::new(helper).unwrap());
    clap.install_library(material("MONDRIAN_CLAP_SURROUND_TEST_PLUGIN")).unwrap();
    let config = mondrian_media::AudioPlaybackConfig {
        sample_rate: 48_000,
        channel_layout: AudioChannelLayout::Stereo,
        chunk_frames: 16,
        preroll_frames: 16,
        high_watermark_frames: 32,
        max_in_flight: 1,
        ..mondrian_media::AudioPlaybackConfig::product_default()
    };
    let render = AudioRenderContract {
        sample_rate: config.sample_rate,
        channel_layout: config.channel_layout,
        max_block_frames: config.chunk_frames,
        processing_mode: AudioProcessingMode::Realtime,
        processor_session_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
        public_output_lookahead_budget_frames:
            AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
        compensation_delay_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
    };
    let plugin_id = "org.mondrian.fixture.stereo-surround-relay";
    let offers = clap
        .audio_port_presets(
            plugin_id,
            render.channel_layout,
            &ExecutionCancellationToken::new(),
        )
        .unwrap();
    let selection = offers
        .iter()
        .find(|offer| offer.name.as_deref() == Some("Stereo with 5.1 Aux"))
        .expect("nondefault relay preset")
        .selection;
    let create = || {
        clap.create_instance_with_port_configuration(plugin_id, render, None, Some(selection))
            .unwrap()
    };
    let (producer, receiver) = (create(), create());
    let ColdNativeControl {
        mut state,
        _directory,
        output,
        renderer: old_renderer,
    } = prepare_app_native_control_with_instance(
        clap.clone(),
        vst3.clone(),
        config,
        producer,
        |sequence, library, root| {
            initialize_nonzero_audio(sequence, library, root);
            let source = sequence.audio_tracks[0].id;
            let destination = sequence.add_audio_track();
            let program = &mut sequence.audio_program;
            let producer = program.outputs[0].strip.pre_fader.processors.pop().unwrap();
            let (producer_id, receiver_id) = (producer.id, receiver.id);
            for (track, instance) in [(source, producer), (destination, receiver)] {
                let strip = &mut program.track_channels.get_mut(&track).unwrap().strip;
                strip.fader_db = 0.0;
                strip.pre_fader.processors.push(instance);
            }
            program.sidechain_routes.push(AudioProcessorSidechainRoute::new(
                AudioRouteSource::ProcessorOutput {
                    processor_id: producer_id,
                    port: AudioProcessorOutputPort::Auxiliary {
                        bus_key: "clap.audio-output.2".into(),
                    },
                },
                receiver_id,
                "clap.audio-input.1",
            ));
            program.routes.clear();
            program.routes.push(AudioRoute::new(
                AudioRouteSource::ProcessorOutput {
                    processor_id: receiver_id,
                    port: AudioProcessorOutputPort::Main,
                },
                AudioRouteDestination::Output(program.outputs[0].id),
            ));
        },
    );
    let expected = state.active_sequence().unwrap().clone();
    let old_session = state.authoring_session_id().unwrap();
    let files = tempfile::tempdir().unwrap();
    let archive = files.path().join("explicit-clap-preset.mdp");
    state.save_project_file_as(archive.clone()).unwrap();
    state.close_project().unwrap();
    assert!(state.shutdown_audio_playback_and_wait().all_workers_terminated());
    assert!(old_renderer.upgrade().is_none());
    assert_eq!(output.lock().queued, 0);

    let mut fresh = AppState::with_native_audio_catalogs(clap, vst3);
    assert!(fresh.shutdown_audio_playback_and_wait().all_workers_terminated());
    let mut snapshot = audio_snapshot();
    snapshot.active = false;
    snapshot.buffered_frames = 0;
    fresh.audio_playback = AppAudioPlayback::Available(Box::new(
        AudioPlayback::with_output(
            config,
            Box::new(NativeHoldPlatformOutput(Arc::new(parking_lot::Mutex::new(
                NativeHoldPlatformState {
                    snapshot,
                    revision: 0,
                    acknowledged: 0,
                    auto_acknowledge: true,
                    queued: 0,
                },
            )))),
        )
        .unwrap(),
    ));
    fresh.open_project_file(archive).unwrap();
    assert_ne!(fresh.authoring_session_id(), Some(old_session));
    assert!(fresh.active_sequence().unwrap().author_state_eq_ignoring_revision(&expected));
    fresh.synchronize_playback_authoring_binding().unwrap();
    let source = fresh
        .audio_playback_renderer("explicit CLAP preset after Project reopen")
        .unwrap()
        .unwrap();
    let renderer = source.renderer.clone();
    fresh
        .commit_audio_playback("explicit CLAP preset", audio_anchor(0), Some(source))
        .unwrap();
    let generation = AudioPcmRenderGeneration::new(fresh.audio_playback_snapshot().generation);
    let cancel = ExecutionCancellationToken::new();
    let total_frames = GAIN_SOURCE_FRAMES as usize;
    for start in (0..total_frames).step_by(config.chunk_frames) {
        let frames = config.chunk_frames.min(total_frames - start);
        let AudioPcmRenderOutcome::Rendered(buffer) = renderer
            .render(
                AudioPcmRenderRequest {
                    transport_activity: None,
                    loop_position: None,
                    start_sample: start as i64,
                    frame_count: frames,
                    sample_rate: config.sample_rate,
                    channel_layout: config.channel_layout,
                    continuity: if start == 0 {
                        AudioPcmContinuity::Enter(generation)
                    } else {
                        AudioPcmContinuity::Continue(generation)
                    },
                },
                &cancel,
            )
            .expect("fresh source executes both explicit preset instances")
        else {
            panic!("expected fresh routed PCM");
        };
        assert_eq!(buffer.channel_layout, config.channel_layout);
        assert_eq!(buffer.samples.len(), frames * 2);
        for frame in buffer.samples.chunks_exact(2) {
            assert_eq!(frame, &[0.125, -0.125]);
        }
    }
    let reopened_renderer = Arc::downgrade(&renderer);
    drop(renderer);
    fresh.close_project().unwrap();
    assert!(fresh.shutdown_audio_playback_and_wait().all_workers_terminated());
    assert!(reopened_renderer.upgrade().is_none());
}
