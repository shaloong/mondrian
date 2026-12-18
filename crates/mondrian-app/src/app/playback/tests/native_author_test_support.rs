//! Shared native authoring fixtures using software output and real plugin workers.

use super::*;

pub(super) struct ColdNativeControl {
    pub(super) state: AppState,
    pub(super) _directory: tempfile::TempDir,
    pub(super) output: Arc<parking_lot::Mutex<NativeHoldPlatformState>>,
    pub(super) renderer: std::sync::Weak<TimelineAudioPcmRenderer>,
}

pub(super) fn prepare_app_native_control_with_instance(
    clap: Arc<mondrian_audio::InstalledClapAudioProcessorSpecResolver>,
    vst3: Arc<mondrian_audio::InstalledVst3AudioProcessorSpecResolver>,
    config: mondrian_media::AudioPlaybackConfig,
    instance: mondrian_timeline::audio::AudioProcessorInstance,
    initialize: impl FnOnce(&mut Sequence, &Arc<AssetLibrary>, &std::path::Path),
) -> ColdNativeControl {
    let mut state = AppState::with_native_audio_catalogs(clap, vst3);
    // App construction leaves the default device manager dormant.
    // Never poll it; close the original workers before replacing output.
    assert!(state.shutdown_audio_playback_and_wait().all_workers_terminated());
    let mut snapshot = audio_snapshot();
    snapshot.active = false;
    snapshot.buffered_frames = 0;
    let output = Arc::new(parking_lot::Mutex::new(NativeHoldPlatformState {
        snapshot,
        revision: 0,
        acknowledged: 0,
        auto_acknowledge: true,
        queued: 0,
    }));
    state.audio_playback = AppAudioPlayback::Available(Box::new(
        AudioPlayback::with_output(config, Box::new(NativeHoldPlatformOutput(output.clone())))
            .expect("original Media workers with no-device software output"),
    ));
    let directory = tempfile::tempdir().expect("actual Project Asset Library");
    let library = AssetLibrary::open(directory.path().join("library")).unwrap();
    let mut sequence = Sequence::new("App cold native closure");
    // The software output and native fixture define these inputs. Sequence
    // defaults are not the behavior under test.
    sequence.settings.audio_sample_rate = config.sample_rate;
    sequence.settings.audio_channel_layout = config.channel_layout;
    let unity = mondrian_timeline::audio::AudioChannelStrip {
        input_trim_db: 0.0,
        pre_fader: Default::default(),
        fader_db: 0.0,
        fader_automation: None,
        post_fader: Default::default(),
    };
    for channel in sequence.audio_program.track_channels.values_mut() {
        channel.strip = unity.clone();
    }
    for output in &mut sequence.audio_program.outputs {
        output.strip = unity.clone();
    }
    sequence.audio_program.outputs[0].strip.pre_fader.processors.push(instance);
    initialize(&mut sequence, &library, directory.path());
    state.test_set_sequence(Some(sequence));
    state.test_set_asset_library(Some(library));

    // The fixture setters install Project data only. Bind the original
    // stopped Engine before native construction, as production authoring
    // does, so the first editor commit need not perform an initial seek.
    assert_eq!(
        state.playback_engine.snapshot().state,
        mondrian_playback::TransportState::Stopped
    );
    assert!(state.native_audio_renderer.is_none());
    state
        .synchronize_playback_authoring_binding()
        .expect("bind the actual Sequence before cold native construction");
    assert_eq!(
        state.playback_engine.sequence_id(),
        state.active_sequence_id()
    );
    let bound = state.playback_engine.snapshot();
    assert_eq!(bound.state, mondrian_playback::TransportState::Paused);
    assert_eq!(bound.position.frame, 0);
    assert!(state.native_audio_renderer.is_none());
    let prepared = state.audio_playback_snapshot();
    assert_eq!(prepared.in_flight, 0);
    assert_eq!(prepared.next_start_sample, 0);
    assert_eq!(prepared.output.expect("software output").buffered_frames, 0);
    assert_eq!(output.lock().queued, 0);
    let history = state.authoring.as_ref().unwrap().history().diagnostics();
    assert_eq!(history.undo_entries, 0);
    assert_eq!(history.pending_entries, 0);

    // Exactly one original App -> Timeline/Delivery/Runtime construction,
    // with its actual installed composite resolver and Playback registrar.
    let source = state
        .audio_playback_renderer("cold native joint control")
        .expect("actual App cold constructor")
        .expect("the selected native processor requires execution");
    assert!(source.renderer.native_observations_supported());
    let weak = Arc::downgrade(&source.renderer);
    state
        .commit_audio_playback("cold native joint control", audio_anchor(0), Some(source))
        .expect("one original App commit and Media prepare");
    assert!(state
        .native_audio_renderer
        .as_ref()
        .is_some_and(|installed| { std::sync::Weak::ptr_eq(installed, &weak) }));
    ColdNativeControl {
        state,
        _directory: directory,
        output,
        renderer: weak,
    }
}

