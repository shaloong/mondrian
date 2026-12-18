use super::{
    assert_healthy, finish_software_video_preroll, install_software_output,
    reference_render_contract, start_software_playback, AppState, AudioPlaybackConfig,
    CaptureState, Scenario, RATE,
};
use anyhow::{ensure, Context};
use mondrian_audio::{
    probe_clap_note_processing_offer, probe_vst3_plugin_registration, AudioMeterTarget,
    InstalledClapAudioProcessorSpecResolver, InstalledVst3AudioProcessorSpecResolver,
};
use mondrian_core::{
    AssetId, AudioChannelLayout, AudioNoteId, AudioNoteLaneId, AuthoringList, Color,
    ExactAutomationCurve, MusicalTimeReference, ProgramOutputId, Rational, TimelineTime, TrackId,
};
use mondrian_media::{AudioPlaybackEvent, AudioPlaybackState};
use mondrian_timeline::{
    audio::{
        AudioNote, AudioNoteLane, AudioNoteTarget, AudioProcessorInstance, AudioProcessorNoteRoute,
        AudioProcessorOutputPort, AudioRoute, AudioRouteDestination, AudioRouteSource,
    },
    Clip, Sequence,
};
use parking_lot::Mutex;
use std::{
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

const BLOCK: usize = 256;
const NOTE_ON: usize = BLOCK + BLOCK / 2 - 1;
const NOTE_OFF: usize = 32 * BLOCK + 1;
const CAPTURE_FRAMES: usize = 2 * RATE as usize;
const WATERMARK: usize = 4 * BLOCK;
const TRANSPORT_PROBE_FRAMES: usize = 8 * BLOCK;

#[test]
#[ignore = "requires matching normal Product and Surge XT 1.3.4 CLAP"]
fn native_surge_clap_note_off_releases_in_playback() {
    let (clap, vst3, sequence) = surge_clap_case();
    let _ = assert_released(clap, vst3, sequence);
}

#[test]
#[ignore = "requires matching Product and unmodified awva Electric Piano CLAP"]
fn native_clap_backward_seek_retires_a_sounding_piano_voice() {
    let (clap, vst3, sequence) = awva_piano_case(4).unwrap();
    let mut app = AppState::with_native_audio_catalogs(clap, vst3);
    let interval = TRANSPORT_PROBE_FRAMES;
    // The first seek interrupts DSP before the Note Off can enter the worker,
    // even with the software device's complete FIFO already filled.
    let note_end = sequence.audio_program.note_lanes[0].notes[0].end;
    assert!(TimelineTime::new((interval + WATERMARK) as i64, i64::from(RATE)).unwrap() < note_end);
    let output = start_software_note_capture(&mut app, sequence, 4 * (interval + WATERMARK));
    let cold = capture_generation(&mut app, &output, 0, interval);
    assert!(mean_power(&cold[interval - BLOCK..]) > 1e-8);

    let replay = seek_and_capture_note(&mut app, &output, 0, 0);
    assert!(cold[..BLOCK].iter().all(|frame| *frame == [0.0; 2]));
    assert!(
        replay[..BLOCK].iter().all(|frame| *frame == [0.0; 2]),
        "the previous voice survived a seek into an event-free block"
    );
    assert!(mean_power(&replay[interval - BLOCK..]) > 1e-8);

    let frames_per_second = Rational::FPS_24.num / Rational::FPS_24.den;
    let chased = seek_and_capture_note(&mut app, &output, 1, i64::from(RATE) / frames_per_second);
    assert!(mean_power(&chased[interval - BLOCK..]) > 1e-8);
    let after_note = seek_and_capture_note(&mut app, &output, frames_per_second, i64::from(RATE));
    assert!(after_note.iter().all(|frame| *frame == [0.0; 2]));
    assert!(app.shutdown_audio_playback_and_wait().all_workers_terminated());
    assert!(!output.lock().overflow);
}

#[test]
#[ignore = "requires matching Product, awva Electric Piano 0.1.0 and a physical output device"]
fn native_clap_backward_seek_retires_a_sounding_piano_voice_on_device() -> anyhow::Result<()> {
    let (clap, vst3, mut sequence) = awva_piano_case(6)?;
    let rate = i64::from(RATE);
    let note = &mut sequence.audio_program.note_lanes[0].notes[0];
    // The latest Program meter can already be at the end of the preroll
    // when the first callback runs. Leave room for whole meter blocks
    // after preroll, before Note On, and while the note is held.
    note.start = TimelineTime::new(3, 2)?;
    let note_off_seconds = 4;
    note.end = TimelineTime::new(note_off_seconds, 1)?;
    let quiet = rate / 2..rate * 5 / 4;
    let sounding = rate * 7 / 4..rate * 5 / 2;
    with_device_playback_in_scope((clap, vst3, sequence), false, |state, program| {
        let ([cold, held], stream, _) =
            observe_device_windows(state, program, [quiet.clone(), sounding.clone()], 0)?;
        ensure!(
            cold == 0.0 && held > 1e-4,
            "initial piano: quiet {cold:e}, held {held:e}"
        );
        let prior = state.audio_playback_snapshot();
        ensure!(
            prior.next_start_sample < note_off_seconds * rate,
            "Note Off reached the render queue"
        );

        state.seek(0)?;
        let retired = state.audio_playback_snapshot();
        let sink = retired.output.context("backward Seek lost the device")?;
        ensure!(retired.generation == prior.generation + 1);
        ensure!(
            sink.stream_generation == stream && !sink.active && sink.buffered_frames == 0,
            "backward Seek did not retire the old device interval: {sink:?}"
        );
        await_device_seek_preparation(state, 0)?;
        let generation = prior.generation + 2;
        ensure!(
            state.current_frame() == 0 && state.audio_playback_snapshot().generation == generation
        );
        finish_software_video_preroll(state);
        let quiet_start = quiet.start;
        let ([after_seek, replay], seek_stream, _) =
            observe_device_windows(state, program, [quiet, sounding], 0)?;
        let resumed = state.audio_playback_snapshot();
        ensure!(resumed.generation == generation && seek_stream == stream);
        // Hidden audio preroll may discard a prefix to catch up with the
        // transport clock. Actual callbacks must still span the quiet window.
        let anchor = resumed.media_anchor.context("missing replay anchor")?.sample();
        ensure!(
            (0..=quiet_start).contains(&anchor),
            "replay device anchor {anchor}"
        );
        ensure!(
            after_seek == 0.0 && replay > 1e-4,
            "piano after backward Seek: quiet {after_seek:e}, replay {replay:e}"
        );
        println!(
            "Active piano before Seek {held:e}; backward entry {after_seek:e}; replay {replay:e}"
        );
        Ok(())
    })
}

fn awva_piano_case(duration_seconds: i64) -> anyhow::Result<NativeNotePlaybackCase> {
    const ID: &str = "com.sorbet-ai.awva.ep";
    let helper = material("MONDRIAN_CLAP_TEST_HELPER");
    let plugin = material("MONDRIAN_AWVA_EP_CLAP");
    let clap = Arc::new(InstalledClapAudioProcessorSpecResolver::new(
        helper.clone(),
    )?);
    let vst3 = Arc::new(InstalledVst3AudioProcessorSpecResolver::new(
        helper.clone(),
    )?);
    ensure!(clap
        .install_library(plugin.clone())?
        .iter()
        .any(|entry| { entry.plugin_id == ID && entry.version.as_deref() == Some("0.1.0") }));
    let render = mondrian_audio::AudioRenderContract {
        max_block_frames: BLOCK,
        ..reference_render_contract()
    };
    let instance = clap.create_instance(ID, render, None)?;
    let offer =
        probe_clap_note_processing_offer(&helper, &plugin, ID, render, Some(captured(&instance)))?;
    ensure!(offer.main_audio_input() == mondrian_audio::ClapMainAudioInput::Absent);
    let [port] = offer.notes.contract.ports.as_slice() else {
        anyhow::bail!("expected one Electric Piano Note input");
    };
    ensure!(port.completion == mondrian_audio::AudioNoteCompletionPolicy::NativeEnd);
    let sequence = note_sequence(
        instance,
        port.port_key.clone(),
        render.channel_layout,
        duration_seconds,
    );
    Ok((clap, vst3, sequence))
}

#[test]
#[ignore = "requires the current audio worker, Surge XT 1.3.4 CLAP, and FFmpeg"]
fn authored_clap_tuning_survives_preview_and_pcm24_work_area() {
    verify_authored_tuning_delivery(surge_clap_case());
}

#[test]
#[ignore = "requires the current audio worker, Steinberg SDK Note Expression Synth, and FFmpeg"]
fn authored_vst3_tuning_survives_preview_and_pcm24_work_area() {
    verify_authored_tuning_delivery(vst3_tuning_case("6EE65CD1B83A4AF480AA7929AEA6B8A0", 0.0).0);
}

#[test]
#[ignore = "requires the current audio worker, SDK Note Expression Synth and a native editor gesture"]
fn vst3_editor_tuning_range_expansion_reaches_the_held_playback_voice() {
    use crate::app::product_action::{AudioNativeEditorPayload, AudioProductAction, ProductAction};
    use mondrian_core::{AuthoringTimeDomain, DomainTime};
    use mondrian_timeline::audio::AudioNoteExpressionPoint;
    use mondrian_timeline::{
        AudioChannelStripOwner, AudioChannelStripRack, AudioProcessorRackAddress,
    };
    use std::io::Write as _;

    let cue = PathBuf::from(
        std::env::var_os("MONDRIAN_VST3_RANGE_EDITOR_CUE").expect("native editor cue path"),
    );
    assert!(cue.is_absolute() && !cue.exists());
    let time = |sample: usize| TimelineTime::new(sample as i64, i64::from(RATE)).unwrap();
    let range_edit = 48 * BLOCK;
    let expression_update = 112 * BLOCK;
    let release = 224 * BLOCK;
    let ((clap, vst3, mut sequence), range_id, wide_value) =
        vst3_tuning_case("41466D9BB0654576B641098F686371B3", 1.0);
    let note = &mut sequence.audio_program.note_lanes[0].notes[0];
    note.key = 69;
    note.start = time(BLOCK);
    note.end = time(release);
    note.initial_tuning = Some(1.0);
    note.tuning_points = Some(
        [AudioNoteExpressionPoint {
            offset: time(expression_update - BLOCK),
            value: 7.0,
        }]
        .into(),
    );

    let mut app = AppState::with_native_audio_catalogs(clap, vst3);
    let sequence_id = sequence.id;
    let track_id = sequence.audio_tracks[0].id;
    let instance = &sequence.audio_program.track_channels[&track_id].strip.pre_fader.processors[0];
    let processor_id = instance.id;
    let definition = instance.definition.clone();
    let output = start_software_note_capture(&mut app, sequence, CAPTURE_FRAMES + WATERMARK);
    let object = |app: &AppState| {
        let facts = super::cursor_facts(app);
        let renderer = app.native_audio_renderer.as_ref().unwrap().upgrade().unwrap();
        let lease = super::actual_native_lease(&renderer, &facts);
        let native = renderer.state.lock().delivery.observe_native_owner_object(lease).unwrap();
        (lease, native)
    };
    let mut before = None;
    let mut opened = None;
    let pcm = capture_generation_with_check(
        &mut app,
        &output,
        0,
        CAPTURE_FRAMES,
        |app, count, at| {
            if count == range_edit {
                before = Some(object(app));
                let editor = AudioNativeEditorPayload {
                    session_id: app.authoring_session_id().unwrap(),
                    sequence_id,
                    address: AudioProcessorRackAddress::ChannelStrip {
                        owner: AudioChannelStripOwner::Track { track_id },
                        rack: AudioChannelStripRack::PreFader,
                    },
                    occurrence: None,
                    processor_id,
                    definition: definition.clone(),
                    sequence_time: DomainTime::new(
                        AuthoringTimeDomain::Sequence(sequence_id),
                        time(count),
                    ),
                    open: true,
                };
                app.dispatch_product_action(ProductAction::Audio(
                    AudioProductAction::NativeEditor(editor.clone()),
                ))
                .unwrap();
                let generation = app.audio_playback_snapshot().generation;
                let value = |app: &AppState| {
                    app.active_sequence().unwrap().audio_program.track_channels[&track_id]
                        .strip
                        .pre_fader
                        .processors[0]
                        .parameters[&range_id]
                        .automation
                        .as_ref()
                        .unwrap()
                        .default_value
                };
                assert_ne!(value(app), wide_value);
                let deadline = Instant::now() + Duration::from_secs(90);
                let mut cued = false;
                let mut observed_editor = None;
                loop {
                    app.pump_audio_output_clocked_for_test(
                        &mut || at,
                        &mut |_, event| match event {
                            AudioPlaybackEvent::RenderGenerationInvalidated { reason, .. } => {
                                panic!("editor disrupted the held voice: {reason}");
                            }
                            AudioPlaybackEvent::NativeEditorObserved {
                                intent, outcome, ..
                            } => {
                                observed_editor = Some((intent.clone(), *outcome));
                            }
                            _ => {}
                        },
                    )
                    .unwrap();
                    assert_eq!(app.audio_playback_snapshot().generation, generation);
                    assert!(
                        !matches!(
                            &observed_editor,
                            Some((
                                _,
                                mondrian_core::NativeAudioEditorControlOutcome::Refused(_)
                            ))
                        ),
                        "native editor request refused before cue: {observed_editor:?}"
                    );
                    if !cued && app.native_audio_editor_surface_state(&editor) == (true, false) {
                        std::fs::OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .open(&cue)
                            .unwrap()
                            .write_all(b"Choose [-1, +1] Octave in the Note Expression Synth")
                            .unwrap();
                        cued = true;
                    }
                    if cued && value(app) == wide_value {
                        break;
                    }
                    assert!(Instant::now() < deadline,
                    "native Tuning Range edit was not adopted: cue={cued}, result={observed_editor:?}, surface={:?}, playback={:?}",
                    app.native_audio_editor_surface_state(&editor), app.audio_playback_snapshot());
                    std::thread::sleep(Duration::from_millis(2));
                }
                opened = Some(editor);
            }
            if count == expression_update + 8 * BLOCK {
                let (prior_lease, prior_object) =
                    before.take().expect("voice owner before editor edit");
                let (current_lease, current_object) = object(app);
                let prior = prior_lease.address();
                let current = current_lease.address();
                assert_eq!(current.root.session_id, prior.root.session_id);
                assert_eq!(current.local.session_id, prior.local.session_id);
                assert_eq!(current.occurrence, prior.occurrence);
                assert_eq!(current.epoch, prior.epoch);
                assert_ne!(current_lease.binding(), prior_lease.binding());
                assert!(
                    current_lease.installed_root_serial() > prior_lease.installed_root_serial()
                );
                assert_eq!(
                    current_object, prior_object,
                    "the live native voice owner must survive the edit"
                );
                let mut close = opened.take().expect("the native editor was opened");
                close.open = false;
                app.dispatch_product_action(ProductAction::Audio(
                    AudioProductAction::NativeEditor(close.clone()),
                ))
                .unwrap();
                let deadline = Instant::now() + Duration::from_secs(15);
                while app.native_audio_editor_surface_state(&close) != (false, false) {
                    app.pump_audio_output_clocked_for_test(&mut || at, &mut |_, _| {}).unwrap();
                    assert!(Instant::now() < deadline, "native editor did not close");
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
        },
    );
    assert!(app.shutdown_audio_playback_and_wait().all_workers_terminated());
    assert!(!output.lock().overflow);
    let checks = [
        (8 * BLOCK..range_edit - 4 * BLOCK, 70, 69),
        (
            range_edit + 8 * BLOCK..expression_update - 4 * BLOCK,
            70,
            76,
        ),
        (expression_update + 8 * BLOCK..release - 4 * BLOCK, 76, 71),
    ];
    for (window, pitch, alternative) in checks {
        let power = note_frequency_power(&pcm[window.clone()], RATE as usize, pitch);
        let other = note_frequency_power(&pcm[window.clone()], RATE as usize, alternative);
        assert!(
            power > 1e-8 && power > 16.0 * other,
            "PCM {window:?}: expected MIDI pitch {pitch}, signal {power:e}, comparison {other:e}"
        );
    }
    assert!(
        mean_power(&pcm[CAPTURE_FRAMES - 16 * BLOCK..]) < 1e-8,
        "the same held note must release after the range expansion"
    );
}

fn vst3_tuning_case(
    class: &str,
    range: f64,
) -> (NativeNotePlaybackCase, mondrian_core::ParameterId, f64) {
    let helper = material("MONDRIAN_VST3_TEST_HELPER");
    let library = material("MONDRIAN_VST3_NOTE_EXPRESSION_TEST_PLUGIN");
    let clap = Arc::new(InstalledClapAudioProcessorSpecResolver::new(helper.clone()).unwrap());
    let vst3 = Arc::new(InstalledVst3AudioProcessorSpecResolver::new(helper.clone()).unwrap());
    let installed = vst3.install_plugin(library.clone()).unwrap();
    assert!(installed.iter().any(|plugin| plugin.class_id == class));
    let render = mondrian_audio::AudioRenderContract {
        max_block_frames: BLOCK,
        ..reference_render_contract()
    };
    let mut instance = vst3.create_instance(class, render, None).unwrap();
    let registration =
        probe_vst3_plugin_registration(&helper, &library, class, render, Some(captured(&instance)))
            .unwrap();
    let [bus] = registration.event_bus_contract.inputs.as_slice() else {
        panic!("expected one SDK synth note input");
    };
    let port = format!("vst3.note-input.{}", bus.native_index);
    let range_descriptor = registration
        .parameters
        .iter()
        .find(|parameter| parameter.name == "Tuning Range")
        .unwrap();
    let range_id = range_descriptor.parameter_id().unwrap();
    let wide_value = range_descriptor.author_scalar_from_normalized(0.0).unwrap();
    for (name, normalized) in [
        ("Master Tuning", 0.5),
        ("Tuning Range", range),
        ("Noise Volume", 0.0),
        ("Sinus Volume", 1.0),
        ("Triangle Volume", 0.0),
        ("Square Volume", 0.0),
    ] {
        let descriptor = registration
            .parameters
            .iter()
            .find(|parameter| parameter.name == name)
            .unwrap_or_else(|| panic!("missing SDK synth parameter {name}"));
        let id = descriptor.parameter_id().unwrap();
        let value = descriptor.author_scalar_from_normalized(normalized).unwrap();
        let curve = ExactAutomationCurve::new(id.clone(), value).unwrap();
        instance.parameters.get_mut(&id).unwrap().set_automation(curve).unwrap();
    }
    (
        (
            clap,
            vst3,
            note_sequence(instance, port, render.channel_layout, 4),
        ),
        range_id,
        wide_value,
    )
}

fn verify_authored_tuning_delivery((clap, vst3, mut sequence): NativeNotePlaybackCase) {
    use mondrian_export::JobStatus;
    use mondrian_timeline::audio::AudioNoteExpressionPoint;

    let layout = sequence.settings.audio_channel_layout;
    assert_eq!(layout, AudioChannelLayout::Stereo);
    let rate = sequence.settings.audio_sample_rate as usize;
    let fps = sequence.settings.frame_rate;
    let frame_sample = |frame: i64| {
        assert_eq!(frame * fps.den * rate as i64 % fps.num, 0);
        (frame * fps.den * rate as i64 / fps.num) as usize
    };
    let (first_frame, last_frame) = (3, 7);
    let (first_sample, last_sample) = (frame_sample(first_frame), frame_sample(last_frame));
    let sample_time = |sample: usize| TimelineTime::new(sample as i64, rate as i64).unwrap();
    let score = &mut sequence.audio_program.note_lanes[0].notes;
    let dry = &mut score[0];
    dry.start = sample_time(BLOCK);
    dry.end = sample_time(last_sample + 2 * BLOCK);
    let base_key = i32::from(dry.key);
    let mut tuned = dry.clone();
    tuned.id = AudioNoteId::new();
    tuned.start = sample_time(2 * BLOCK);
    tuned.initial_tuning = Some(-8.0);
    tuned.tuning_points =
        Some([AudioNoteExpressionPoint { offset: sample_time(10 * BLOCK), value: 7.0 }].into());
    score.push(tuned);
    let app = AppState::with_native_audio_catalogs(clap.clone(), vst3.clone());
    let (preview, _) = capture_playback(app, sequence.clone(), false);

    let mut export = AppState::with_native_audio_catalogs(clap, vst3);
    export.test_set_sequence(Some(sequence));
    let temp = tempfile::tempdir().unwrap();
    let output = temp.path().join("tuning.wavstems");
    let status = export_pcm24_work_area(&mut export, &output, first_frame..last_frame);
    assert_eq!(status, JobStatus::Completed);
    let exported = decode_stereo_pcm24_stem(&output, rate, last_sample - first_sample);

    // Measure frequency independently of phase after both renders have
    // entered the same absolute interval.
    let compare = (2 * BLOCK)..(last_sample - first_sample - 2 * BLOCK);
    let preview_window = &preview[(first_sample + compare.start)..(first_sample + compare.end)];
    for (label, pcm) in [("preview", preview_window), ("export", &exported[compare])] {
        let [former, dry, tuned] =
            [-8, 0, 7].map(|offset| note_frequency_power(pcm, rate, base_key + offset));
        assert!(dry.min(tuned) > 1e-8 && dry.min(tuned) > 16.0 * former,
            "{label} must keep the dry voice and recover the current tuning: {former}, {dry}, {tuned}");
    }
}

fn export_pcm24_work_area(
    app: &mut AppState,
    output: &Path,
    frames: Range<i64>,
) -> mondrian_export::JobStatus {
    use crate::app::exporting::TimelineExportRequest;
    use mondrian_export::preset::{ExportOutputPolicy, ExportPreset, TimelineExportRange};

    let job_id = app
        .enqueue_timeline_export(TimelineExportRequest {
            preset: ExportPreset::audio_stems_pcm24(),
            sequence_id: None,
            range: TimelineExportRange::WorkArea {
                start_frame: frames.start,
                end_frame_exclusive: frames.end,
            },
            output_path: output.to_owned(),
            output_policy: ExportOutputPolicy::CreateNew,
            broadcast_qc: None,
            regulatory_pse: None,
            frozen_ancillary: None,
        })
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        app.poll_export_queue();
        let job = app.export_jobs_snapshot().into_iter().find(|job| job.id == job_id).unwrap();
        if job.status.is_terminal() {
            return job.status;
        }
        assert!(
            Instant::now() < deadline,
            "native work-area export timed out: {job:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn decode_stereo_pcm24_stem(output: &Path, rate: usize, samples: usize) -> Vec<[f32; 2]> {
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(output.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest["sample_rate"].as_u64(), Some(rate as u64));
    assert_eq!(manifest["sample_frames"].as_u64(), Some(samples as u64));
    let [stem] = manifest["stems"].as_array().unwrap().as_slice() else {
        panic!("expected one exported program output");
    };
    let wave = output.join(stem["file_name"].as_str().unwrap());
    let decoded = mondrian_media::ffmpeg_command()
        .unwrap()
        .args(["-nostdin", "-v", "error", "-xerror", "-i"])
        .arg(wave)
        .args(["-map", "0:a:0", "-c:a", "pcm_f32le", "-f", "f32le", "-"])
        .output()
        .unwrap();
    assert!(
        decoded.status.success(),
        "{}",
        String::from_utf8_lossy(&decoded.stderr)
    );
    assert_eq!(decoded.stdout.len(), samples * 8);
    decoded
        .stdout
        .chunks_exact(8)
        .map(|frame| {
            [
                f32::from_le_bytes(frame[..4].try_into().unwrap()),
                f32::from_le_bytes(frame[4..].try_into().unwrap()),
            ]
        })
        .collect()
}

fn note_frequency_power(pcm: &[[f32; 2]], sample_rate: usize, key: i32) -> f64 {
    let hz = 440.0 * 2.0_f64.powf(f64::from(key - 69) / 12.0);
    let phase_step = std::f64::consts::TAU * hz / sample_rate as f64;
    let (re, im) = pcm.iter().enumerate().fold((0.0, 0.0), |(re, im), (i, frame)| {
        let t = i as f64;
        let weight = 0.5 - 0.5 * (std::f64::consts::TAU * t / pcm.len() as f64).cos();
        let (sin, cos) = (phase_step * t).sin_cos();
        let value = f64::from(frame[0]) * weight;
        (re + value * cos, im + value * sin)
    });
    (re * re + im * im) / pcm.len().pow(2) as f64
}

fn surge_clap_case() -> NativeNotePlaybackCase {
    let helper = material("MONDRIAN_CLAP_TEST_HELPER");
    let library = material("MONDRIAN_SURGE_XT_CLAP_DLL");
    let clap = Arc::new(InstalledClapAudioProcessorSpecResolver::new(helper.clone()).unwrap());
    let vst3 = Arc::new(InstalledVst3AudioProcessorSpecResolver::new(helper.clone()).unwrap());
    let descriptors = clap.install_library(library.clone()).unwrap();
    let id = "org.surge-synth-team.surge-xt";
    let descriptor = descriptors.iter().find(|plugin| plugin.plugin_id == id).unwrap();
    assert!(descriptor
        .version
        .as_deref()
        .is_some_and(|version| version.starts_with("1.3.4")));
    let render = mondrian_audio::AudioRenderContract {
        max_block_frames: BLOCK,
        ..reference_render_contract()
    };
    let instance = clap.create_instance(id, render, None).unwrap();
    let offer =
        probe_clap_note_processing_offer(&helper, &library, id, render, Some(captured(&instance)))
            .unwrap();
    let [port] = offer.notes.contract.ports.as_slice() else {
        panic!("expected one installed Surge CLAP note input");
    };
    (
        clap,
        vst3,
        note_sequence(instance, port.port_key.clone(), render.channel_layout, 4),
    )
}

#[test]
#[ignore = "requires matching normal Product and Surge XT 1.3.4 VST3"]
fn native_surge_vst3_note_off_releases_in_playback() {
    let (clap, vst3, sequence) = surge_vst3_case();
    let [released, held] = assert_released(clap, vst3, sequence);
    let name = released.expect("Surge XT publishes a main output title during playback");
    assert_eq!(held.as_deref(), Some(name.as_str()));
    println!("Surge XT 1.3.4 VST3 main output title: {name}");
}

#[test]
#[ignore = "requires matching Product and unmodified Clack PolySynth"]
fn native_clap_meter_notes_and_volume_reach_desktop_playback_pcm() {
    verify_clap_meter_note_playback(false);
}

#[test]
#[ignore = "requires matching Product and unmodified Clack PolySynth"]
fn native_clap_trimmed_nested_notes_reach_desktop_playback_pcm() {
    verify_clap_meter_note_playback(true);
}

fn verify_clap_meter_note_playback(nested: bool) {
    use mondrian_core::{AutomationSegmentInterpolation, ExactAutomationKeyframe, ParameterId};

    const ID: &str = "org.rust-audio.clack.polysynth";
    let helper = material("MONDRIAN_CLAP_TEST_HELPER");
    let library = material("MONDRIAN_CLAP_POLYSYNTH");
    let clap = Arc::new(InstalledClapAudioProcessorSpecResolver::new(helper.clone()).unwrap());
    let vst3 = Arc::new(InstalledVst3AudioProcessorSpecResolver::new(helper.clone()).unwrap());
    clap.install_library(library.clone()).unwrap();
    let render = mondrian_audio::AudioRenderContract {
        channel_layout: AudioChannelLayout::Mono,
        ..reference_render_contract()
    };
    let mut instance = clap.create_instance(ID, render, None).unwrap();
    let offer =
        probe_clap_note_processing_offer(&helper, &library, ID, render, Some(captured(&instance)))
            .unwrap();
    let [port] = offer.notes.contract.ports.as_slice() else {
        panic!("PolySynth has one native Note input");
    };
    let unmute = NOTE_ON + 8;
    let rate = i64::from(render.sample_rate);
    let mut volume =
        ExactAutomationCurve::new(ParameterId::new_static("clap.param.1"), 0.5).unwrap();
    for (sample, gain) in [(NOTE_ON, 0.0), (unmute, 0.5), (NOTE_OFF, 1.0)] {
        let mut key =
            ExactAutomationKeyframe::linear(TimelineTime::new(sample as i64, rate).unwrap(), gain);
        key.interpolation_to_next = AutomationSegmentInterpolation::Hold;
        volume.set_keyframe(key).unwrap();
    }
    instance.set_parameter_automation(volume).unwrap();
    let sequence = note_sequence(instance, port.port_key.clone(), render.channel_layout, 4);
    let placement = TimelineTime::new(1, 24).unwrap();
    let trim_sample = NOTE_ON + 3;
    let capture = |sequence: Sequence| {
        let mut app = AppState::with_native_audio_catalogs(clap.clone(), vst3.clone());
        let sequence = if nested {
            nest_playback_score(
                &mut app,
                sequence,
                placement,
                TimelineTime::new(trim_sample as i64, rate).unwrap(),
            )
        } else {
            sequence
        };
        capture_playback(app, sequence, false).0
    };
    let mut changing = sequence.clone();
    author_note_meter_changes(&mut changing, rate, [NOTE_ON as i64, NOTE_OFF as i64]);
    let expected = capture(sequence);
    let actual = capture(changing);
    let (unmute, off) = if nested {
        let start = usize::try_from(rate / 24).unwrap();
        (start + unmute - trim_sample, start + NOTE_OFF - trim_sample)
    } else {
        (unmute, NOTE_OFF)
    };
    assert!(actual[..unmute].iter().all(|&frame| frame == [0.0; 2]));
    assert_ne!(actual[unmute][0], 0.0);
    assert!(actual.iter().all(|frame| frame[0] == frame[1]));
    assert!(mean_power(&actual[off - 32..off]) > 1e-8);
    assert!(actual[off..].iter().all(|&frame| frame == [0.0; 2]));
    assert_eq!(actual.len(), expected.len());
    for (index, (&frame, reference)) in actual.iter().zip(expected).enumerate() {
        assert_eq!(frame, reference, "desktop CLAP PCM at sample {index}");
    }
}

#[test]
#[ignore = "requires matching normal Product and owned VST3 Note oracle"]
fn native_vst3_tuning_removal_quiesces_and_reenters_software_playback() {
    use mondrian_media::{AudioPcmNativeReprepareStatus, AudioPcmRenderer};

    for score_uses_tuning in [false, true] {
        let (clap, vst3, sequence) = vst3_tuning_removal_case(score_uses_tuning, 1);
        let mut app = AppState::with_native_audio_catalogs(clap, vst3);
        let score = sequence.audio_program.note_lanes.clone();
        let output = start_software_note_capture(&mut app, sequence, 4 * WATERMARK);
        let tick = app.playback_observation_instant_anchor;
        let renderer = app.native_audio_renderer.as_ref().unwrap().upgrade().unwrap();
        let verifier = renderer.owner_installation_verifier().unwrap();
        let original = verifier.current_claim().unwrap();
        let mut pending = None;
        let mut quiesced = false;
        let mut settled = None;
        let mut fresh_video_ready = false;

        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            app.pump_audio_output_clocked_for_test(&mut || tick, &mut |state, event| match event {
                AudioPlaybackEvent::NativeReprepareRequired {
                    notice,
                    pending_generation,
                    start_sample,
                    ..
                } => {
                    assert!(notice.request.includes_vst3_note_expression_change());
                    assert_eq!(*start_sample, (output.lock().windows.len() * BLOCK) as i64);
                    let lease = super::actual_native_lease(&renderer, &super::cursor_facts(state));
                    let object =
                        renderer.state.lock().delivery.observe_native_owner_object(lease).unwrap();
                    assert!(pending.replace((*pending_generation, lease, object)).is_none());
                }
                AudioPlaybackEvent::NativeReprepareOutputQuiesced {
                    pending_generation, ..
                } => {
                    assert_eq!(*pending_generation, pending.as_ref().unwrap().0);
                    assert!(!quiesced);
                    quiesced = true;
                }
                AudioPlaybackEvent::NativeReprepareObserved { generation, status, .. } => {
                    assert!(quiesced);
                    assert_eq!(*generation, pending.as_ref().unwrap().0);
                    if let AudioPcmNativeReprepareStatus::Settled { installed_generation } = status
                    {
                        assert_eq!(
                            verifier.current_claim().unwrap().generation(),
                            *installed_generation
                        );
                    }
                    let capture = output.lock();
                    assert!(!capture.snapshot.active && capture.queue.is_empty());
                    assert!(settled.replace((*status, capture.windows.len())).is_none());
                }
                _ => {}
            })
            .unwrap();
            if let Some((status, old_windows)) = settled {
                let (_, old_lease, old_object) = pending.unwrap();
                if score_uses_tuning {
                    assert!(
                        matches!(status, AudioPcmNativeReprepareStatus::Refused(_)),
                        "{status:?}"
                    );
                    verifier.validate(&original).unwrap();
                    assert_eq!(
                        renderer
                            .state
                            .lock()
                            .delivery
                            .observe_native_owner_object(old_lease)
                            .unwrap(),
                        old_object
                    );
                    let mut capture = output.lock();
                    assert!(!capture.snapshot.active && capture.queue.is_empty());
                    assert_eq!(capture.windows.len(), old_windows);
                    assert_eq!(capture.callback(1, tick), [[0.0; 2]]);
                    break;
                }
                let AudioPcmNativeReprepareStatus::Settled { installed_generation } = status else {
                    panic!("plain score should resume: {status:?}");
                };
                let snapshot = app.audio_playback_snapshot();
                let stream = snapshot.output.unwrap();
                if !fresh_video_ready && stream.buffered_frames == WATERMARK {
                    assert!(!stream.active, "new PCM must wait for the new video epoch");
                    crate::app::playback::tests::current_playback_ready_at(&mut app, tick);
                    fresh_video_ready = true;
                } else if fresh_video_ready && stream.active {
                    // Output reprime installs a fresh entry claim on this same renderer.
                    let claim = verifier.current_claim().unwrap();
                    assert!(claim.generation() > installed_generation);
                    assert!(verifier.validate(&original).is_err());
                    let lease = super::actual_native_lease(&renderer, &super::cursor_facts(&app));
                    assert_eq!(lease.installed_root_serial(), claim.generation());
                    assert_ne!(lease.address().root, old_lease.address().root);
                    let object =
                        renderer.state.lock().delivery.observe_native_owner_object(lease).unwrap();
                    assert_eq!(object.process_id(), old_object.process_id());
                    assert!(object.object_serial() > old_object.object_serial());
                    let mut capture = output.lock();
                    assert!(capture.windows.len() > old_windows);
                    assert_eq!(capture.activation_discarded, 0);
                    let callback_time = tick
                        + Duration::from_nanos(
                            (BLOCK as u64 * 1_000_000_000).div_ceil(u64::from(RATE)),
                        );
                    let pcm = capture.consume(BLOCK, callback_time);
                    assert!(pcm.iter().all(|pair| *pair == [0.375, -0.1875]));
                    break;
                }
            }
            assert!(
                Instant::now() < deadline,
                "native reprepare stalled: {:?}, {:?}",
                settled,
                app.audio_playback_snapshot()
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(
            app.active_sequence().unwrap().audio_program.note_lanes,
            score
        );
        drop(renderer);
        assert!(app.shutdown_audio_playback_and_wait().all_workers_terminated());
        assert!(!output.lock().overflow);
    }
}

#[test]
#[ignore = "requires matching normal Product, owned VST3 Note oracle and a physical output device"]
fn device_vst3_tuning_removal_quiesces_and_reenters_playback() -> anyhow::Result<()> {
    use mondrian_media::AudioPcmNativeReprepareStatus;

    let rate = i64::from(RATE);
    for score_uses_tuning in [false, true] {
        let (clap, vst3, mut sequence) = vst3_tuning_removal_case(score_uses_tuning, 4);
        let note = &mut sequence.audio_program.note_lanes[0].notes[0];
        // The authored Note triggers the restart after the real device clock
        // has started and before the sustained meter observation.
        note.start = TimelineTime::new(3, 2)?;
        note.end = TimelineTime::new(3, 1)?;
        let score = sequence.audio_program.note_lanes.clone();
        with_device_playback_in_scope((clap, vst3, sequence), false, |state, program| {
            let quiet_window = rate / 4..rate / 2;
            let ([quiet], device, _) = observe_device_windows(state, program, [quiet_window], 0)?;
            ensure!(quiet == 0.0, "unexpected PCM before the authored note");
            let original_generation = state.audio_playback_snapshot().generation;
            let deadline = Instant::now() + Duration::from_secs(15);
            let mut requested = None;
            let mut quiesced = false;
            let mut observed = None;
            let status = loop {
                state.advance_playback_clock_at(Instant::now());
                state.pump_audio_output_clocked_for_test(
                    &mut Instant::now,
                    &mut |state, event| match event {
                        AudioPlaybackEvent::NativeReprepareRequired {
                            notice,
                            pending_generation,
                            ..
                        } => {
                            assert!(notice.request.includes_vst3_note_expression_change());
                            assert!(requested.replace(*pending_generation).is_none());
                        }
                        AudioPlaybackEvent::NativeReprepareOutputQuiesced {
                            pending_generation,
                            ..
                        } => {
                            assert_eq!(Some(*pending_generation), requested);
                            assert!(!quiesced);
                            quiesced = true;
                        }
                        AudioPlaybackEvent::NativeReprepareObserved {
                            generation, status, ..
                        } => {
                            assert!(quiesced);
                            assert_eq!(Some(*generation), requested);
                            let output = state.audio_playback_snapshot().output.unwrap();
                            assert_eq!(output.stream_generation, device);
                            assert!(!output.active && output.buffered_frames == 0);
                            assert!(observed.replace(*status).is_none());
                        }
                        _ => {}
                    },
                )?;
                if let Some(status) = observed {
                    break status;
                }
                ensure!(Instant::now() < deadline, "device reprepare did not settle");
                std::thread::sleep(Duration::from_millis(2));
            };
            ensure!(state.active_sequence().unwrap().audio_program.note_lanes == score);
            if score_uses_tuning {
                ensure!(matches!(status, AudioPcmNativeReprepareStatus::Refused(_)));
                return Ok(());
            }

            ensure!(matches!(
                status,
                AudioPcmNativeReprepareStatus::Settled { .. }
            ));
            finish_software_video_preroll(state);
            let resumed_window = rate * 2..rate * 5 / 2;
            let ([wet], resumed_device, _) =
                observe_device_windows(state, program, [resumed_window], 0)?;
            ensure!(
                resumed_device == device,
                "the native reprepare replaced the device"
            );
            ensure!(state.audio_playback_snapshot().generation > original_generation);
            ensure!(wet == 0.375, "unexpected resumed Program peak {wet}");
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
#[ignore = "requires matching normal Product, owned VST3 Note oracle and FFmpeg"]
fn native_vst3_tuning_removal_retries_pcm24_export_or_refuses_publication() {
    use mondrian_export::JobStatus;

    let audit_directory = material("MONDRIAN_VST3_MAIN_NOTE_AUDIT_DIR");
    let existing_audits: std::collections::HashSet<_> = std::fs::read_dir(&audit_directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    for score_uses_tuning in [false, true] {
        let (clap, vst3, mut sequence) = vst3_tuning_removal_case(score_uses_tuning, 1);
        let rate = i64::from(sequence.settings.audio_sample_rate);
        let fps = sequence.settings.frame_rate;
        assert_eq!((rate * fps.den) % fps.num, 0);
        // Half a second spans subsequent delivery calls after the native
        // component requests the change during the first call.
        let end_frame = fps.num / (2 * fps.den);
        let samples = (end_frame * rate * fps.den / fps.num) as usize;
        sequence.audio_program.note_lanes[0].notes[0].end = TimelineTime::new(1, 1).unwrap();
        let mut app = AppState::with_native_audio_catalogs(clap, vst3);
        app.test_set_sequence(Some(sequence));
        let temp = tempfile::tempdir().unwrap();
        let output = temp.path().join("tuning-removal.wavstems");
        let status = export_pcm24_work_area(&mut app, &output, 0..end_frame);
        if score_uses_tuning {
            let JobStatus::Failed(failure) = status else {
                panic!("expected tuning admission failure: {status:?}");
            };
            assert!(
                failure.detail.contains("VST3 tuning capability is still used by the score"),
                "{failure:?}"
            );
            assert!(!output.exists());
        } else {
            assert_eq!(status, JobStatus::Completed);
            let pcm = decode_stereo_pcm24_stem(&output, rate as usize, samples);
            assert!(pcm.iter().all(|frame| *frame == [0.375, -0.1875]));
            assert!(
                std::fs::read_dir(&audit_directory).unwrap().any(|entry| {
                    let path = entry.unwrap().path();
                    path.file_name().unwrap().to_string_lossy().starts_with("mne6-")
                        && !existing_audits.contains(&path)
                        && processed_note_lifetimes(&std::fs::read(path).unwrap()) >= 2
                }),
                "one export worker must process before and after rebuilding its native object"
            );
        }
    }
}

fn processed_note_lifetimes(mut audit: &[u8]) -> usize {
    // The owned Note oracle appends one MNA4 record per terminated instance.
    // A single audit file belongs to one worker PID.
    let mut processed = 0;
    while !audit.is_empty() {
        assert!(audit.len() >= 80 && &audit[..4] == b"MNA4");
        let read_u32 = |offset| u32::from_le_bytes(audit[offset..offset + 4].try_into().unwrap());
        let record_bytes = read_u32(8) as usize;
        assert!((80..=audit.len()).contains(&record_bytes));
        assert_eq!(read_u32(12), 6);
        assert_eq!(read_u32(32), 1, "complete native audit");
        processed += usize::from(read_u32(52) > 0);
        audit = &audit[record_bytes..];
    }
    processed
}

fn vst3_tuning_removal_case(
    score_uses_tuning: bool,
    duration_seconds: i64,
) -> NativeNotePlaybackCase {
    let helper = material("MONDRIAN_VST3_TEST_HELPER");
    let plugin = material("MONDRIAN_VST3_NOTE_ORACLE_PLUGIN");
    let clap = Arc::new(InstalledClapAudioProcessorSpecResolver::new(helper.clone()).unwrap());
    let vst3 = Arc::new(InstalledVst3AudioProcessorSpecResolver::new(helper.clone()).unwrap());
    vst3.install_plugin(plugin.clone()).unwrap();
    let render = reference_render_contract();
    let class = "6E4F05A12D8B4C639F017B42A4C2E611";
    let mut seed = b"VST3HOST_STATE\0\0".to_vec();
    for word in [1_u32, 12, 12] {
        seed.extend_from_slice(&word.to_le_bytes());
    }
    seed.extend_from_slice(b"MNE9\x09\0\0\0\0\0\0\0");
    seed.extend_from_slice(b"MNT1\x01\0\0\0\x01\0\0\0");
    let registration =
        probe_vst3_plugin_registration(&helper, &plugin, class, render, Some(&seed)).unwrap();
    let port = registration
        .event_bus_contract
        .inputs
        .as_slice()
        .iter()
        .find(|port| port.host_active)
        .unwrap();
    let instance = vst3.create_instance(class, render, Some(seed)).unwrap();
    let mut sequence = note_sequence(
        instance,
        format!("vst3.note-input.{}", port.native_index),
        render.channel_layout,
        duration_seconds,
    );
    let note = &mut sequence.audio_program.note_lanes[0].notes[0];
    note.start = TimelineTime::ZERO;
    note.initial_tuning = score_uses_tuning.then_some(12.0);
    (clap, vst3, sequence)
}

#[test]
#[ignore = "requires matching normal Product and owned VST3 Note oracle"]
fn native_vst3_meter_note_edges_reach_desktop_playback_pcm() {
    verify_vst3_meter_note_playback(false);
}

#[test]
#[ignore = "requires matching normal Product and owned VST3 Note oracle"]
fn native_vst3_trimmed_nested_notes_follow_desktop_seek() {
    verify_vst3_meter_note_playback(true);
}

fn verify_vst3_meter_note_playback(nested: bool) {
    let helper = material("MONDRIAN_VST3_TEST_HELPER");
    let plugin = material("MONDRIAN_VST3_NOTE_ORACLE_PLUGIN");
    let clap = Arc::new(InstalledClapAudioProcessorSpecResolver::new(helper.clone()).unwrap());
    let vst3 = Arc::new(InstalledVst3AudioProcessorSpecResolver::new(helper).unwrap());
    vst3.install_plugin(plugin).unwrap();
    let render = reference_render_contract();

    // MNE4 has stereo Main and zero native delay. Only the authored notes drive PCM.
    let mut component = b"MNE4".to_vec();
    component.extend_from_slice(&4_u32.to_le_bytes());
    component.extend_from_slice(&0_u32.to_le_bytes());
    let mut state = b"VST3HOST_STATE\0\0".to_vec();
    for word in [1_u32, 12, 12] {
        state.extend_from_slice(&word.to_le_bytes());
    }
    state.extend_from_slice(&component);
    state.extend_from_slice(&component);
    let instance = vst3
        .create_instance("6E4F05A12D8B4C639F017B42A4C2E611", render, Some(state))
        .unwrap();
    let mut sequence = note_sequence(
        instance,
        "vst3.note-input.0".into(),
        render.channel_layout,
        4,
    );
    author_note_meter_changes(
        &mut sequence,
        i64::from(render.sample_rate),
        [NOTE_ON as i64, NOTE_OFF as i64],
    );

    let mut app = AppState::with_native_audio_catalogs(clap, vst3);
    let sounding = if nested {
        let start = BLOCK + 17;
        let trim = NOTE_ON + 3;
        let time = |sample| TimelineTime::new(sample as i64, i64::from(RATE)).unwrap();
        sequence = nest_playback_score(&mut app, sequence, time(start), time(trim));
        start..start + NOTE_OFF - trim
    } else {
        NOTE_ON..NOTE_OFF
    };
    let (pcm, _) = capture_playback(app, sequence, true);
    for (sample, frame) in pcm.into_iter().enumerate() {
        let expected = if sounding.contains(&sample) {
            [0.375, -0.1875]
        } else {
            [0.0; 2]
        };
        assert_eq!(frame, expected, "desktop output at sample {sample}");
    }
}

fn nest_playback_score(
    app: &mut AppState,
    sequence: Sequence,
    placement: TimelineTime,
    trim: TimelineTime,
) -> Sequence {
    nest_playback_score_with_durations(
        app,
        sequence,
        placement,
        trim,
        TimelineTime::new(3, 1).unwrap(),
        TimelineTime::new(4, 1).unwrap(),
    )
}

fn nest_playback_score_with_durations(
    app: &mut AppState,
    sequence: Sequence,
    placement: TimelineTime,
    trim: TimelineTime,
    audio_duration: TimelineTime,
    video_duration: TimelineTime,
) -> Sequence {
    let mut parent = Sequence::new("Stereo parent of trimmed native instrument");
    parent.settings.frame_rate = Rational::FPS_24;
    parent.settings.audio_sample_rate = sequence.settings.audio_sample_rate;
    parent.settings.audio_channel_layout = AudioChannelLayout::Stereo;
    parent.video_tracks[0]
        .add_clip(
            Clip::new_solid_color(
                AssetId::new(),
                Color::from_rgba8(0, 0, 0, 255),
                TimelineTime::ZERO,
                video_duration,
            )
            .unwrap(),
        )
        .unwrap();
    let mut clip = Clip::new_nested_sequence(sequence.id, placement, audio_duration, None).unwrap();
    clip.set_constant_source_time_map(trim, mondrian_core::TimeScale::new(1, 1).unwrap())
        .unwrap();
    parent
        .add_nested_audio_clip(
            parent.audio_tracks[0].id,
            clip,
            sequence.audio_program.outputs[0].id,
        )
        .unwrap();
    app.test_add_sequence(sequence);
    parent
}

fn author_note_meter_changes(sequence: &mut Sequence, rate: i64, [note_on, note_off]: [i64; 2]) {
    use mondrian_core::{MusicalMeterChange, MusicalTimeSignature, MusicalTimeline};

    let basis = sequence
        .audio_program
        .musical_time_reference()
        .unwrap()
        .with_time_signature(Some(MusicalTimeSignature::new(4, 4).unwrap()));
    sequence.audio_program.musical_timeline = Some(
        MusicalTimeline::from(basis)
            .with_meter_changes(
                vec![
                    MusicalMeterChange {
                        time: TimelineTime::new(2 * note_on - 1, 2 * rate).unwrap(),
                        signature: MusicalTimeSignature::new(5, 8).unwrap(),
                    },
                    MusicalMeterChange {
                        time: TimelineTime::new(note_off, rate).unwrap(),
                        signature: MusicalTimeSignature::new(3, 4).unwrap(),
                    },
                ]
                .into(),
            )
            .unwrap(),
    );
}

type NativeNotePlaybackCase = (
    Arc<InstalledClapAudioProcessorSpecResolver>,
    Arc<InstalledVst3AudioProcessorSpecResolver>,
    Sequence,
);

fn surge_vst3_case() -> NativeNotePlaybackCase {
    let helper = material("MONDRIAN_VST3_TEST_HELPER");
    let clap = Arc::new(InstalledClapAudioProcessorSpecResolver::new(helper.clone()).unwrap());
    let vst3 = Arc::new(InstalledVst3AudioProcessorSpecResolver::new(helper.clone()).unwrap());
    let (instance, port) = install_surge_vst3_instrument(&helper, &vst3);
    (
        clap,
        vst3,
        note_sequence(
            instance,
            port,
            reference_render_contract().channel_layout,
            4,
        ),
    )
}

fn install_surge_vst3_instrument(
    helper: &Path,
    vst3: &InstalledVst3AudioProcessorSpecResolver,
) -> (AudioProcessorInstance, String) {
    let library = material("MONDRIAN_SURGE_XT_VST3_DLL");
    let descriptors = vst3.install_plugin(library.clone()).unwrap();
    let descriptor = descriptors.iter().find(|plugin| plugin.name == "Surge XT").unwrap();
    assert_eq!(descriptor.version.as_deref(), Some("1.3.4"));
    let render = mondrian_audio::AudioRenderContract {
        max_block_frames: BLOCK,
        ..reference_render_contract()
    };
    let id = &descriptor.class_id;
    let instance = vst3.create_instance(id, render, None).unwrap();
    let registration =
        probe_vst3_plugin_registration(helper, &library, id, render, Some(captured(&instance)))
            .unwrap();
    let [port] = registration.event_bus_contract.inputs.as_slice() else {
        panic!("expected one installed Surge VST3 event input");
    };
    assert!(port.host_active);
    assert_eq!(port.native_index, 0);
    (instance, format!("vst3.note-input.{}", port.native_index))
}

#[test]
#[ignore = "requires matching Product, Surge XT 1.3.4 CLAP and a stereo output device; emits a quiet tone"]
fn native_surge_clap_note_off_releases_on_device() -> anyhow::Result<()> {
    assert_device_release(surge_clap_case(), 0)
}

#[test]
#[ignore = "requires matching Product, Surge XT 1.3.4 VST3 and a stereo output device; emits a quiet tone"]
fn native_surge_vst3_note_off_releases_on_device() -> anyhow::Result<()> {
    assert_device_release(surge_vst3_case(), 0)
}

#[test]
#[ignore = "requires matching normal Product, 48 kHz stereo device and Surge XT 1.3.4 CLAP"]
fn native_surge_clap_meter_changes_preserve_device_note_edges() -> anyhow::Result<()> {
    verify_surge_device_note_meter_changes(surge_clap_case())
}

#[test]
#[ignore = "requires matching normal Product, 48 kHz stereo device and Surge XT 1.3.4 VST3"]
fn native_surge_vst3_meter_changes_preserve_device_note_edges() -> anyhow::Result<()> {
    verify_surge_device_note_meter_changes(surge_vst3_case())
}

#[test]
#[ignore = "requires matching Product, 48 kHz stereo device and Surge XT 1.3.4 CLAP"]
fn native_surge_clap_loop_keeps_the_device_stream_and_wraps_video() -> anyhow::Result<()> {
    verify_surge_device_loop(surge_clap_case(), false, 0)
}

#[test]
#[ignore = "requires matching Product, 48 kHz stereo device and Surge XT 1.3.4 VST3"]
fn native_surge_vst3_loop_keeps_the_device_stream_and_wraps_video() -> anyhow::Result<()> {
    verify_surge_device_loop(surge_vst3_case(), false, 0)
}

#[test]
#[ignore = "requires matching Product, 48 kHz stereo device and Surge XT 1.3.4 CLAP"]
fn native_surge_clap_nested_loop_keeps_the_device_stream_and_wraps_video() -> anyhow::Result<()> {
    verify_surge_device_loop(surge_clap_case(), true, 0)
}

#[test]
#[ignore = "requires matching Product, 48 kHz stereo device and Surge XT 1.3.4 VST3"]
fn native_surge_vst3_nested_loop_keeps_the_device_stream_and_wraps_video() -> anyhow::Result<()> {
    verify_surge_device_loop(surge_vst3_case(), true, 0)
}

#[test]
#[ignore = "five minutes of real 48 kHz device playback with Surge XT 1.3.4 CLAP"]
fn native_surge_clap_nested_device_loop_soak() -> anyhow::Result<()> {
    verify_surge_device_loop(surge_clap_case(), true, 300)
}

#[test]
#[ignore = "five minutes of real 48 kHz device playback with Surge XT 1.3.4 VST3"]
fn native_surge_vst3_nested_device_loop_soak() -> anyhow::Result<()> {
    verify_surge_device_loop(surge_vst3_case(), true, 300)
}

#[test]
#[ignore = "requires a stereo device and published Surge XT 1.3.4 CLAP and VST3"]
fn native_surge_mixed_format_device_loop_soak() -> anyhow::Result<()> {
    const DURATION_ENV: &str = "MONDRIAN_SURGE_MIXED_SOAK_SECONDS";
    let active_seconds = match std::env::var(DURATION_ENV) {
        Ok(value) => value
            .parse::<std::num::NonZeroU32>()
            .with_context(|| format!("{DURATION_ENV} must be a positive integer"))?
            .get(),
        Err(std::env::VarError::NotPresent) => 300,
        Err(error) => return Err(error).with_context(|| format!("read {DURATION_ENV}")),
    };
    let run = DeviceLoopRun::Sustain(active_seconds);
    let (case, note_windows) = mixed_surge_device_case(&run)?;
    run_surge_device_loop(case, false, run, &note_windows)
}

#[test]
#[ignore = "requires physical stereo output, published Surge XT 1.3.4 and Dusk 4K EQ 2 1.0.6 in both formats"]
fn native_surge_and_dusk_cross_format_device_loop_soak() -> anyhow::Result<()> {
    run_cross_format_device_loop(DeviceLoopRun::Sustain(300), 1)
}

#[test]
#[ignore = "ten minutes of stereo playback with Surge XT 1.3.4 and 4K EQ 2 1.0.6 in both formats"]
fn native_stacked_cross_format_device_loop_soak() -> anyhow::Result<()> {
    run_cross_format_device_loop(DeviceLoopRun::Sustain(600), 2)
}

#[test]
#[ignore = "requires physical stereo output, Surge XT 1.3.4 and Dusk 4K EQ 2 1.0.6 in both formats"]
fn native_cross_format_loop_reselect_clap_first() -> anyhow::Result<()> {
    run_cross_format_device_loop(DeviceLoopRun::ReselectClapFirst, 1)
}

#[test]
#[ignore = "requires physical stereo output, Surge XT 1.3.4 and Dusk 4K EQ 2 1.0.6 in both formats"]
fn native_cross_format_loop_reselect_vst3_first() -> anyhow::Result<()> {
    run_cross_format_device_loop(DeviceLoopRun::ReselectVst3First { alternate: None }, 1)
}

#[test]
#[ignore = "requires a distinct MONDRIAN_ALTERNATE_OUTPUT_ID, stereo outputs, Surge XT and 4K EQ 2 in both formats"]
fn native_cross_format_loop_switches_output_and_returns_to_default() -> anyhow::Result<()> {
    let id = std::env::var("MONDRIAN_ALTERNATE_OUTPUT_ID")
        .context("explicit alternate audio output required")?;
    let alternate = mondrian_media::RealtimeAudioOutputDeviceId::new(id)?;
    run_cross_format_device_loop(
        DeviceLoopRun::ReselectVst3First { alternate: Some(alternate) },
        1,
    )
}

enum DeviceLoopRun {
    Sustain(u32),
    ReselectClapFirst,
    ReselectVst3First {
        alternate: Option<mondrian_media::RealtimeAudioOutputDeviceId>,
    },
}

fn run_cross_format_device_loop(run: DeviceLoopRun, eq_stages: usize) -> anyhow::Result<()> {
    let ((clap, vst3, mut sequence), note_windows) = mixed_surge_device_case(&run)?;
    let contract = mondrian_audio::AudioRenderContract {
        max_block_frames: BLOCK,
        ..reference_render_contract()
    };
    let registered_clap = clap.install_library(material("MONDRIAN_DUSK_EQ_CLAP"))?;
    let registered_vst3 = vst3.install_plugin(material("MONDRIAN_DUSK_EQ_VST3"))?;
    let clap_eq = registered_clap
        .iter()
        .find(|plugin| plugin.name == "4K EQ 2" && plugin.version.as_deref() == Some("1.0.6"))
        .context("published Dusk CLAP descriptor")?;
    let vst3_eq = registered_vst3
        .iter()
        .find(|plugin| plugin.name == "4K EQ 2" && plugin.version.as_deref() == Some("1.0.6"))
        .context("published Dusk VST3 descriptor")?;
    // Alternate formats after each instrument. Each insert must own a fresh
    // instance ID even when the same descriptor is also on the other track.
    for stage in 0..eq_stages {
        let mut effects = [
            vst3.create_instance(&vst3_eq.class_id, contract, None)?,
            clap.create_instance(&clap_eq.plugin_id, contract, None)?,
        ];
        if stage % 2 == 1 {
            effects.reverse();
        }
        for ((track, _), effect) in note_windows.iter().zip(effects) {
            sequence
                .audio_program
                .track_channels
                .get_mut(track)
                .context("missing mixed-format test track")?
                .strip
                .pre_fader
                .processors
                .push(effect);
        }
    }
    run_surge_device_loop((clap, vst3, sequence), false, run, &note_windows)
}

type TrackMeterWindows = [(TrackId, Range<i64>); 2];

fn mixed_surge_device_case(
    run: &DeviceLoopRun,
) -> anyhow::Result<(NativeNotePlaybackCase, TrackMeterWindows)> {
    let (clap, vst3, mut sequence) = surge_clap_case();
    let helper = material("MONDRIAN_CLAP_TEST_HELPER");
    let (instrument, port) = install_surge_vst3_instrument(&helper, &vst3);
    let processor_id = instrument.id;
    let clap_track = sequence.audio_tracks[0].id;
    let vst3_track = sequence.add_audio_track();
    let program = &mut sequence.audio_program;
    program
        .track_channels
        .get_mut(&vst3_track)
        .unwrap()
        .strip
        .pre_fader
        .processors
        .push(instrument);
    // Both post-mute strips feed the same Program and are metered independently.
    program.routes.clear();
    program.add_track(clap_track);
    program.add_track(vst3_track);
    let at_ms = |ms: i64| TimelineTime::new(ms, 1000);
    // Reverse the score without changing the graph or either isolation check.
    let (clap_ms, vst3_ms) = match run {
        DeviceLoopRun::ReselectVst3First { .. } => (1700, 700),
        _ => (700, 1700),
    };
    let clap_note = &mut program.note_lanes[0].notes[0];
    clap_note.start = at_ms(clap_ms)?;
    clap_note.end = at_ms(clap_ms + 450)?;
    let mut vst3_note = clap_note.clone();
    vst3_note.id = AudioNoteId::new();
    vst3_note.key = 78;
    vst3_note.start = at_ms(vst3_ms)?;
    vst3_note.end = at_ms(vst3_ms + 450)?;
    program.note_lanes.push(AudioNoteLane {
        schema_version: 1,
        id: AudioNoteLaneId::new(),
        target: AudioNoteTarget {
            track_id: vst3_track,
            processor_id,
            input_port_key: port,
        },
        notes: AuthoringList::from(vec![vst3_note]),
    });
    // Use full interior meter blocks and leave time for the other note's
    // release. This also works when the latest meter skips intermediate blocks.
    let sample_at_ms = |ms: i64| i64::from(RATE) * ms / 1000;
    let window = |start| sample_at_ms(start + 220)..sample_at_ms(start + 430);
    Ok((
        (clap, vst3, sequence),
        [(clap_track, window(clap_ms)), (vst3_track, window(vst3_ms))],
    ))
}

fn verify_surge_device_loop(
    (clap, vst3, mut sequence): NativeNotePlaybackCase,
    nested: bool,
    minimum_active_seconds: u32,
) -> anyhow::Result<()> {
    let note = &mut sequence.audio_program.note_lanes[0].notes[0];
    note.start = TimelineTime::new(1, 1)?;
    note.end = TimelineTime::new(2, 1)?;
    run_surge_device_loop(
        (clap, vst3, sequence),
        nested,
        DeviceLoopRun::Sustain(minimum_active_seconds),
        &[],
    )
}

fn run_surge_device_loop(
    (clap, vst3, mut sequence): NativeNotePlaybackCase,
    nested: bool,
    run: DeviceLoopRun,
    isolated_note_windows: &[(TrackId, Range<i64>)],
) -> anyhow::Result<()> {
    use mondrian_core::TimelineTimeRange;
    use mondrian_media::{
        RealtimeAudioOutputDeviceSelection as Selection, RealtimeAudioOutputLossReason,
    };
    use mondrian_playback::{ClockMaster, TransportState};

    if let Ok(filter) = tracing_subscriber::EnvFilter::try_from_default_env() {
        let _ = tracing_subscriber::fmt().with_env_filter(filter).with_test_writer().try_init();
    }

    let range = TimelineTimeRange::new(TimelineTime::new(1, 2)?, TimelineTime::new(2, 1)?)?;
    let processor_count = sequence
        .audio_program
        .track_channels
        .values()
        .map(|channel| channel.strip.pre_fader.processors.len())
        .sum();
    let output = &mut sequence.audio_program.outputs[0];
    output.strip.fader_db = -24.0;
    let mut state = AppState::with_native_audio_catalogs(clap, vst3);
    if nested {
        sequence = nest_playback_score(
            &mut state,
            sequence,
            TimelineTime::new(1, 4)?,
            TimelineTime::new(1, 3)?,
        );
    }
    let program = sequence.audio_program.outputs[0].id;
    state.test_set_sequence(Some(sequence));
    // Each concrete stream must sustain its own native owners and complete
    // fresh musical loops. Only a finalized native hold can start a new
    // playback epoch during the handoff, before the next stream is active.
    let observe = |state: &mut AppState, retired: Option<u64>| -> anyhow::Result<_> {
        let initial_epoch = state.playback_epoch();
        let mut epoch = initial_epoch;
        let minimum_active_seconds = match run {
            DeviceLoopRun::Sustain(seconds) => seconds,
            _ => 0, // Three wraps per stream below.
        };
        let minimum_frames = u64::from(RATE) * u64::from(minimum_active_seconds);
        let deadline = Instant::now() + Duration::from_secs(30 + u64::from(minimum_active_seconds));
        let mut identity = None;
        let native_identity = |state: &AppState| {
            use mondrian_audio::{
                AudioContinuityEvidenceVisitor, AudioExecutionError, AudioNativeProcessorAddress,
                AudioProcessorCursorEvidence, AudioProcessorCursorState,
                AudioSessionCursorEvidence, AudioSessionCursorIdentity,
                NativeAudioObjectObservation,
            };

            #[derive(Default)]
            struct Owner {
                root: Option<AudioSessionCursorIdentity>,
                session_count: usize,
                processors: Vec<AudioProcessorCursorEvidence>,
            }
            impl AudioContinuityEvidenceVisitor for Owner {
                fn session(
                    &mut self,
                    facts: AudioSessionCursorEvidence,
                ) -> Result<(), AudioExecutionError> {
                    self.root.get_or_insert(facts.identity);
                    self.session_count += 1;
                    Ok(())
                }
                fn processor(
                    &mut self,
                    facts: AudioProcessorCursorEvidence,
                ) -> Result<(), AudioExecutionError> {
                    self.processors.push(facts);
                    Ok(())
                }
            }
            let renderer = state.native_audio_renderer.as_ref().unwrap().upgrade().unwrap();
            let mut render = renderer.state.lock();
            assert!(render.delivery.retained_playback_loop().is_some());
            let mut owner = Owner::default();
            render.delivery.visit_continuity_evidence(&mut owner).unwrap();
            assert_eq!(owner.session_count, if nested { 2 } else { 1 });
            assert_eq!(owner.processors.len(), processor_count);
            let root = owner.root.unwrap();
            let mut objects: Vec<(AudioNativeProcessorAddress, NativeAudioObjectObservation)> =
                Vec::with_capacity(processor_count);
            for processor in owner.processors {
                let AudioProcessorCursorState::Active { epoch, .. } = processor.state else {
                    panic!("expected an active native loop processor");
                };
                let lease = render
                    .delivery
                    .native_owner_lease(AudioNativeProcessorAddress {
                        root,
                        local: processor.identity,
                        occurrence: processor.occurrence,
                        epoch: Some(epoch),
                    })
                    .unwrap();
                let object = render.delivery.observe_native_owner_object(lease).unwrap();
                assert!(
                    objects.iter().all(|(_, prior)| prior.process_id() != object.process_id()),
                    "independent processors must own distinct children",
                );
                objects.push((lease.address(), object));
            }
            objects
        };
        let mut original_native = None;
        let mut previous_frame = None;
        let mut wraps = 0;
        let mut heard_in_loop = false;
        let mut separated_notes = vec![false; isolated_note_windows.len()];
        let mut meter_serial_at_wrap = None;
        loop {
            let hold = state.playback_engine.native_audio_control_hold_ticket();
            state.pump_audio_output()?;
            if state.playback_epoch() != epoch {
                ensure!(
                    retired.is_some()
                        && identity.is_none()
                        && epoch == initial_epoch
                        && hold.is_some_and(|ticket| ticket.epoch() == epoch)
                        && state.playback_epoch().get() == epoch.get() + 1
                        && state.playback_engine.snapshot().state == TransportState::Priming,
                    "unexpected playback epoch change during device loop"
                );
                epoch = state.playback_epoch();
                finish_software_video_preroll(state);
            }
            state.advance_playback_clock_at(Instant::now());
            let audio = state.audio_playback_snapshot();
            ensure!(
                state.playback_epoch() == epoch && state.is_playing(),
                "loop transport retired"
            );
            ensure!(
                audio.render_substitution_count == 0
                    && audio.render_generation_recovery_count == 0
                    && audio.underrun_recovery_count == 0
                    && audio.active_interval_underrun_frames == 0,
                "loop did not sustain its PCM generation: {audio:?}"
            );
            if let Some(output) = audio.output
                && retired.is_none_or(|old| output.stream_generation > old)
                && output.active
                && output.active_callback_consumed_frames > 0
                && state.playback_clock_master() == Some(ClockMaster::AudioDevice)
            {
                ensure!(
                    output.contract.sample_rate == RATE
                        && output.contract.channel_layout
                            == reference_render_contract().channel_layout
                        && output.stream_underrun_frames == 0,
                    "unexpected physical loop output: {output:?}"
                );
                let current = (audio.generation, output.stream_generation);
                ensure!(
                    *identity.get_or_insert(current) == current,
                    "device or PCM replaced"
                );
                if original_native.is_none() {
                    original_native = Some(native_identity(state));
                }
                let frame = state.current_frame();
                let wrapped =
                    previous_frame.replace(frame).is_some_and(|previous| frame < previous);
                if wrapped {
                    ensure!(
                        wraps == 0 || heard_in_loop,
                        "no fresh nonzero Program meter in loop {wraps}"
                    );
                    ensure!(
                        wraps == 0 || separated_notes.iter().all(|heard| *heard),
                        "missing isolated track output in loop {wraps}: {separated_notes:?}",
                    );
                    wraps += 1;
                    heard_in_loop = false;
                    separated_notes.fill(false);
                    meter_serial_at_wrap = state.latest_audio_meter_frame().map(|m| m.block_serial);
                    ensure!(
                        state
                            .pending_playback_frame_demand_identity()
                            .is_some_and(|demand| demand.target_frame == frame),
                        "video demand did not follow loop position {frame}"
                    );
                }
                if wraps > 0
                    && !wrapped
                    && (!heard_in_loop || separated_notes.iter().any(|heard| !heard))
                    && let Some(meter) = state.latest_audio_meter_frame()
                    && Some(meter.block_serial) != meter_serial_at_wrap
                {
                    let peak = |target| {
                        meter.target(target).context("missing loop meter target").map(|reading| {
                            reading
                                .channels
                                .iter()
                                .map(|channel| channel.sample_peak_linear)
                                .fold(0.0_f32, f32::max)
                        })
                    };
                    heard_in_loop |= peak(AudioMeterTarget::ProgramOutput(program))? > 1e-4;
                    let end = meter.start_sample + meter.frames as i64;
                    for ((track, window), heard) in
                        isolated_note_windows.iter().zip(&mut separated_notes)
                    {
                        if !*heard && window.start <= meter.start_sample && end <= window.end {
                            let active_peak = peak(AudioMeterTarget::Track(*track))?;
                            let mut isolated = active_peak > 1e-4;
                            for (other, _) in isolated_note_windows {
                                if other != track {
                                    isolated &=
                                        peak(AudioMeterTarget::Track(*other))? < active_peak * 0.01;
                                }
                            }
                            *heard = isolated;
                        }
                    }
                }
                if wrapped {
                    let before = original_native.as_ref().unwrap();
                    let after = native_identity(state);
                    ensure!(
                        before.iter().zip(&after).all(
                            |((before, before_object), (after, after_object))| {
                                before.epoch == after.epoch
                                    && before.root.session_id == after.root.session_id
                                    && before.local.session_id == after.local.session_id
                                    && before.occurrence == after.occurrence
                                    && before_object == after_object
                            }
                        ),
                        "loop changed native continuity: {before:?} -> {after:?}",
                    );
                    if wraps >= 3 && output.active_callback_consumed_frames >= minimum_frames {
                        println!(
                            "{wraps} device-clock video wraps (nested={nested}, native owners={processor_count}) on generation {current:?}, {} consumed frames",
                            output.active_callback_consumed_frames
                        );
                        return Ok((current, audio.output_lifecycle));
                    }
                }
            }
            ensure!(
                Instant::now() < deadline,
                "loop timed out after {wraps} video wraps: {audio:?}"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    let result = (|| {
        state.play_with_loop(range)?;
        finish_software_video_preroll(&mut state);
        let (mut previous, mut lifecycle) = observe(&mut state, None)?;
        if !matches!(run, DeviceLoopRun::Sustain(_)) {
            // Resolve the requested endpoint explicitly. Never select an arbitrary
            // second output or modify the operating system default.
            let initial = state.latest_audio_output_device_evidence().context("missing device")?;
            ensure!(initial.selection == Selection::SystemDefault);
            let target = match &run {
                DeviceLoopRun::ReselectVst3First { alternate: Some(id) } => {
                    ensure!(
                        id != &initial.device_id,
                        "alternate output is the current default"
                    );
                    id
                }
                _ => &initial.device_id,
            };
            let pinned = Selection::Specific { device_id: target.clone() };
            for (selection, expected) in [
                (pinned, target),
                (Selection::SystemDefault, &initial.device_id),
            ] {
                ensure!(state.set_audio_output_device_selection(selection.clone()));
                let (current, next) = observe(&mut state, Some(previous.1))?;
                let opened =
                    state.latest_audio_output_device_evidence().context("missing reopen")?;
                let loss = next.last_loss.context("missing stream retirement")?;
                ensure!(&opened.device_id == expected && opened.selection == selection);
                println!(
                    "device handoff: different output={}, stream rate={} Hz",
                    opened.device_id != initial.device_id,
                    opened.stream_sample_rate,
                );
                ensure!(
                    current.0 != previous.0
                        && next.opened_count == lifecycle.opened_count + 1
                        && next.lost_count == lifecycle.lost_count + 1
                        && next.device_selection_change_count
                            == lifecycle.device_selection_change_count + 1
                        && loss.reason == RealtimeAudioOutputLossReason::DeviceSelectionChanged
                        && loss.final_output.stream_generation == previous.1
                        && loss.final_output.stream_underrun_frames == 0
                        && !loss.final_output.stream_failed,
                    "unexpected output handoff: {previous:?} -> {current:?}, {next:?}"
                );
                previous = current;
                lifecycle = next;
            }
        }
        Ok(())
    })();
    let shutdown = state.shutdown_audio_playback_and_wait();
    ensure!(
        shutdown.all_workers_terminated(),
        "device shutdown: {shutdown:?}"
    );
    result
}

fn verify_surge_device_note_meter_changes(
    (clap, vst3, mut sequence): NativeNotePlaybackCase,
) -> anyhow::Result<()> {
    let rate = i64::from(RATE);
    // Keep the musical change and Note away from whole-second render boundaries.
    let shift = 1;
    author_note_meter_changes(&mut sequence, rate, [rate + shift, 2 * rate + shift]);
    assert_device_release((clap, vst3, sequence), shift)
}

#[test]
#[ignore = "requires matching Product, SeqVerse 1.1.0, SDK mda DX10 and a physical output device"]
fn native_routed_seqverse_pattern_reaches_dx10_on_device() -> anyhow::Result<()> {
    verify_seqverse_device_pattern(false)
}

#[test]
#[ignore = "requires matching Product, SeqVerse 1.1.0, SDK mda DX10 and a physical output device"]
fn native_nested_seqverse_pattern_reaches_dx10_on_device() -> anyhow::Result<()> {
    verify_seqverse_device_pattern(true)
}

fn verify_seqverse_device_pattern(nested: bool) -> anyhow::Result<()> {
    let helper = material("MONDRIAN_CLAP_TEST_HELPER");
    let clap = Arc::new(InstalledClapAudioProcessorSpecResolver::new(
        helper.clone(),
    )?);
    let vst3 = Arc::new(InstalledVst3AudioProcessorSpecResolver::new(helper)?);
    let sources = clap.install_library(material("MONDRIAN_SEQVERSE_CLAP"))?;
    let targets = vst3.install_plugin(material("MONDRIAN_MDA_VST3_PLUGIN"))?;
    let source = sources
        .iter()
        .find(|plugin| plugin.plugin_id == "com.henrik.seqverse")
        .context("missing SeqVerse definition")?;
    let target = targets
        .iter()
        .find(|plugin| plugin.name == "mda DX10")
        .context("missing DX10 class")?;
    ensure!(
        source.version.as_deref() == Some("1.1.0") && target.version.as_deref() == Some("3.8.0.0")
    );
    let render = mondrian_audio::AudioRenderContract {
        max_block_frames: BLOCK,
        ..reference_render_contract()
    };
    let mut producer = clap.create_instance(&source.plugin_id, render, None)?;
    let mut instrument = vst3.create_instance(&target.class_id, render, None)?;
    // Use the plugin's captured defaults as the sole parameter source.
    producer.parameters.clear();
    instrument.parameters.clear();
    let (source_id, target_id) = (producer.id, instrument.id);
    let input = "vst3.note-input.0";
    let mut sequence = note_sequence(instrument, input.into(), render.channel_layout, 5);
    let track = sequence.add_audio_track();
    let program = &mut sequence.audio_program;
    program.note_lanes.clear();
    program.routes.retain(|route| {
        !matches!(route.source, AudioRouteSource::Track { track_id, .. } if track_id == track)
    });
    program
        .track_channels
        .get_mut(&track)
        .unwrap()
        .strip
        .pre_fader
        .processors
        .push(producer);
    program.note_routes.push(mondrian_timeline::audio::AudioProcessorNoteRoute {
        id: mondrian_core::AudioRouteId::new(),
        source_id,
        output_port_key: "clap.note-output.4".into(),
        target_id,
        input_port_key: input.into(),
        enabled: true,
    });
    // The reference host plays C4 from 0 to about 1 s and D4 from about
    // 2 to 3 s. Positive offsets avoid DX10's known slicer boundary.
    program.set_constant_musical_time_reference(Some(MusicalTimeReference::new(
        TimelineTime::ZERO,
        TimelineTime::new(192_020, i64::from(RATE))?,
    )?));
    program.outputs[0].strip.fader_db = -24.0;
    let window = |start_ms: i64, end_ms: i64| {
        (start_ms * i64::from(RATE) / 1000)..(end_ms * i64::from(RATE) / 1000)
    };
    // Program meters retain only the most recent block. Observe the interior
    // of each held reference note, leaving both transitions outside the window.
    let first_note = || window(160, 960);
    let second_note = || window(2140, 2940);
    with_device_playback_in_scope((clap, vst3, sequence), nested, |state, output| {
        let ([first, gap, second, late], stream, _) = observe_device_windows(
            state,
            output,
            [
                first_note(),
                window(1600, 1900),
                second_note(),
                window(3660, 3910),
            ],
            0,
        )?;
        ensure!(first > 1e-4 && second > 1e-4 && gap < first * 0.01 && late < second * 0.01,
            "generated device pattern: first {first:e}, gap {gap:e}, second {second:e}, late {late:e}");

        // Starting at 1.5 s in the reference host has no carried note;
        // the next D4 is emitted approximately 0.5 s into the new entry.
        let seek_frame = Rational::FPS_24.num * 3 / (Rational::FPS_24.den * 2);
        state.seek(seek_frame)?;
        await_device_seek_preparation(state, seek_frame)?;
        finish_software_video_preroll(state);
        let ([quiet, resumed], seek_stream, _) =
            observe_device_windows(state, output, [window(1500, 2000), second_note()], 0)?;
        ensure!(
            seek_stream == stream && quiet < first * 0.01 && resumed > second * 0.5,
            "generated device seek: quiet {quiet:e}, resumed {resumed:e}"
        );

        state.stop()?;
        ensure!(state.current_frame() == 0);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            state.pump_audio_output()?;
            let snapshot = state.audio_playback_snapshot();
            let sink = snapshot.output.context("Stop lost the device stream")?;
            ensure!(sink.stream_generation == stream);
            if !sink.active && sink.buffered_frames == 0 && snapshot.in_flight == 0 {
                break;
            }
            ensure!(
                Instant::now() < deadline,
                "Stop did not retire old PCM: {snapshot:?}"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        state.play()?;
        finish_software_video_preroll(state);
        let ([replay], replay_stream, _) =
            observe_device_windows(state, output, [first_note()], 0)?;
        ensure!(
            replay_stream == stream && replay > first * 0.5,
            "no generated Note after Stop: {replay:e}"
        );
        state.pause()?;
        reopen_device_project(state)?;

        state.stop()?;
        state.play()?;
        finish_software_video_preroll(state);
        let ([reopened_note, reopened_gap, reopened_second], _, _) = observe_device_windows(
            state,
            output,
            [first_note(), window(1600, 1900), second_note()],
            0,
        )?;
        ensure!(
            reopened_note > first * 0.5
                && reopened_gap < first * 0.01
                && reopened_second > second * 0.5,
            "restored project: first {reopened_note:e}, gap {reopened_gap:e}, second {reopened_second:e}"
        );
        state.close_project()?;

        println!("SeqVerse device pattern [{first:e}, {gap:e}, {second:e}, {late:e}]; seek [{quiet:e}, {resumed:e}]; replay {replay:e}");
        Ok(())
    })
}

#[test]
#[ignore = "requires matching Product, Note Lab 1.0.0, SDK mda DX10 and a physical output device"]
fn native_routed_note_lab_retains_authored_notes_on_device() -> anyhow::Result<()> {
    verify_routed_note_effect_on_device(
        "MONDRIAN_NOTE_LAB_CLAP",
        "studio.opendaw.note-lab",
        "1.0.0",
        Some(3.0),
    )
}

#[test]
#[ignore = "requires current native audio worker, owned UMP CLAP, SDK mda DX10 and a physical output device"]
fn native_routed_ump_notes_reach_dx10_on_device() -> anyhow::Result<()> {
    verify_routed_note_effect_on_device(
        "MONDRIAN_UMP_THRU_CLAP",
        "org.mondrian.lab.ump-note-thru",
        "0.1",
        None,
    )
}

fn verify_routed_note_effect_on_device(
    source_material: &str,
    plugin_id: &str,
    version: &str,
    transpose_semitones: Option<f64>,
) -> anyhow::Result<()> {
    let helper = material("MONDRIAN_CLAP_TEST_HELPER");
    let clap = Arc::new(InstalledClapAudioProcessorSpecResolver::new(
        helper.clone(),
    )?);
    let vst3 = Arc::new(InstalledVst3AudioProcessorSpecResolver::new(helper)?);
    let effects = clap.install_library(material(source_material))?;
    let instruments = vst3.install_plugin(material("MONDRIAN_MDA_VST3_PLUGIN"))?;
    let effect = effects
        .iter()
        .find(|plugin| plugin.plugin_id == plugin_id)
        .with_context(|| format!("missing Note effect {plugin_id}"))?;
    let instrument = instruments
        .iter()
        .find(|plugin| plugin.name == "mda DX10")
        .context("missing DX10 class")?;
    ensure!(effect.version.as_deref() == Some(version));
    ensure!(instrument.version.as_deref() == Some("3.8.0.0"));

    let render = mondrian_audio::AudioRenderContract {
        max_block_frames: BLOCK,
        ..reference_render_contract()
    };
    let mut producer = clap.create_instance(&effect.plugin_id, render, None)?;
    let mut target = vst3.create_instance(&instrument.class_id, render, None)?;
    if let Some(semitones) = transpose_semitones {
        let transpose = producer
            .parameters
            .iter()
            .find(|(_, parameter)| parameter.ui.display_name.as_deref() == Some("Transpose"))
            .map(|(id, _)| id.clone())
            .context("missing Note Lab Transpose parameter")?;
        producer.parameters.retain(|id, _| *id == transpose);
        producer.set_parameter_automation(ExactAutomationCurve::new(transpose, semitones)?)?;
    }
    target.parameters.clear();

    let (source_id, target_id) = (producer.id, target.id);
    let input = "vst3.note-input.0";
    let mut sequence = note_sequence(target, input.into(), render.channel_layout, 5);
    let track = sequence.add_audio_track();
    let program = &mut sequence.audio_program;
    program.routes.retain(|route| {
        !matches!(route.source, AudioRouteSource::Track { track_id, .. } if track_id == track)
    });
    program
        .track_channels
        .get_mut(&track)
        .unwrap()
        .strip
        .pre_fader
        .processors
        .push(producer);
    let lane = &mut program.note_lanes[0];
    lane.target = AudioNoteTarget {
        track_id: track,
        processor_id: source_id,
        input_port_key: "clap.note-input.0".into(),
    };
    let note = &mut lane.notes[0];
    let rate = i64::from(RATE);
    note.start = TimelineTime::new(rate + 113, rate)?;
    note.end = TimelineTime::new(2 * rate + 37, rate)?;
    note.key = 64;
    program.note_routes.push(AudioProcessorNoteRoute {
        id: mondrian_core::AudioRouteId::new(),
        source_id,
        output_port_key: "clap.note-output.0".into(),
        target_id,
        input_port_key: input.into(),
        enabled: true,
    });
    program.outputs[0].strip.fader_db = -24.0;
    let output = program.outputs[0].id;

    with_device_playback((clap, vst3, sequence), |state| {
        let observe = |state: &mut AppState| {
            observe_device_windows(
                state,
                output,
                [device_held_window(), device_late_window()],
                0,
            )
        };
        let ([held, released], stream, _) = observe(state)?;
        ensure!(
            held > 1e-4 && released < held * 0.01,
            "{plugin_id} device output: held {held:e}, released {released:e}"
        );
        assert_device_transport(state, output, stream, held)?;

        state.pause()?;
        reopen_device_project(state)?;

        state.stop()?;
        state.play()?;
        finish_software_video_preroll(state);
        let ([restored, restored_release], _, _) = observe(state)?;
        ensure!(
            restored > held * 0.5 && restored_release < held * 0.01,
            "reopened {plugin_id} device output: held {restored:e}, released {restored_release:e}"
        );
        state.close_project()?;
        println!("{plugin_id} device peaks: held {held:e}, released {released:e}; reopened {restored:e}, {restored_release:e}");
        Ok(())
    })
}

#[test]
#[ignore = "requires matching Product, Stochas 1.4.0, SDK mda DX10 and a physical output device"]
fn native_routed_stochas_note_off_releases_dx10_on_device() -> anyhow::Result<()> {
    verify_stochas_device_release(false)
}

#[test]
#[ignore = "requires matching Product, Stochas 1.4.0, SDK mda DX10 and a physical output device"]
fn native_nested_stochas_note_off_releases_dx10_on_device() -> anyhow::Result<()> {
    verify_stochas_device_release(true)
}

fn verify_stochas_device_release(nested: bool) -> anyhow::Result<()> {
    let helper = material("MONDRIAN_VST3_TEST_HELPER");
    let clap = Arc::new(InstalledClapAudioProcessorSpecResolver::new(
        helper.clone(),
    )?);
    let vst3 = Arc::new(InstalledVst3AudioProcessorSpecResolver::new(helper)?);
    let sources = vst3.install_plugin(material("MONDRIAN_STOCHAS_VST3_BINARY"))?;
    let targets = vst3.install_plugin(material("MONDRIAN_MDA_VST3_PLUGIN"))?;
    let source = sources
        .iter()
        .find(|plugin| plugin.name == "Stochas")
        .context("missing Stochas class")?;
    let target = targets
        .iter()
        .find(|plugin| plugin.name == "mda DX10")
        .context("missing DX10 class")?;
    ensure!(
        source.version.as_deref() == Some("1.4.0") && target.version.as_deref() == Some("3.8.0.0")
    );
    let render = mondrian_audio::AudioRenderContract {
        max_block_frames: BLOCK,
        ..reference_render_contract()
    };
    let mut producer = vst3.create_instance(&source.class_id, render, None)?;
    let mut instrument = vst3.create_instance(&target.class_id, render, None)?;
    // This qualification uses plugin-owned state without saved host parameter references.
    producer.parameters.clear();
    instrument.parameters.clear();
    let config = producer.opaque_state.as_mut().context("missing Stochas state")?;
    let field = br#"midipass val="1""#;
    let position = config
        .windows(field.len())
        .position(|value| value == field)
        .context("expected initial Stochas MIDI Thru mode")?;
    config[position + field.len() - 2] = b'3';

    let source_id = producer.id;
    let target_id = instrument.id;
    let note_port = "vst3.note-input.0";
    let mut sequence = note_sequence(instrument, note_port.into(), render.channel_layout, 4);
    let upstream_track = sequence.add_audio_track();
    let program = &mut sequence.audio_program;
    // The generator contributes events. The sole PCM route retains the instrument.
    program.routes.retain(|route| {
        !matches!(route.source, AudioRouteSource::Track { track_id, .. } if track_id == upstream_track)
    });
    program
        .track_channels
        .get_mut(&upstream_track)
        .unwrap()
        .strip
        .pre_fader
        .processors
        .push(producer);
    program.note_lanes[0].target.track_id = upstream_track;
    program.note_lanes[0].target.processor_id = source_id;
    program.note_routes.push(mondrian_timeline::audio::AudioProcessorNoteRoute {
        id: mondrian_core::AudioRouteId::new(),
        source_id,
        output_port_key: "vst3.note-output.0".into(),
        target_id,
        input_port_key: note_port.into(),
        enabled: true,
    });
    // DX10's SDK 3.8.0 implementation consumes events at the end of a
    // 16-sample slice without processing them. Exercise transport with a
    // score one sample past the integral-second boundaries after Stop.
    assert_device_release_in_scope((clap, vst3, sequence), 1, nested)
}

#[test]
#[ignore = "requires matching Product, published DISTRHO Nekobi and a physical output device; emits a quiet tone"]
fn native_nekobi_midi1_note_off_releases_on_device() -> anyhow::Result<()> {
    assert_device_release(nekobi_device_case(4)?, 0)
}

#[test]
#[ignore = "requires matching Product, published DISTRHO Nekobi and a physical output device; emits a quiet tone"]
fn native_nekobi_midi1_repeats_notes_for_one_minute_on_device() -> anyhow::Result<()> {
    const PERIOD: i64 = 3;
    const REPEATS: usize = 20;
    let duration_seconds = PERIOD * REPEATS as i64;
    let (clap, vst3, mut sequence) = nekobi_device_case(duration_seconds + 1)?;
    let lane = &mut sequence.audio_program.note_lanes[0];
    let template = lane.notes[0].clone();
    let mut notes = Vec::with_capacity(REPEATS);
    for index in 0..REPEATS {
        let base = index as i64 * PERIOD;
        notes.push(AudioNote {
            id: AudioNoteId::new(),
            start: TimelineTime::new(base + 1, 1)?,
            end: TimelineTime::new(base + 2, 1)?,
            ..template.clone()
        });
    }
    lane.notes = AuthoringList::from(notes);
    let output = &mut sequence.audio_program.outputs[0];
    output.strip.fader_db = -24.0;
    let program = output.id;
    let rate = i64::from(RATE);
    let windows: [Range<i64>; REPEATS * 2] = std::array::from_fn(|i| {
        let base = i as i64 / 2 * PERIOD * rate;
        if i % 2 == 0 {
            (base + 5 * rate / 4)..(base + 7 * rate / 4)
        } else {
            (base + 5 * rate / 2)..(base + PERIOD * rate)
        }
    });
    with_device_playback((clap, vst3, sequence), |state| {
        let required_callback_frames = u64::try_from(duration_seconds)? * u64::from(RATE);
        let (peaks, _, _) =
            observe_device_windows(state, program, windows, required_callback_frames)?;
        for (index, pair) in peaks.chunks_exact(2).enumerate() {
            ensure!(
                pair[0] > 1e-4 && pair[1] < pair[0] * 0.01,
                "MIDI 1 note cycle {index}: held {:e}, released {:e}",
                pair[0],
                pair[1]
            );
        }
        let output = state.audio_playback_snapshot().output.context("lost device output")?;
        println!(
            "MIDI 1 device endurance: {REPEATS} Note pairs, {} callbacks, {} consumed frames",
            output.callback_count, output.active_callback_consumed_frames
        );
        Ok(())
    })
}

fn nekobi_device_case(duration_seconds: i64) -> anyhow::Result<NativeNotePlaybackCase> {
    const ID: &str = "studio.kx.distrho.Nekobi";
    let helper = material("MONDRIAN_CLAP_TEST_HELPER");
    let library = material("MONDRIAN_NEKOBI_CLAP");
    let clap = Arc::new(InstalledClapAudioProcessorSpecResolver::new(
        helper.clone(),
    )?);
    let vst3 = Arc::new(InstalledVst3AudioProcessorSpecResolver::new(
        helper.clone(),
    )?);
    clap.install_library(library.clone())?;
    let render = mondrian_audio::AudioRenderContract {
        max_block_frames: BLOCK,
        channel_layout: AudioChannelLayout::Mono,
        ..reference_render_contract()
    };
    let instance = clap.create_instance(ID, render, None)?;
    let offer =
        probe_clap_note_processing_offer(&helper, &library, ID, render, Some(captured(&instance)))?;
    let [port] = offer.notes.contract.ports.as_slice() else {
        anyhow::bail!("expected one Nekobi MIDI 1 input");
    };
    ensure!(port.completion == mondrian_audio::AudioNoteCompletionPolicy::SuccessfulKeyOffBlock);
    let sequence = note_sequence(
        instance,
        port.port_key.clone(),
        render.channel_layout,
        duration_seconds,
    );
    Ok((clap, vst3, sequence))
}

fn reopen_device_project(state: &mut AppState) -> anyhow::Result<()> {
    let session = state.authoring_session_id().context("missing source project session")?;
    let saved = state
        .active_sequence()
        .context("missing routed sequence")?
        .audio_program
        .clone();
    let directory = tempfile::tempdir()?;
    let archive = directory.path().join("routed-notes.mdp");
    state.save_project_file_as(archive.clone())?;
    state.close_project()?;
    ensure!(!state.has_open_project());
    state.open_project_file(archive)?;
    let reopened = state.authoring_session_id().context("missing reopened project session")?;
    ensure!(
        reopened != session,
        "reopen reused an old authoring session"
    );
    let restored = &state.active_sequence().context("missing reopened sequence")?.audio_program;
    ensure!(
        *restored == saved,
        "reopen changed the routed program or native state"
    );
    Ok(())
}

fn with_device_playback<T>(
    case: NativeNotePlaybackCase,
    observe: impl FnOnce(&mut AppState) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    with_device_playback_in_scope(case, false, |state, _| observe(state))
}

fn with_device_playback_in_scope<T>(
    (clap, vst3, sequence): NativeNotePlaybackCase,
    nested: bool,
    observe: impl FnOnce(&mut AppState, ProgramOutputId) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    let mut state = AppState::with_native_audio_catalogs(clap, vst3);
    let sequence = if nested {
        let duration = sequence.total_duration()?;
        nest_playback_score_with_durations(
            &mut state,
            sequence,
            TimelineTime::ZERO,
            TimelineTime::ZERO,
            duration,
            duration,
        )
    } else {
        sequence
    };
    let program = sequence.audio_program.outputs[0].id;
    state.test_set_sequence(Some(sequence));
    let result = (|| {
        state.play()?;
        finish_software_video_preroll(&mut state);
        observe(&mut state, program)
    })();
    let shutdown = state.shutdown_audio_playback_and_wait();
    ensure!(
        shutdown.all_workers_terminated(),
        "device shutdown: {shutdown:?}"
    );
    result
}

fn assert_device_release(
    case: NativeNotePlaybackCase,
    score_shift_samples: i64,
) -> anyhow::Result<()> {
    assert_device_release_in_scope(case, score_shift_samples, false)
}

fn assert_device_release_in_scope(
    (clap, vst3, mut released): NativeNotePlaybackCase,
    score_shift_samples: i64,
    nested: bool,
) -> anyhow::Result<()> {
    let output = &mut released.audio_program.outputs[0];
    output.strip.fader_db = -24.0;
    let note = &mut released.audio_program.note_lanes[0].notes[0];
    let rate = i64::from(RATE);
    note.start = TimelineTime::new(rate + score_shift_samples, rate)?;
    note.end = TimelineTime::new(2 * rate + score_shift_samples, rate)?;
    let mut held = released.clone();
    held.audio_program.note_lanes[0].notes[0].end = TimelineTime::new(4, 1)?;
    let capture = |sequence, exercise_transport| {
        with_device_playback_in_scope(
            (clap.clone(), vst3.clone(), sequence),
            nested,
            |state, program| {
                let (peak, stream, _) = observe_device_windows(
                    state,
                    program,
                    [device_held_window(), device_late_window()],
                    0,
                )?;
                if exercise_transport {
                    assert_device_transport(state, program, stream, peak[0])?;
                }
                Ok(peak)
            },
        )
    };
    let [release_held, release_late] = capture(released, true).context("released Note")?;
    let [control_held, control_late] = capture(held, false).context("held Note control")?;
    ensure!(
        release_held > 1e-4 && control_held > 1e-4 && control_late > 1e-4
            && release_late < control_late * 0.01,
        "Program peak: held {release_held:e}/{control_held:e}, late {release_late:e}/{control_late:e}"
    );
    println!(
        "Note Off on physical output: held {release_held:e}/{control_held:e}, late {release_late:e}/{control_late:e}"
    );
    Ok(())
}

fn device_held_window() -> Range<i64> {
    (i64::from(RATE) * 5 / 4)..(i64::from(RATE) * 7 / 4)
}

fn device_late_window() -> Range<i64> {
    (i64::from(RATE) * 3)..(i64::from(RATE) * 7 / 2)
}

fn assert_device_transport(
    state: &mut AppState,
    program: ProgramOutputId,
    stream: u64,
    baseline_peak: f32,
) -> anyhow::Result<()> {
    ensure!(baseline_peak > 1e-4);
    let fps = Rational::FPS_24.num / Rational::FPS_24.den;
    let chase_frame = fps * 5 / 4;
    let chase_window = (i64::from(RATE) * 11 / 8)..(i64::from(RATE) * 15 / 8);
    let seek = |state: &mut AppState,
                frame,
                window: Range<i64>,
                supersede|
     -> anyhow::Result<f32> {
        let prior = state.audio_playback_snapshot();
        let previous_generation = prior.generation;
        if supersede {
            state.seek(chase_frame)?;
        }
        let submitted = Instant::now();
        state.seek(frame)?;
        let submission = submitted.elapsed();
        ensure!(state.current_frame() == frame);
        // Retire the old callback interval, then install the fresh source.
        let retirement = previous_generation + 1 + u64::from(supersede);
        let generation = retirement + 1;
        ensure!(state.audio_playback_snapshot().generation == retirement);
        await_device_seek_preparation(state, frame)?;
        ensure!(state.audio_playback_snapshot().generation == generation);
        let source_installation = submitted.elapsed();
        finish_software_video_preroll(state);
        let ([peak], observed_stream, first_callback) =
            observe_device_windows(state, program, [window], 0)?;
        println!(
            "Seek accepted in {submission:?}; source installed in {source_installation:?}; first device consumption observed in {:?}",
            first_callback.duration_since(submitted),
        );
        ensure!(state.audio_playback_snapshot().generation == generation);
        ensure!(
            observed_stream == stream,
            "seek must keep the native output stream"
        );
        Ok(peak)
    };

    let chased =
        seek(state, chase_frame, chase_window.clone(), false).context("seek inside Note")?;
    ensure!(
        chased > baseline_peak * 0.5,
        "seek must chase the spanning Note: {chased:e}"
    );
    let quiet = seek(state, 3 * fps, device_late_window(), true).context("seek past Note Off")?;
    ensure!(
        quiet < baseline_peak * 0.01,
        "old Note leaked past seek: {quiet:e}"
    );
    let chased = seek(state, chase_frame, chase_window, false).context("seek back before Stop")?;
    ensure!(chased > baseline_peak * 0.5);

    // Stop overtakes a live seek before its preparation result can be admitted.
    state.seek(3 * fps)?;
    let stopped_generation = state.audio_playback_snapshot().generation + 1;
    state.stop()?;
    ensure!(state.current_frame() == 0);
    ensure!(state.playback_engine.snapshot().state == mondrian_playback::TransportState::Stopped);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        state.pump_audio_output()?;
        let audio = state.audio_playback_snapshot();
        ensure!(audio.generation == stopped_generation);
        let output = audio.output.context("Stop lost the device stream")?;
        ensure!(output.stream_generation == stream);
        if !output.active && output.buffered_frames == 0 && audio.in_flight == 0 {
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "Stop did not retire old PCM: {audio:?}"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    state.play()?;
    ensure!(state.audio_playback_snapshot().generation > stopped_generation);
    finish_software_video_preroll(state);
    let ([cold, first_note], observed_stream, _) = observe_device_windows(
        state,
        program,
        [
            (i64::from(RATE) / 4)..(i64::from(RATE) * 3 / 4),
            device_held_window(),
        ],
        0,
    )
    .context("restart from Stop")?;
    ensure!(
        observed_stream == stream,
        "Stop/Play must keep the native output stream"
    );
    ensure!(
        cold < baseline_peak * 0.01,
        "old Note survived Stop: {cold:e}"
    );
    ensure!(
        first_note > baseline_peak * 0.5,
        "no authored Note after Stop: {first_note:e}"
    );
    let generation_before_error = state.audio_playback_snapshot().generation;
    let resolver = Arc::clone(&state.audio_processor_resolver);
    state.audio_processor_resolver = Arc::new(mondrian_audio::BuiltInAudioProcessorResolver);
    state.seek(3 * fps)?;
    let refusal = await_device_seek_preparation(state, 3 * fps);
    state.audio_processor_resolver = resolver;
    let snapshot = state.audio_playback_snapshot();
    ensure!(refusal.is_err(), "native source preparation must fail");
    ensure!(state.current_frame() == 3 * fps);
    ensure!(state.playback_engine.snapshot().state == mondrian_playback::TransportState::Paused);
    ensure!(snapshot.generation == generation_before_error + 1);
    let inactive = snapshot.output.context("failed Seek lost device")?;
    ensure!(
        !inactive.active
            && inactive.stream_underrun_frames == 0
            && inactive.stream_generation == stream
    );
    println!("failed native preparation left the requested paused coordinate and inactive device");
    println!("Native device Seek and Stop/Play: chase {chased:e}, after Off {quiet:e}, replay {cold:e}/{first_note:e}");
    Ok(())
}

fn await_device_seek_preparation(state: &mut AppState, frame: i64) -> anyhow::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(15);
    while state.audio_source_preparation.is_pending() {
        state.pump_audio_output()?;
        ensure!(
            state.current_frame() == frame,
            "cold Seek clock advanced before preparation"
        );
        ensure!(
            Instant::now() < deadline,
            "cold Seek preparation did not settle"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    Ok(())
}

pub(super) fn observe_device_windows<const N: usize>(
    state: &mut AppState,
    program: ProgramOutputId,
    windows: [Range<i64>; N],
    minimum_callback_frames: u64,
) -> anyhow::Result<([f32; N], u64, Instant)> {
    let program_layout = state
        .active_sequence()
        .context("missing active audio sequence")?
        .settings
        .audio_channel_layout;
    let last_sample = windows.last().context("at least one meter window required")?.end;
    let observation_seconds = u64::try_from(last_sample)?.div_ceil(u64::from(RATE));
    let deadline = Instant::now() + Duration::from_secs(observation_seconds + 30);
    let mut generation = state.audio_playback_snapshot().generation;
    let mut identity = None;
    let mut first_callback = None;
    let mut peaks: [Option<f32>; N] = [None; N];
    loop {
        state.advance_playback_clock_at(Instant::now());
        state.pump_audio_output()?;
        let audio = state.audio_playback_snapshot();
        if audio.generation != generation {
            ensure!(
                identity.is_none(),
                "active PCM generation changed: {audio:?}"
            );
            // Initial device negotiation can replace a not-yet-active generation.
            // Meter observations from that abandoned generation prove no delivery.
            generation = audio.generation;
            peaks.fill(None);
            first_callback = None;
        }
        ensure!(
            audio.render_substitution_count == 0
                && audio.render_generation_recovery_count == 0
                && audio.underrun_recovery_count == 0
                && audio.active_interval_underrun_frames == 0
                && audio.output_lifecycle.lost_count == 0
                && audio.output.is_none_or(
                    |output| !output.stream_failed && output.stream_underrun_frames == 0
                ),
            "device lost native PCM continuity: {audio:?}"
        );
        if let Some(output) = audio.output
            && output.active
            && output.active_callback_consumed_frames > 0
        {
            first_callback.get_or_insert(output.captured_at);
        }
        if let Some(frame) = state.latest_audio_meter_frame() {
            let end = frame.start_sample + i64::try_from(frame.frames)?;
            if frame.frames > 0
                && let Some(index) = windows
                    .iter()
                    .position(|window| frame.start_sample >= window.start && end <= window.end)
            {
                let peak = &mut peaks[index];
                let reading = frame
                    .target(AudioMeterTarget::ProgramOutput(program))
                    .context("missing native Main output meter")?;
                ensure!(reading.channels.len() == program_layout.channel_count());
                let block = reading
                    .channels
                    .iter()
                    .map(|channel| channel.sample_peak_linear)
                    .fold(0.0_f32, f32::max);
                *peak = Some(peak.map_or(block, |largest| largest.max(block)));
            }
        }
        if let (Some(output), Some(anchor)) = (audio.output, audio.media_anchor)
            && output.active
            && output.active_callback_consumed_frames > 0
            && state.playback_clock_master() == Some(mondrian_playback::ClockMaster::AudioDevice)
        {
            let current = (audio.generation, output.stream_generation);
            ensure!(
                *identity.get_or_insert(current) == current,
                "device or PCM generation changed"
            );
            ensure!(output.contract.sample_rate == RATE && anchor.rate().hz() == RATE);
            let head = anchor.sample() + i64::try_from(output.active_callback_consumed_frames)?;
            if head >= last_sample
                && output.active_callback_consumed_frames >= minimum_callback_frames
            {
                let path = state
                    .active_audio_monitoring_path_evidence()
                    .context("missing native Program-to-device mapping")?;
                ensure!(path.stream_generation == output.stream_generation);
                ensure!(path.delivery.program_layout == program_layout);
                ensure!(path.delivery.target_layout == output.contract.channel_layout);
                println!(
                    "{} {} Hz ({program_layout:?} to {:?}): callback consumed through sample {head}, underruns {}",
                    path.device.host_name, RATE, path.delivery.target_layout, output.underrun_frames()
                );
                ensure!(
                    peaks.iter().all(Option::is_some),
                    "missing Program meter window: {windows:?}, {peaks:?}"
                );
                return Ok((
                    peaks.map(|peak| peak.unwrap_or_default()),
                    output.stream_generation,
                    first_callback.context("missing observation of initial device consumption")?,
                ));
            }
        } else if identity.is_some() {
            anyhow::bail!("lost the active device clock: {audio:?}");
        }
        ensure!(
            Instant::now() < deadline,
            "device meter observation timed out: {windows:?}, {audio:?}"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn material(name: &str) -> PathBuf {
    let path = PathBuf::from(std::env::var_os(name).expect("explicit native test material"));
    assert!(path.is_absolute() && path.exists(), "{name}");
    path
}

fn captured(instance: &AudioProcessorInstance) -> &[u8] {
    let state = instance.opaque_state.as_deref().expect("one captured native state");
    assert!(!state.is_empty());
    state
}

fn note_sequence(
    instance: AudioProcessorInstance,
    input_port_key: String,
    layout: AudioChannelLayout,
    duration_seconds: i64,
) -> Sequence {
    let processor_id = instance.id;
    let time = |sample| TimelineTime::new(sample as i64, i64::from(RATE)).unwrap();
    let mut sequence = Sequence::new("Native Note Off playback");
    sequence.settings.frame_rate = Rational::FPS_24;
    sequence.settings.audio_sample_rate = RATE;
    sequence.settings.audio_channel_layout = layout;
    sequence.video_tracks[0]
        .add_clip(
            Clip::new_solid_color(
                AssetId::new(),
                Color::from_rgba8(0, 0, 0, 255),
                TimelineTime::ZERO,
                TimelineTime::new(duration_seconds, 1).unwrap(),
            )
            .unwrap(),
        )
        .unwrap();
    let track_id = sequence.audio_tracks[0].id;
    sequence
        .audio_program
        .track_channels
        .get_mut(&track_id)
        .unwrap()
        .strip
        .pre_fader
        .processors
        .push(instance);
    sequence.audio_program.set_constant_musical_time_reference(Some(
        MusicalTimeReference::new(TimelineTime::ZERO, TimelineTime::new(1, 2).unwrap()).unwrap(),
    ));
    sequence.audio_program.note_lanes.push(AudioNoteLane {
        schema_version: 1,
        id: AudioNoteLaneId::new(),
        target: AudioNoteTarget { track_id, processor_id, input_port_key },
        notes: AuthoringList::from(vec![AudioNote {
            id: AudioNoteId::new(),
            start: time(NOTE_ON),
            end: time(NOTE_OFF),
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
    let output = sequence.audio_program.outputs[0].id;
    sequence.audio_program.routes.clear();
    sequence.audio_program.routes.push(AudioRoute::new(
        AudioRouteSource::ProcessorOutput { processor_id, port: AudioProcessorOutputPort::Main },
        AudioRouteDestination::Output(output),
    ));
    sequence
}

fn assert_released(
    clap: Arc<InstalledClapAudioProcessorSpecResolver>,
    vst3: Arc<InstalledVst3AudioProcessorSpecResolver>,
    released: Sequence,
) -> [Option<String>; 2] {
    // Reuse the actual native state and complete graph. Only the score's end
    // coordinate differs. Oscillator phase can differ across native instances.
    let mut held = released.clone();
    held.audio_program.note_lanes[0].notes[0].end = TimelineTime::new(3, 1).unwrap();
    let (released, released_name) = capture_playback(
        AppState::with_native_audio_catalogs(clap.clone(), vst3.clone()),
        released,
        true,
    );
    let (held, held_name) = capture_playback(
        AppState::with_native_audio_catalogs(clap, vst3),
        held,
        false,
    );
    let held_before_off = mean_power(&held[NOTE_OFF / 2..NOTE_OFF]);
    let released_before_off = mean_power(&released[NOTE_OFF / 2..NOTE_OFF]);
    let held_late = mean_power(&held[RATE as usize..]);
    let released_late = mean_power(&released[RATE as usize..]);
    assert!(
        held_before_off > 1e-8 && released_before_off > 1e-8 && held_late > 1e-8,
        "expected audible notes before Note Off and a late held control: {held_before_off:e}, {released_before_off:e}, {held_late:e}",
    );
    assert!(
        released_late < held_late * 1e-4,
        "Note Off at {NOTE_OFF} must make the late playback window quieter: released {released_late:e}, held {held_late:e}",
    );
    [released_name, held_name]
}

fn mean_power(frames: &[[f32; 2]]) -> f64 {
    frames.iter().flatten().map(|&sample| f64::from(sample).powi(2)).sum::<f64>()
        / (frames.len() * 2) as f64
}

fn capture_playback(
    mut app: AppState,
    sequence: Sequence,
    verify_transport: bool,
) -> (Vec<[f32; 2]>, Option<String>) {
    let source = sequence.audio_program.routes.first().map(|route| route.source.clone());
    let transport_intervals = if verify_transport { 4 } else { 0 };
    let captured_frames =
        CAPTURE_FRAMES + WATERMARK + transport_intervals * (TRANSPORT_PROBE_FRAMES + WATERMARK);
    let output = start_software_note_capture(&mut app, sequence, captured_frames);
    let pcm = capture_generation(&mut app, &output, 0, CAPTURE_FRAMES);
    let name = source
        .as_ref()
        .and_then(|source| app.live_audio_processor_output_name(source))
        .map(str::to_owned);
    if verify_transport {
        assert_note_transport(&mut app, &output);
    }
    assert!(app.shutdown_audio_playback_and_wait().all_workers_terminated());
    assert!(
        !output.lock().overflow,
        "software capture must retain every PCM window"
    );
    assert!(pcm.iter().flatten().all(|sample| sample.is_finite()));
    (pcm, name)
}

fn start_software_note_capture(
    app: &mut AppState,
    sequence: Sequence,
    captured_frames: usize,
) -> Arc<Mutex<CaptureState>> {
    let scenario = Scenario {
        mode: 0,
        chunk: BLOCK,
        watermark: WATERMARK,
        capture_windows: captured_frames.div_ceil(BLOCK),
        capture_clears: 24,
        output_capacity: WATERMARK,
        lookahead: 0,
    };
    let config = AudioPlaybackConfig {
        sample_rate: RATE,
        channel_layout: AudioChannelLayout::Stereo,
        chunk_frames: BLOCK,
        preroll_frames: BLOCK,
        high_watermark_frames: scenario.watermark,
        max_in_flight: 1,
        ..AudioPlaybackConfig::product_default()
    };
    let output = install_software_output(app, config, scenario);
    app.test_set_sequence(Some(sequence));
    start_software_playback(app, &output);
    output
}

fn seek_and_capture_note(
    app: &mut AppState,
    output: &Arc<Mutex<CaptureState>>,
    frame: i64,
    sample: i64,
) -> Vec<[f32; 2]> {
    let prior = app.audio_playback_snapshot();
    assert_eq!(prior.output.unwrap().buffered_frames, WATERMARK);
    wait_for_device_clock(output);
    app.seek(frame).unwrap();
    assert_eq!(app.current_frame(), frame);
    assert_eq!(
        app.audio_playback_snapshot().generation,
        prior.generation + 1
    );
    assert!(!output.lock().snapshot.active);
    assert!(output.lock().queue.is_empty(), "retire old PCM at seek");
    await_device_seek_preparation(app, frame).unwrap();
    assert_eq!(
        app.audio_playback_snapshot().generation,
        prior.generation + 2
    );
    assert!(!output.lock().snapshot.active);
    finish_software_video_preroll(app);
    observe_inactive_device_callback(app, output);
    capture_generation(app, output, sample, TRANSPORT_PROBE_FRAMES)
}

fn assert_note_transport(app: &mut AppState, output: &Arc<Mutex<CaptureState>>) {
    let chase_frame = 1;
    let fps = Rational::FPS_24.num / Rational::FPS_24.den;
    let chase_sample = i64::from(RATE) / fps;
    let after_off_frame = fps;
    let chased = seek_and_capture_note(app, output, chase_frame, chase_sample);
    let held = mean_power(&chased);
    assert!(
        held > 1e-8,
        "fresh entry in a spanning note must chase: {held:e}"
    );
    let quiet = seek_and_capture_note(app, output, after_off_frame, i64::from(RATE));
    assert!(
        mean_power(&quiet) < held * 1e-4,
        "no old voice after seeking past Note Off"
    );
    let chased = seek_and_capture_note(app, output, chase_frame, chase_sample);
    assert!(
        mean_power(&chased) > 1e-8,
        "seek back must chase exactly the current score"
    );

    let previous_generation = app.audio_playback_snapshot().generation;
    wait_for_device_clock(output);
    app.stop().unwrap();
    assert_eq!(app.current_frame(), 0);
    assert_eq!(
        app.playback_engine.snapshot().state,
        mondrian_playback::TransportState::Stopped
    );
    assert_eq!(
        app.audio_playback_snapshot().generation,
        previous_generation + 1
    );
    assert!(!output.lock().snapshot.active);
    assert!(
        output.lock().queue.is_empty(),
        "stop must retire queued native audio"
    );

    app.play().unwrap();
    finish_software_video_preroll(app);
    observe_inactive_device_callback(app, output);
    assert!(app.audio_playback_snapshot().generation > previous_generation + 1);
    let restarted = capture_generation(app, output, 0, TRANSPORT_PROBE_FRAMES);
    // The first complete block contains no authored event. Keep the stale
    // voice check independent of the vendor's within-block attack timing.
    assert!(
        mean_power(&restarted[..BLOCK]) < held * 1e-4,
        "old note must not survive Stop"
    );
    assert!(
        mean_power(&restarted[2 * BLOCK..]) > 1e-8,
        "new score Note On must survive Stop"
    );
}

// Transport actions use the actual wall clock. A fast software capture may
// finish before its last simulated callback, so let wall time reach that
// callback before beginning the next transport interval.
fn wait_for_device_clock(output: &Arc<Mutex<CaptureState>>) {
    let last_callback = output.lock().snapshot.captured_at;
    std::thread::sleep(last_callback.saturating_duration_since(Instant::now()));
}

fn observe_inactive_device_callback(app: &AppState, output: &Arc<Mutex<CaptureState>>) {
    let mut output = output.lock();
    assert!(!output.snapshot.active);
    let silence = output.callback(BLOCK, app.playback_observation_instant_anchor);
    assert!(silence.iter().all(|sample| *sample == [0.0; 2]));
}

fn capture_generation(
    app: &mut AppState,
    output: &Arc<Mutex<CaptureState>>,
    start_sample: i64,
    frames: usize,
) -> Vec<[f32; 2]> {
    capture_generation_with_check(app, output, start_sample, frames, |_, _, _| {})
}

fn capture_generation_with_check(
    app: &mut AppState,
    output: &Arc<Mutex<CaptureState>>,
    start_sample: i64,
    frames: usize,
    mut check: impl FnMut(&mut AppState, usize, Instant),
) -> Vec<[f32; 2]> {
    let generation = app.audio_playback_snapshot().generation;
    let anchor = app.playback_observation_instant_anchor;
    let mut pcm = Vec::with_capacity(frames);
    refill(app, generation, start_sample, 0, anchor);
    while pcm.len() < frames {
        let consumed = (pcm.len() + BLOCK) as u64;
        let observed_at =
            anchor + Duration::from_nanos((consumed * 1_000_000_000).div_ceil(u64::from(RATE)));
        pcm.extend(output.lock().consume(BLOCK, observed_at));
        refill(app, generation, start_sample, pcm.len(), observed_at);
        check(app, pcm.len(), observed_at);
    }
    assert!(pcm.iter().flatten().all(|sample| sample.is_finite()));
    pcm
}

fn refill(app: &mut AppState, generation: u64, start_sample: i64, consumed: usize, at: Instant) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        // Surge can publish authoring notifications after processing starts.
        // The production pump services the exact terminal batch and retries it
        // before the retained generation may continue at its PCM frontier.
        app.pump_audio_output_clocked_for_test(&mut || at, &mut |_, event| {
            if let AudioPlaybackEvent::RenderGenerationInvalidated { reason, failed_start_sample, .. } = event {
                panic!("native render at {failed_start_sample}, PCM {start_sample}+{consumed}: {reason}");
            }
        })
        .unwrap_or_else(|error| panic!("PCM {start_sample}+{consumed}: {error}"));
        let snapshot = app.audio_playback_snapshot();
        assert_eq!(snapshot.generation, generation, "{snapshot:?}");
        if snapshot.state != AudioPlaybackState::NativeAuthorPending {
            assert_healthy(snapshot, generation);
            let output = snapshot.output.unwrap();
            if snapshot.in_flight == 0 && output.buffered_frames == WATERMARK {
                assert!(output.active && snapshot.activation_preroll_satisfied);
                assert_eq!(snapshot.media_anchor.unwrap().sample(), start_sample);
                assert_eq!(
                    snapshot.next_start_sample,
                    start_sample + (consumed + WATERMARK) as i64
                );
                assert_eq!(output.active_callback_consumed_frames, consumed as u64);
                return;
            }
        }
        assert!(
            Instant::now() < deadline,
            "Surge refill at {consumed}: {snapshot:?}"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}