// Explicit fixture extent, independent of project defaults.
pub(super) const GAIN_SOURCE_FRAMES: u32 = 32;

pub(super) fn initialize_nonzero_audio(
    sequence: &mut Sequence,
    library: &Arc<AssetLibrary>,
    root: &std::path::Path,
) {
    initialize_nonzero_audio_frames(sequence, library, root, GAIN_SOURCE_FRAMES);
}

pub(super) fn initialize_nonzero_audio_frames(
    sequence: &mut Sequence,
    library: &Arc<AssetLibrary>,
    root: &std::path::Path,
    frames: u32,
) {
    use std::io::Write;
    let rate = sequence.settings.audio_sample_rate;
    assert!(matches!(
        sequence.settings.audio_channel_layout,
        AudioChannelLayout::Mono | AudioChannelLayout::Stereo
    ));
    let channels = u16::try_from(sequence.settings.audio_channel_layout.channel_count()).unwrap();
    let align = channels.checked_mul(4).unwrap();
    let bytes = frames.checked_mul(u32::from(align)).unwrap();
    let path = root.join("author-roundtrip.wav");
    let mut wave = std::io::BufWriter::new(std::fs::File::create(&path).expect("create WAV"));
    for bytes in [
        b"RIFF".as_slice(),
        &(36 + bytes).to_le_bytes(),
        b"WAVEfmt ",
        &16_u32.to_le_bytes(),
        &3_u16.to_le_bytes(),
        &channels.to_le_bytes(),
        &rate.to_le_bytes(),
        &rate.checked_mul(u32::from(align)).unwrap().to_le_bytes(),
        &align.to_le_bytes(),
        &32_u16.to_le_bytes(),
        b"data",
        &bytes.to_le_bytes(),
    ] {
        wave.write_all(bytes).expect("WAV header");
    }
    for _ in 0..frames {
        for channel in 0..channels {
            let sample = if channel == 0 { 0.25_f32 } else { -0.25_f32 };
            wave.write_all(&sample.to_le_bytes()).expect("source channel");
        }
    }
    wave.flush().expect("complete bounded source");
    drop(wave);
    let path = std::fs::canonicalize(path).expect("canonical WAV source");
    let asset = library
        .commit_media_probe(
            mondrian_assets::AssetMediaProbeCandidate::new(
                path.clone(),
                mondrian_core::MediaFileFingerprint::capture(&path),
                mondrian_media::probe_media_info(&path).expect("actual WAV probe"),
            )
            .expect("actual source candidate"),
            None,
        )
        .expect("register source in the same Project library");
    sequence
        .add_media_audio_clip(
            sequence.audio_tracks[0].id,
            mondrian_timeline::Clip::new(
                asset,
                TimelineTime::ZERO,
                TimelineTime::new(i64::from(frames), i64::from(rate)).unwrap(),
            )
            .expect("actual Clip"),
            mondrian_core::AudioSourceComponentId::primary(),
        )
        .expect("initial source assembly before native owner or GUI authoring");
}

pub(super) fn assert_export_refuses_pending_native_audio(state: &mut AppState) {
    use crate::app::exporting::TimelineExportRequest;
    use mondrian_export::preset::{ExportOutputPolicy, ExportPreset, TimelineExportRange};

    let directory = tempfile::tempdir().unwrap();
    let output = directory.path().join("pending-audio");
    let jobs_before = state.export_jobs_snapshot().len();
    let frame = state.current_frame();
    let error = state
        .enqueue_timeline_export(TimelineExportRequest {
            preset: ExportPreset::audio_stems_pcm24(),
            sequence_id: state.active_sequence_id(),
            range: TimelineExportRange::WorkArea {
                start_frame: frame,
                end_frame_exclusive: frame + 1,
            },
            output_path: output.clone(),
            output_policy: ExportOutputPolicy::CreateNew,
            broadcast_qc: None,
            regulatory_pse: None,
            frozen_ancillary: None,
        })
        .expect_err("unacknowledged native parameters and state cannot be frozen into Export");
    assert!(
        error.to_string().contains("原生音频插件确认当前参数与状态"),
        "{error:#}"
    );
    assert_eq!(state.export_jobs_snapshot().len(), jobs_before);
    assert!(!output.exists());
}
