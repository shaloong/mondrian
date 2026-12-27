use super::*;
use mondrian_audio::{
    probe_clap_note_processing_offer, probe_vst3_plugin_registration, AudioProcessingMode,
    AudioProcessorHostError, AudioProcessorPrepareRequest, AudioProcessorResolver,
    AudioRenderContract, DiscoveredClapAudioProcessorSpecResolver,
    DiscoveredVst3AudioProcessorSpecResolver, IsolatedAudioProcessorResolver,
    IsolatedAudioProcessorSpecResolver, IsolatedAudioProcessorWorkerSpec,
};
use mondrian_core::{
    AudioNoteId, AudioNoteLaneId, AuthoringList, AutomationSegmentInterpolation,
    ExactAutomationCurve, ExactAutomationKeyframe, MusicalMeterChange, MusicalTempoChange,
    MusicalTimeReference, MusicalTimeSignature, MusicalTimeline, ParameterId, ProgramOutputId,
};
use mondrian_timeline::audio::{
    AudioChannelStrip, AudioChannelStripOutputPort, AudioNote, AudioNoteLane, AudioNoteTarget,
    AudioProcessorInstance, AudioProgramOutput, AudioRoute, AudioRouteDestination,
    AudioRouteSource, ProgramOutputMainSource,
};
use mondrian_timeline::AudioProcessorOutputPort;

#[test]
#[ignore = "current Product, owned CLAP sidechain fixture, FFmpeg with libx264/PCM24"]
fn production_queue_clap_transport_reaches_main_and_stem_artifacts() {
    qualify(true, false);
}

#[test]
#[ignore = "current Product, owned CLAP dynamic-tail fixture and FFmpeg PCM24"]
fn production_queue_clap_dynamic_tail_respects_authored_export_range() {
    assert!(ffmpeg_is_available_for_test());
    let render = native_stem_render(AudioChannelLayout::Stereo);
    let fps = Rational::FPS_24;
    let frames_per_video_frame =
        usize::try_from(i64::from(render.sample_rate) * fps.den / fps.num).unwrap();
    let last_source_frame = frames_per_video_frame - 1;
    // Mode 29 starts at zero tail and requests four samples on a unit impulse.
    let tail_frame = last_source_frame + 4;
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source.wav");
    write_source_with_samples(&source, render.sample_rate, 1, |frame| {
        if frame == last_source_frame {
            [1.0, -0.25]
        } else if frame == frames_per_video_frame {
            // Material beyond the authored clip must not enter the tail.
            [-0.5, 0.5]
        } else {
            [0.0; 2]
        }
    });
    let catalog = Arc::new(
        DiscoveredClapAudioProcessorSpecResolver::discover(
            native_stem_material("MONDRIAN_CLAP_TEST_HELPER"),
            [native_stem_material("MONDRIAN_CLAP_SIDECHAIN_TEST_PLUGIN")],
        )
        .unwrap(),
    );
    let mut state = vec![29];
    state.extend_from_slice(&0.5_f32.to_le_bytes());
    let instance = catalog
        .create_instance("org.mondrian.fixture.sidechain", render, Some(state))
        .unwrap();
    let pcm = clip_tail_pcm24_publications(
        directory.path(),
        catalog,
        render,
        &source,
        1,
        [1, 2].map(|end_frame| (end_frame, instance.clone())),
    );
    for (end_frame, pcm) in pcm {
        for (frame, bytes) in pcm.chunks_exact(8).enumerate() {
            let actual = [
                f32::from_le_bytes(bytes[..4].try_into().unwrap()),
                f32::from_le_bytes(bytes[4..].try_into().unwrap()),
            ];
            let expected = if frame == tail_frame {
                [1.0 - 2.0_f32.powi(-23), -0.25]
            } else {
                [0.0; 2]
            };
            assert_eq!(actual, expected, "work area {end_frame}, sample {frame}");
        }
    }
}

#[test]
#[ignore = "current Product, published DuskVerb 2 v1.0.3 and FFmpeg PCM24"]
fn production_queue_duskverb_freeze_follows_the_authored_export_range() {
    use mondrian_audio::{probe_clap_plugin_registration, AudioProcessorTail};

    assert!(ffmpeg_is_available_for_test());
    let render = native_stem_render(AudioChannelLayout::Stereo);
    let fps = Rational::FPS_24;
    let samples_per_frame = i64::from(render.sample_rate) * fps.den / fps.num;
    let clip_video_frames = fps.num / (2 * fps.den);
    let clip_samples = clip_video_frames * samples_per_frame;
    let helper = native_stem_material("MONDRIAN_CLAP_TEST_HELPER");
    let binary = native_stem_material("MONDRIAN_DUSKVERB_CLAP");
    let catalog = Arc::new(
        DiscoveredClapAudioProcessorSpecResolver::discover(helper.clone(), [binary.clone()])
            .unwrap(),
    );
    let plugin_id = "com.duskaudio.duskverb2";
    let instance = catalog.create_instance(plugin_id, render, None).unwrap();
    let definition = probe_clap_plugin_registration(
        &helper,
        &binary,
        plugin_id,
        render,
        instance.opaque_state.as_ref().map(AsRef::as_ref),
    )
    .unwrap();
    let AudioProcessorTail::Finite(tail_samples) = definition.execution_contract.tail() else {
        panic!("published DuskVerb must start with a finite tail");
    };
    assert!(tail_samples > 0);
    let look_past_tail =
        clip_samples + i64::try_from(tail_samples).unwrap() + i64::from(render.sample_rate);
    let end_frame = look_past_tail / samples_per_frame + 2;
    let parameter =
        |name| definition.parameters.iter().find(|parameter| parameter.name == name).unwrap();
    let freeze = parameter("Freeze");
    let hall = parameter("Algorithm").parameter_id().unwrap();
    let jobs = [false, true].map(|hold| {
        let mut authored = instance.clone();
        authored
            .set_parameter_automation(ExactAutomationCurve::new(hall.clone(), 10.0).unwrap())
            .unwrap();
        let mut automation =
            ExactAutomationCurve::new(freeze.parameter_id().unwrap(), freeze.min_value).unwrap();
        for (sample, value) in [
            (0, freeze.min_value),
            (clip_samples / 2, freeze.max_value),
            (
                3 * clip_samples / 4,
                if hold {
                    freeze.max_value
                } else {
                    freeze.min_value
                },
            ),
        ] {
            let at = TimelineTime::new(sample, i64::from(render.sample_rate)).unwrap();
            let mut key = ExactAutomationKeyframe::linear(at, value);
            key.interpolation_to_next = AutomationSegmentInterpolation::Hold;
            automation.set_keyframe(key).unwrap();
        }
        authored.set_parameter_automation(automation).unwrap();
        (end_frame, authored)
    });
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("impulse.wav");
    write_source_with_samples(&source, render.sample_rate, 1, |sample| {
        if sample == 0 {
            [0.5, 0.5]
        } else {
            [0.0; 2]
        }
    });
    let clips = clip_tail_pcm24_publications(
        directory.path(),
        catalog,
        render,
        &source,
        clip_video_frames,
        jobs,
    );
    for (hold, (_, pcm)) in [false, true].into_iter().zip(clips) {
        let peak = |samples: std::ops::Range<i64>| {
            pcm[samples.start as usize * 8..samples.end as usize * 8]
                .chunks_exact(4)
                .map(|bytes| {
                    let sample = f32::from_le_bytes(bytes.try_into().unwrap());
                    assert!(sample.is_finite());
                    sample.abs()
                })
                .fold(0.0_f32, f32::max)
        };
        let early = peak(clip_samples..clip_samples + i64::from(render.sample_rate) / 4);
        let late = peak(look_past_tail..end_frame * samples_per_frame);
        assert!(early > 1e-6, "expected exported wet PCM for Freeze={hold}");
        if hold {
            assert!(
                late > 1e-6,
                "export lost the frozen tail before its authored end"
            );
        } else {
            assert_eq!(
                late, 0.0,
                "export did not restore the finite tail after unfreeze"
            );
        }
    }
}

fn clip_tail_pcm24_publications(
    directory: &Path,
    catalog: Arc<DiscoveredClapAudioProcessorSpecResolver>,
    render: AudioRenderContract,
    source: &Path,
    clip_video_frames: i64,
    jobs: impl IntoIterator<Item = (i64, AudioProcessorInstance)>,
) -> Vec<(i64, Vec<u8>)> {
    let fps = Rational::FPS_24;
    let frames_per_video_frame =
        usize::try_from(i64::from(render.sample_rate) * fps.den / fps.num).unwrap();
    let queue = RenderQueue::new_with_audio_processor_resolver(Arc::new(
        IsolatedAudioProcessorResolver::new(catalog),
    ));
    let mut publications = Vec::new();
    for (index, (end_frame, instance)) in jobs.into_iter().enumerate() {
        let output = directory.join(format!("work-area-{index}-{end_frame}.wavstems"));
        let mut config = dummy_config(output.to_str().unwrap());
        config.preset = crate::preset::ExportPreset::audio_stems_pcm24();
        config.timeline.range =
            TimelineExportRange::WorkArea { start_frame: 0, end_frame_exclusive: end_frame };
        let sequence = &mut config.timeline.sequence;
        sequence.settings.frame_rate = fps;
        sequence.settings.audio_sample_rate = render.sample_rate;
        sequence.settings.audio_channel_layout = render.channel_layout;
        let asset = AssetId::new();
        let component = AudioSourceComponentId::primary();
        let duration = TimelineTime::new(clip_video_frames * fps.den, fps.num).unwrap();
        sequence
            .add_media_audio_clip(
                sequence.audio_tracks[0].id,
                Clip::new(asset, TimelineTime::ZERO, duration).unwrap(),
                component,
            )
            .unwrap();
        let program = &mut sequence.audio_program;
        program.processing_scopes[0].processors.processors.push(instance);
        let output_id = program.outputs[0].id;
        let mut dependency = test_media_dependency(
            source.to_path_buf(),
            None,
            AssetMediaInterpretation::default(),
            None,
        );
        dependency.audio_components.insert(
            component,
            mondrian_media::AudioSourceSelection::new(
                0,
                mondrian_media::info::ChannelLayout::Stereo,
                MediaFileFingerprint::capture(source),
            ),
        );
        config.timeline.media.insert(asset, dependency);
        let id = queue.enqueue(RenderJob::new(config)).unwrap();
        publications.push((
            id,
            end_frame,
            output.join(crate::audio_stems::stem_file_name(0, output_id)),
        ));
    }
    let terminal = wait_until(30_000, || {
        let jobs = queue.list_jobs();
        publications
            .iter()
            .all(|(id, _, _)| jobs.iter().any(|job| job.id == *id && job.status.is_terminal()))
    });
    let closed = queue.shutdown_and_wait(Duration::from_secs(2));
    assert!(closed.all_resources_released(), "{closed:?}");
    assert!(closed.audio_native_children.children_registered >= publications.len() as _);
    assert_eq!(
        closed.audio_source_owners_started,
        closed.audio_source_owners_closed
    );
    assert!(
        terminal,
        "dynamic tail export jobs did not settle within their deadline"
    );
    let jobs = queue.list_jobs();
    publications
        .into_iter()
        .map(|(id, end_frame, path)| {
            let job = jobs.iter().find(|job| job.id == id).unwrap();
            assert!(matches!(job.status, JobStatus::Completed), "{job:?}");
            let pcm = decode_output_pcm(&path);
            assert_eq!(pcm.len(), end_frame as usize * frames_per_video_frame * 8);
            (end_frame, pcm)
        })
        .collect()
}

#[test]
#[ignore = "current Product, corrected owned VST3 sidechain fixture, FFmpeg with libx264/PCM24"]
fn production_queue_vst3_transport_reaches_main_and_stem_artifacts() {
    qualify(false, false);
}

#[test]
#[ignore = "current Product, owned CLAP meter fixture, FFmpeg with libx264/PCM24"]
fn production_queue_clap_meter_reaches_main_and_stem_artifacts() {
    qualify(true, true);
}

#[test]
#[ignore = "current Product, owned VST3 meter fixture, FFmpeg with libx264/PCM24"]
fn production_queue_vst3_meter_reaches_main_and_stem_artifacts() {
    qualify(false, true);
}

#[test]
#[ignore = "current Product, owned CLAP tempo-event fixture and FFmpeg PCM24"]
fn production_queue_clap_step_tempo_reaches_main_and_stem_artifacts() {
    qualify_music(true, ExportMusic::Steps);
}

#[test]
#[ignore = "current Product, owned VST3 tempo-chunk fixture and FFmpeg PCM24"]
fn production_queue_vst3_step_tempo_reaches_main_and_stem_artifacts() {
    qualify_music(false, ExportMusic::Steps);
}

#[test]
#[ignore = "current Product, owned CLAP meter-step fixture and FFmpeg PCM24"]
fn production_queue_clap_step_meter_reaches_main_and_stem_artifacts() {
    qualify_music(true, ExportMusic::StepsWithMeter);
}

#[test]
#[ignore = "current Product, owned VST3 meter-step fixture and FFmpeg PCM24"]
fn production_queue_vst3_step_meter_reaches_main_and_stem_artifacts() {
    qualify_music(false, ExportMusic::StepsWithMeter);
}

#[test]
#[ignore = "current Product, owned VST3 multi-output note oracle, FFmpeg PCM24"]
fn production_queue_vst3_aux_outputs_reach_named_stems() {
    assert_vst3_note_stems(false, None);
}

#[test]
#[ignore = "current Product, owned VST3 note oracle, FFmpeg PCM24"]
fn production_queue_vst3_meter_edges_preserve_delayed_note_stems() {
    assert_vst3_note_stems(true, None);
}

#[test]
#[ignore = "current Product, owned VST3 note oracle, FFmpeg PCM24"]
fn production_queue_vst3_trimmed_nested_notes_preserve_delayed_stems() {
    assert_vst3_note_stems(true, Some((661, STEM_NOTE_ON + 5)));
}

fn assert_vst3_note_stems(changing_meter: bool, placement: Option<(usize, usize)>) {
    let catalog = Arc::new(
        DiscoveredVst3AudioProcessorSpecResolver::discover(
            native_stem_material("MONDRIAN_VST3_TEST_HELPER"),
            [native_stem_material("MONDRIAN_VST3_NOTE_ORACLE_PLUGIN")],
        )
        .unwrap(),
    );
    // MNE7: zero inputs, one mono Main and two mono Aux outputs, native delay 3.
    let mut component = b"MNE7".to_vec();
    for word in [7_u32, 0, 3 | (1 << 8), 0] {
        component.extend_from_slice(&word.to_le_bytes());
    }
    let mut state = b"VST3HOST_STATE\0\0".to_vec();
    for word in [1_u32, 20, 20] {
        state.extend_from_slice(&word.to_le_bytes());
    }
    state.extend_from_slice(&component);
    state.extend_from_slice(&component);
    let render = native_stem_render(AudioChannelLayout::Mono);
    let instance = catalog
        .create_instance("6E4F05A12D8B4C639F017B42A4C2E611", render, Some(state))
        .unwrap();
    let timeline = if changing_meter {
        note_meter_timeline(render.sample_rate, STEM_NOTE_ON, STEM_NOTE_OFF)
    } else {
        constant_note_timeline(TimelineTime::new(1, 2).unwrap())
    };
    let pcm = render_native_note_graph_stems_with_placement(
        instance,
        None,
        Arc::new(IsolatedAudioProcessorResolver::new(catalog)),
        render,
        "vst3.note-input.0",
        &[(STEM_NOTE_ON..STEM_NOTE_OFF, 60, 0.5)],
        timeline,
        STEM_END_FRAME,
        [
            ("Instrument Main", AudioProcessorOutputPort::Main),
            (
                "Instrument Aux A",
                AudioProcessorOutputPort::Auxiliary { bus_key: "vst3.audio-output.1".into() },
            ),
            (
                "Instrument Aux B",
                AudioProcessorOutputPort::Auxiliary { bus_key: "vst3.audio-output.2".into() },
            ),
        ],
        placement,
    );
    let sounding = placement.map_or(STEM_NOTE_ON..STEM_NOTE_OFF, |(start, trim)| {
        start..start + STEM_NOTE_OFF - trim
    });
    for (index, (samples, peak)) in pcm.into_iter().zip([0.25, -0.125, 0.0625]).enumerate() {
        for (frame, sample) in samples.into_iter().enumerate() {
            // The public position includes compensation for the native delay.
            let expected = if sounding.contains(&frame) { peak } else { 0.0 };
            assert_eq!(sample, expected, "stem {index}, frame {frame}");
        }
    }
}

#[test]
#[ignore = "current Product, owned CLAP NoteGate and FFmpeg PCM24"]
fn production_queue_clap_note_restart_preserves_complete_stem_pcm() {
    verify_clap_note_restart_stem("org.mondrian.fixture.note-gate.retained-restart", 1.0, 0.5);
}

#[test]
#[ignore = "current Product, owned CLAP NoteGate and FFmpeg PCM24"]
fn production_queue_clap_note_reorder_preserves_complete_stem_pcm() {
    verify_clap_note_restart_stem(
        "org.mondrian.fixture.note-gate.reorders-note-inputs",
        2.0,
        0.5,
    );
}

#[test]
#[ignore = "current Product, owned CLAP NoteGate and FFmpeg PCM24"]
fn production_queue_clap_combined_note_and_audio_repack_preserves_complete_stem_pcm() {
    verify_clap_note_restart_stem(
        "org.mondrian.fixture.note-gate.repacks-note-and-audio",
        2.0,
        0.5,
    );
}

#[test]
#[ignore = "current Product, owned CLAP NoteGate and FFmpeg PCM24"]
fn production_queue_clap_ignores_unadmitted_input_insert_in_existing_note_stem() {
    verify_clap_note_restart_stem("org.mondrian.fixture.note-gate.inserts-mpe-input", 2.0, 0.5);
}

#[test]
#[ignore = "current Product, owned CLAP NoteGate and FFmpeg PCM24"]
fn production_queue_clap_installs_added_note_port_preserving_complete_stem_pcm() {
    verify_clap_note_restart_stem(
        "org.mondrian.fixture.note-gate.inserts-clap-note-input",
        2.0,
        0.5,
    );
}

#[test]
#[ignore = "current Product, owned CLAP NoteGate and FFmpeg PCM24"]
fn production_queue_clap_installs_added_note_and_pcm_ports_preserving_stem() {
    verify_clap_note_restart_stem(
        "org.mondrian.fixture.note-gate.inserts-note-and-audio",
        2.0,
        0.5,
    );
}

#[test]
#[ignore = "current Product, owned CLAP NoteGate and FFmpeg PCM24"]
fn production_queue_clap_resizes_note_end_capacity_preserving_both_fixed_stems() {
    // Full-scale velocity is exact in both the native and MIDI 1 dialects.
    for plugin_id in [
        "org.mondrian.fixture.note-gate.shrinks-note-ends",
        "org.mondrian.fixture.note-gate.grows-note-ends",
    ] {
        verify_clap_note_restart_stem(plugin_id, 1.0, 1.0);
    }
}

#[test]
#[ignore = "current Product, owned CLAP NoteGate and FFmpeg PCM24"]
fn production_queue_clap_retains_dirty_restart_state_in_frozen_export() {
    let mut state = b"MNR2".to_vec();
    state.extend_from_slice(&1.0_f64.to_le_bytes());
    state.extend_from_slice(&0_u32.to_le_bytes());
    state.extend_from_slice(&0_u32.to_le_bytes());
    state.push(2); // The owned fixture reports StateDirty during deactivation.
    verify_clap_note_restart_stem_from_state(
        "org.mondrian.fixture.note-gate.grows-note-ends",
        1.0,
        1.0,
        Some(state),
    );
}

#[test]
#[ignore = "current Product, owned CLAP NoteGate and FFmpeg PCM24"]
fn production_queue_clap_midi1_to_midi2_restart_preserves_complete_stem_pcm() {
    verify_clap_note_restart_stem(
        "org.mondrian.fixture.note-gate.switches-midi1-to-midi2",
        1.0,
        1.0,
    );
}

fn verify_clap_note_restart_stem(plugin_id: &str, resumed_port_weight: f32, velocity: f64) {
    verify_clap_note_restart_stem_from_state(plugin_id, resumed_port_weight, velocity, None);
}

fn verify_clap_note_restart_stem_from_state(
    plugin_id: &str,
    resumed_port_weight: f32,
    velocity: f64,
    state: Option<Vec<u8>>,
) {
    let helper = native_stem_material("MONDRIAN_CLAP_TEST_HELPER");
    let library = native_stem_material("MONDRIAN_CLAP_NOTE_RESTART_PLUGIN");
    let catalog = Arc::new(
        DiscoveredClapAudioProcessorSpecResolver::discover(helper.clone(), [library.clone()])
            .unwrap(),
    );
    let render = native_stem_render(AudioChannelLayout::Mono);
    let instance = catalog.create_instance(plugin_id, render, state).unwrap();
    let offer = probe_clap_note_processing_offer(
        &helper,
        &library,
        plugin_id,
        render,
        instance.opaque_state.as_deref().map(Vec::as_slice),
    )
    .unwrap();
    let note_port = &offer.notes.contract.ports.first().unwrap().port_key;
    let chunk = export_audio_chunk_frames(render.sample_rate);
    // NoteGate requests restart after publishing its second native block.
    let resume = chunk * 2;
    let resolver = Arc::new(IsolatedAudioProcessorResolver::new(catalog));
    let export_end = native_note_stem_frames(render.sample_rate, STEM_END_FRAME);
    for note_end in [resume + chunk / 4, chunk, export_end] {
        let note = chunk / 4..note_end;
        let main = ("Instrument Main", AudioProcessorOutputPort::Main);
        let (pcm, aux) = if let Some(bus) = offer.auxiliary_outputs().buses.first() {
            let [main_pcm, aux_pcm] = render_native_note_stems(
                instance.clone(),
                resolver.clone(),
                render,
                note_port,
                (note.clone(), velocity),
                STEM_END_FRAME,
                [
                    main,
                    (
                        "Instrument Aux",
                        AudioProcessorOutputPort::Auxiliary { bus_key: bus.bus_key.clone() },
                    ),
                ],
            );
            (main_pcm, Some(aux_pcm))
        } else {
            let [main_pcm] = render_native_note_stems(
                instance.clone(),
                resolver.clone(),
                render,
                note_port,
                (note.clone(), velocity),
                STEM_END_FRAME,
                [main],
            );
            (main_pcm, None)
        };
        // An Off at a block boundary belongs to the next block. At the
        // exclusive work-area end there is no next block and no published tail.
        let held = (1.0 + velocity as f32) / 32.0;
        let resumed = held * 0.5 * resumed_port_weight;
        let release = if note.end < resume { held } else { resumed };
        for (frame, sample) in pcm.into_iter().enumerate() {
            let expected = if note.contains(&frame) {
                if frame < resume {
                    held
                } else {
                    resumed
                }
            } else if (note.end..note.end + 4).contains(&frame) {
                release * [1.0, 0.75, 0.5, 0.25][frame - note.end]
            } else {
                0.0
            };
            assert_eq!(
                sample, expected,
                "Off at {note_end}, exported frame {frame}"
            );
            if let Some(aux) = &aux {
                assert_eq!(
                    aux[frame],
                    expected * -0.5,
                    "aux Off at {note_end}, exported frame {frame}"
                );
            }
        }
    }
}

#[test]
#[ignore = "current Product, owned MIDI 2 NoteGate and FFmpeg PCM24"]
fn production_queue_clap_midi2_zero_velocity_note_reaches_pcm24() {
    const ID: &str = "org.mondrian.fixture.note-gate.midi2-input";
    let catalog = Arc::new(
        DiscoveredClapAudioProcessorSpecResolver::discover(
            native_stem_material("MONDRIAN_CLAP_TEST_HELPER"),
            [native_stem_material("MONDRIAN_CLAP_NOTE_RESTART_PLUGIN")],
        )
        .unwrap(),
    );
    let render = native_stem_render(AudioChannelLayout::Mono);
    let mut state = b"MNG1".to_vec();
    state.extend_from_slice(&0.5_f64.to_le_bytes());
    state.extend_from_slice(&0_u32.to_le_bytes());
    let instance = catalog.create_instance(ID, render, Some(state)).unwrap();
    let [pcm] = render_native_note_stems(
        instance,
        Arc::new(IsolatedAudioProcessorResolver::new(catalog)),
        render,
        &format!("clap.note-input.{}", 0x8000_0017_u32),
        (2..9, 0.0),
        1,
        [("MIDI 2 Mono", AudioProcessorOutputPort::Main)],
    );
    assert_eq!(&pcm[..2], &[0.0; 2]);
    assert_eq!(&pcm[2..9], &[1.0 / 32.0; 7]);
    assert_eq!(
        &pcm[9..13],
        &[1.0 / 32.0, 3.0 / 128.0, 1.0 / 64.0, 1.0 / 128.0]
    );
    assert!(pcm[13..].iter().all(|sample| *sample == 0.0));
}

#[test]
#[ignore = "current Product, unmodified Clack PolySynth and FFmpeg PCM24"]
fn production_queue_clap_meter_notes_and_volume_reach_pcm24() {
    verify_clap_meter_note_export(None);
}

#[test]
#[ignore = "current Product, unmodified Clack PolySynth and FFmpeg PCM24"]
fn production_queue_clap_trimmed_nested_notes_reach_pcm24() {
    verify_clap_meter_note_export(Some((301, 146)));
}

fn verify_clap_meter_note_export(placement: Option<(usize, usize)>) {
    const ID: &str = "org.rust-audio.clack.polysynth";
    let helper = native_stem_material("MONDRIAN_CLAP_TEST_HELPER");
    let plugin = native_stem_material("MONDRIAN_CLAP_POLYSYNTH");
    let catalog = Arc::new(
        DiscoveredClapAudioProcessorSpecResolver::discover(helper.clone(), [plugin.clone()])
            .unwrap(),
    );
    let render = native_stem_render(AudioChannelLayout::Mono);
    let mut instance = catalog.create_instance(ID, render, None).unwrap();
    let offer = probe_clap_note_processing_offer(
        &helper,
        &plugin,
        ID,
        render,
        instance.opaque_state.as_deref().map(Vec::as_slice),
    )
    .unwrap();
    let [port] = offer.notes.contract.ports.as_slice() else {
        panic!("PolySynth has one native Note input");
    };
    let (on, unmute, off) = (143, 151, 347);
    let rate = i64::from(render.sample_rate);
    let mut volume =
        ExactAutomationCurve::new(ParameterId::new_static("clap.param.1"), 0.5).unwrap();
    for (sample, gain) in [(on, 0.0), (unmute, 0.5), (off, 1.0)] {
        let mut key =
            ExactAutomationKeyframe::linear(TimelineTime::new(sample as i64, rate).unwrap(), gain);
        key.interpolation_to_next = AutomationSegmentInterpolation::Hold;
        volume.set_keyframe(key).unwrap();
    }
    instance.set_parameter_automation(volume).unwrap();
    let resolver = Arc::new(IsolatedAudioProcessorResolver::new(catalog));
    let render_timeline = |timeline| {
        let [samples] = render_native_note_graph_stems_with_placement(
            instance.clone(),
            None,
            resolver.clone(),
            render,
            &port.port_key,
            &[(on..off, 60, 0.75)],
            timeline,
            1,
            [("PolySynth", AudioProcessorOutputPort::Main)],
            placement,
        );
        samples
    };
    let reference = render_timeline(constant_note_timeline(TimelineTime::new(1, 2).unwrap()));
    let with_meter = render_timeline(note_meter_timeline(render.sample_rate, on, off));
    let (unmute, off) = placement.map_or((unmute, off), |(position, trim)| {
        (position + unmute - trim, position + off - trim)
    });
    assert!(with_meter[..unmute].iter().all(|sample| *sample == 0.0));
    assert_ne!(with_meter[unmute], 0.0);
    assert_ne!(with_meter[off - 1], 0.0);
    assert!(with_meter[off..].iter().all(|sample| *sample == 0.0));
    for (sample, (&actual, expected)) in with_meter.iter().zip(reference).enumerate() {
        assert_eq!(actual, expected, "decoded PCM24 at sample {sample}");
    }
}

#[test]
#[ignore = "current Product, published DISTRHO Nekobi CLAP and FFmpeg PCM24"]
fn production_queue_nekobi_midi1_note_off_reaches_pcm24_stem() {
    const ID: &str = "studio.kx.distrho.Nekobi";
    let helper = native_stem_material("MONDRIAN_CLAP_TEST_HELPER");
    let library = native_stem_material("MONDRIAN_NEKOBI_CLAP");
    let catalog = Arc::new(
        DiscoveredClapAudioProcessorSpecResolver::discover(helper.clone(), [library.clone()])
            .unwrap(),
    );
    let render = native_stem_render(AudioChannelLayout::Mono);
    let instance = catalog.create_instance(ID, render, None).unwrap();
    let offer = probe_clap_note_processing_offer(
        &helper,
        &library,
        ID,
        render,
        instance.opaque_state.as_deref().map(Vec::as_slice),
    )
    .unwrap();
    assert_eq!(
        offer.notes.contract.ports[0].completion,
        mondrian_audio::AudioNoteCompletionPolicy::SuccessfulKeyOffBlock
    );
    let [port] = offer.notes.contract.ports.as_slice() else {
        panic!("published Nekobi has one MIDI 1 input");
    };
    let resolver = Arc::new(IsolatedAudioProcessorResolver::new(catalog));
    let second = STEM_FPS.num / STEM_FPS.den;
    let end_frame = 3 * second;
    let off = native_note_stem_frames(render.sample_rate, second);
    let end = native_note_stem_frames(render.sample_rate, end_frame);
    let on = export_audio_chunk_frames(render.sample_rate) / 4;
    let render_note = |note_end| {
        let [pcm] = render_native_note_stems(
            instance.clone(),
            resolver.clone(),
            render,
            &port.port_key,
            (on..note_end, 0.5),
            end_frame,
            [("Nekobi Mono", AudioProcessorOutputPort::Main)],
        );
        pcm
    };
    let released = render_note(off);
    let held = render_note(end);
    let power = |pcm: &[f32]| {
        pcm.iter().map(|&sample| f64::from(sample).powi(2)).sum::<f64>() / pcm.len() as f64
    };
    for pcm in [&released, &held] {
        assert_eq!(power(&pcm[..on]), 0.0);
        assert!(power(&pcm[off / 2..off]) > 1e-8);
    }
    let late = 2 * off..end;
    let released_power = power(&released[late.clone()]);
    let held_power = power(&held[late]);
    assert!(
        held_power > 1e-8 && released_power < held_power * 1e-4,
        "released {released_power:e}, held {held_power:e}"
    );
}

#[test]
#[ignore = "current Product, published TC Drums 0.6.2 CLAP and FFmpeg PCM24"]
fn production_queue_tc_drums_routes_kick_to_main_or_named_stem() {
    const ID: &str = "com.trancecontrol.drums";
    // Independent SDK control for the released plugin and MIDI key 36.
    const KICK: &str = "clap.audio-output.2147483649";
    let helper = native_stem_material("MONDRIAN_CLAP_TEST_HELPER");
    let library = native_stem_material("MONDRIAN_TC_DRUMS_CLAP");
    let catalog = Arc::new(
        DiscoveredClapAudioProcessorSpecResolver::discover(helper.clone(), [library.clone()])
            .unwrap(),
    );
    let render = native_stem_render(AudioChannelLayout::Stereo);
    let instance = catalog.create_instance(ID, render, None).unwrap();
    let offer = probe_clap_note_processing_offer(
        &helper,
        &library,
        ID,
        render,
        instance.opaque_state.as_deref().map(Vec::as_slice),
    )
    .unwrap();
    let [notes] = offer.notes.contract.ports.as_slice() else {
        panic!("expected one native Note input");
    };
    let auxiliary = offer.auxiliary_outputs();
    assert_eq!(auxiliary.buses.len(), 13);
    let kick = auxiliary.buses.iter().find(|bus| bus.bus_key == KICK).unwrap();
    assert_eq!(kick.channel_layout, AudioChannelLayout::Stereo);
    let other = auxiliary.buses.iter().find(|bus| bus.bus_key != KICK).unwrap();
    let (parameter_id, _) = instance
        .parameters
        .iter()
        .find(|(_, parameter)| parameter.ui.display_name.as_deref() == Some("Outputs"))
        .expect("published plugin routing parameter");
    let resolver = Arc::new(IsolatedAudioProcessorResolver::new(catalog));
    let note_on = STEM_NOTE_ON + 1;
    let run = |curve, score: &[(std::ops::Range<usize>, u8, f64)], end_frame| {
        let mut instance = instance.clone();
        instance.set_parameter_automation(curve).unwrap();
        render_native_note_graph_stems(
            instance,
            None,
            resolver.clone(),
            render,
            &notes.port_key,
            score,
            constant_note_timeline(TimelineTime::new(1, 2).unwrap()),
            end_frame,
            [
                ("TC Drums Main", AudioProcessorOutputPort::Main),
                (
                    "TC Drums Kick",
                    AudioProcessorOutputPort::Auxiliary { bus_key: kick.bus_key.clone() },
                ),
                (
                    "TC Drums Other",
                    AudioProcessorOutputPort::Auxiliary { bus_key: other.bus_key.clone() },
                ),
            ],
        )
    };
    let curve = |mode| ExactAutomationCurve::new(parameter_id.clone(), mode).unwrap();
    let single_note = [(note_on..STEM_NOTE_OFF, 36, 1.0)];
    let [main, unused_kick, unused_other] = run(curve(0.0), &single_note, STEM_END_FRAME);
    let [unused_main, separate, separate_other] = run(curve(1.0), &single_note, STEM_END_FRAME);
    for silent in [unused_kick, unused_other, unused_main, separate_other] {
        assert!(
            silent.iter().all(|&sample| sample == 0.0),
            "unexpected signal in unused stem"
        );
    }
    let note_on_sample = note_on * render.channel_count();
    assert!(main[..note_on_sample].iter().all(|&sample| sample == 0.0));
    assert!(main[note_on_sample..].iter().any(|&sample| sample.abs() > 1e-3));
    if let Some(index) = main.iter().zip(&separate).position(|(mixed, kick)| mixed != kick) {
        panic!(
            "routing changed kick PCM24 at sample {index}: {} vs {}",
            main[index], separate[index]
        );
    }

    // This release applies Outputs to a whole process block. Put the
    // transition on a queue block boundary between two authored kicks.
    let switch = 5 * export_audio_chunk_frames(render.sample_rate);
    let mut automation = curve(0.0);
    let switch_time = TimelineTime::new(switch as i64, i64::from(render.sample_rate)).unwrap();
    for (time, value) in [(TimelineTime::ZERO, 0.0), (switch_time, 1.0)] {
        let mut key = ExactAutomationKeyframe::linear(time, value);
        key.interpolation_to_next = AutomationSegmentInterpolation::Hold;
        automation.set_keyframe(key).unwrap();
    }
    let [mixed, kick, other] = run(
        automation,
        &[
            single_note[0].clone(),
            (switch + note_on..switch + STEM_NOTE_OFF, 36, 1.0),
        ],
        3 * STEM_END_FRAME,
    );
    let second_note = (switch + note_on) * render.channel_count();
    assert_eq!(&mixed[..main.len()], main.as_slice());
    let first_kick_sample = kick
        .iter()
        .position(|&sample| sample != 0.0)
        .expect("nonzero Kick stem after switching outputs");
    assert!(
        first_kick_sample >= switch * render.channel_count(),
        "Kick first sounded at frame {}, before Outputs switches at frame {switch}, sample {}",
        first_kick_sample / render.channel_count(),
        kick[first_kick_sample],
    );
    assert!(mixed[second_note..].iter().all(|&sample| sample == 0.0));
    assert!(kick[second_note..].iter().any(|&sample| sample.abs() > 1e-3));
    assert!(other.iter().all(|&sample| sample == 0.0));
}

#[test]
#[ignore = "current Product, Surge XT 1.3.4 CLAP and FFmpeg PCM24"]
fn production_queue_surge_clap_scene_outputs_reach_named_stems() {
    const SURGE_ID: &str = "org.surge-synth-team.surge-xt";
    let helper = native_stem_material("MONDRIAN_CLAP_TEST_HELPER");
    let library = native_stem_material("MONDRIAN_SURGE_XT_CLAP_DLL");
    let catalog = Arc::new(
        DiscoveredClapAudioProcessorSpecResolver::discover(helper.clone(), [library.clone()])
            .unwrap(),
    );
    let descriptor = catalog.descriptors().into_iter().find(|p| p.plugin_id == SURGE_ID).unwrap();
    assert!(descriptor
        .version
        .as_deref()
        .is_some_and(|version| version.starts_with("1.3.4")));
    let render = native_stem_render(AudioChannelLayout::Stereo);
    let instance = catalog.create_instance(SURGE_ID, render, None).unwrap();
    let offer = probe_clap_note_processing_offer(
        &helper,
        &library,
        SURGE_ID,
        render,
        instance.opaque_state.as_deref().map(Vec::as_slice),
    )
    .unwrap();
    let note_port = &offer.notes.contract.ports.first().unwrap().port_key;
    let auxiliary = offer.auxiliary_outputs();
    let [scene_a, scene_b] = &auxiliary.buses[..] else {
        panic!("expected two native Scene outputs");
    };
    assert_eq!(scene_a.channel_layout, AudioChannelLayout::Stereo);
    assert_eq!(scene_b.channel_layout, AudioChannelLayout::Stereo);
    assert_surge_scene_stems(
        instance,
        Arc::new(IsolatedAudioProcessorResolver::new(catalog)),
        render,
        note_port,
        [&scene_a.bus_key, &scene_b.bus_key],
    );
}

#[test]
#[ignore = "current Product, Surge XT 1.3.4 VST3 and FFmpeg PCM24"]
fn production_queue_surge_vst3_scene_outputs_reach_named_stems() {
    let helper = native_stem_material("MONDRIAN_VST3_TEST_HELPER");
    let library = native_stem_material("MONDRIAN_SURGE_XT_VST3_DLL");
    let catalog = Arc::new(
        DiscoveredVst3AudioProcessorSpecResolver::discover(helper.clone(), [library.clone()])
            .unwrap(),
    );
    let descriptor = catalog.descriptors().into_iter().find(|p| p.name == "Surge XT").unwrap();
    assert_eq!(descriptor.version.as_deref(), Some("1.3.4"));
    let render = native_stem_render(AudioChannelLayout::Stereo);
    let instance = catalog.create_instance(&descriptor.class_id, render, None).unwrap();
    let registration = probe_vst3_plugin_registration(
        &helper,
        &library,
        &descriptor.class_id,
        render,
        instance.opaque_state.as_deref().map(Vec::as_slice),
    )
    .unwrap();
    assert_eq!(
        (
            registration.audio_output_count(),
            registration.main_audio_output_count
        ),
        (3, 3)
    );
    let [notes] = registration.event_bus_contract.inputs.as_slice() else {
        panic!("expected one native VST3 Note input");
    };
    assert_eq!(notes.native_index, 0);
    assert!(notes.host_active);
    assert_surge_scene_stems(
        instance,
        Arc::new(IsolatedAudioProcessorResolver::new(catalog)),
        render,
        "vst3.note-input.0",
        ["vst3.audio-output.1", "vst3.audio-output.2"],
    );
}

#[test]
#[ignore = "current Product, Stochas 1.4.0, SDK 3.8.0 mda DX10 and FFmpeg PCM24"]
fn production_queue_routed_stochas_note_drives_dx10_stem() {
    verify_stochas_note_stem(None);
}

#[test]
#[ignore = "current Product, Stochas 1.4.0, SDK 3.8.0 mda DX10 and FFmpeg PCM24"]
fn production_queue_nested_stochas_notes_drive_dx10_stem() {
    verify_stochas_note_stem(Some((0, 0)));
}

fn verify_stochas_note_stem(placement: Option<(usize, usize)>) {
    let helper = native_stem_material("MONDRIAN_VST3_TEST_HELPER");
    let stochas = native_stem_material("MONDRIAN_STOCHAS_VST3_BINARY");
    let mda = native_stem_material("MONDRIAN_MDA_VST3_PLUGIN");
    let catalog = Arc::new(
        DiscoveredVst3AudioProcessorSpecResolver::discover(helper, [stochas, mda]).unwrap(),
    );
    let descriptors = catalog.descriptors();
    let source = descriptors.iter().find(|descriptor| descriptor.name == "Stochas").unwrap();
    let target = descriptors.iter().find(|descriptor| descriptor.name == "mda DX10").unwrap();
    assert_eq!(source.version.as_deref(), Some("1.4.0"));
    assert_eq!(target.version.as_deref(), Some("3.8.0.0"));
    let render = native_stem_render(AudioChannelLayout::Stereo);
    let mut generator = catalog.create_instance(&source.class_id, render, None).unwrap();
    let mut instrument = catalog.create_instance(&target.class_id, render, None).unwrap();
    // This qualification uses plugin-owned state with no saved parameter references.
    generator.parameters.clear();
    instrument.parameters.clear();
    let config = generator.opaque_state.as_mut().unwrap();
    let field = br#"midipass val="1""#;
    let position = config.windows(field.len()).position(|value| value == field).unwrap();
    config[position + field.len() - 2] = b'3';

    let resolver: Arc<dyn AudioProcessorResolver> =
        Arc::new(IsolatedAudioProcessorResolver::new(catalog));
    let onset = 65;
    let off = render.max_block_frames + 126;
    let end_frame = STEM_END_FRAME;
    assert!(off < native_note_stem_frames(render.sample_rate, end_frame));
    let run = |producer: Option<AudioProcessorInstance>, placement| {
        let [pcm] = render_native_note_graph_stems_with_placement(
            instrument.clone(),
            producer.map(|instance| StemNoteProducer {
                instance,
                output_port: "vst3.note-output.0",
                input_port: Some("vst3.note-input.0"),
            }),
            Arc::clone(&resolver),
            render,
            "vst3.note-input.0",
            &[(onset..off, 60, 1.0)],
            constant_note_timeline(TimelineTime::new(1, 2).unwrap()),
            end_frame,
            [("Instrument", AudioProcessorOutputPort::Main)],
            placement,
        );
        pcm
    };
    let direct = run(None, None);
    let routed = run(Some(generator), placement);
    assert_eq!(direct.len(), routed.len());
    assert_eq!(
        routed
            .chunks_exact(render.channel_count())
            .position(|frame| frame.iter().any(|sample| *sample != 0.0)),
        Some(onset),
    );
    if let Some(index) = direct.iter().zip(&routed).position(|(left, right)| left != right) {
        panic!(
            "routed PCM24 differs at sample {index}: direct={}, routed={}",
            direct[index], routed[index]
        );
    }
}

struct InstalledStemNotes {
    clap: DiscoveredClapAudioProcessorSpecResolver,
    vst3: DiscoveredVst3AudioProcessorSpecResolver,
}

impl IsolatedAudioProcessorSpecResolver for InstalledStemNotes {
    fn native_child_settlement_requirement(
        &self,
    ) -> mondrian_core::NativeChildSettlementRequirement {
        mondrian_core::NativeChildSettlementRequirement::Required
    }

    fn resolve(
        &self,
        request: AudioProcessorPrepareRequest<'_>,
    ) -> Result<IsolatedAudioProcessorWorkerSpec, AudioProcessorHostError> {
        match request.definition() {
            mondrian_timeline::audio::AudioProcessorDefinitionRef::Clap { .. } => {
                self.clap.resolve(request)
            }
            _ => self.vst3.resolve(request),
        }
    }
}

#[test]
#[ignore = "current Product, SeqVerse 1.1.0, SDK 3.8.0 mda DX10 and FFmpeg PCM24"]
fn production_queue_routed_seqverse_note_drives_dx10_stem() {
    verify_seqverse_note_stem(None);
}

#[test]
#[ignore = "current Product, SeqVerse 1.1.0, SDK 3.8.0 mda DX10 and FFmpeg PCM24"]
fn production_queue_nested_seqverse_notes_drive_dx10_stem() {
    verify_seqverse_note_stem(Some((0, 0)));
}

fn verify_seqverse_note_stem(placement: Option<(usize, usize)>) {
    let helper = native_stem_material("MONDRIAN_CLAP_TEST_HELPER");
    let seqverse = native_stem_material("MONDRIAN_SEQVERSE_CLAP");
    let mda = native_stem_material("MONDRIAN_MDA_VST3_PLUGIN");
    let clap =
        DiscoveredClapAudioProcessorSpecResolver::discover(helper.clone(), [seqverse]).unwrap();
    let vst3 = DiscoveredVst3AudioProcessorSpecResolver::discover(helper, [mda]).unwrap();
    let descriptors = clap.descriptors();
    let source = descriptors
        .iter()
        .find(|descriptor| descriptor.plugin_id == "com.henrik.seqverse")
        .unwrap();
    let descriptors = vst3.descriptors();
    let target = descriptors.iter().find(|descriptor| descriptor.name == "mda DX10").unwrap();
    assert_eq!(source.version.as_deref(), Some("1.1.0"));
    assert_eq!(target.version.as_deref(), Some("3.8.0.0"));

    let render = native_stem_render(AudioChannelLayout::Stereo);
    let mut generator = clap.create_instance(&source.plugin_id, render, None).unwrap();
    let mut instrument = vst3.create_instance(&target.class_id, render, None).unwrap();
    generator.parameters.clear();
    instrument.parameters.clear();
    let resolver: Arc<dyn AudioProcessorResolver> = Arc::new(IsolatedAudioProcessorResolver::new(
        Arc::new(InstalledStemNotes { clap, vst3 }),
    ));
    // The independent CLAP reference emits these default notes at a quarter
    // of 24,004 samples. Positive offsets also avoid DX10's 16-sample edge.
    let notes = [
        (0..6001, 60, 100.0 / 127.0),
        (12002..18003, 62, 100.0 / 127.0),
    ];
    let quarter = TimelineTime::new(24_004, i64::from(render.sample_rate)).unwrap();
    let run = |producer, placement| {
        let [pcm] = render_native_note_graph_stems_with_placement(
            instrument.clone(),
            producer,
            Arc::clone(&resolver),
            render,
            "vst3.note-input.0",
            &notes,
            constant_note_timeline(quarter),
            STEM_END_FRAME,
            [("Instrument", AudioProcessorOutputPort::Main)],
            placement,
        );
        pcm
    };
    let direct = run(None, None);
    let routed = run(
        Some(StemNoteProducer {
            instance: generator,
            output_port: "clap.note-output.4",
            input_port: None,
        }),
        placement,
    );
    assert!(direct.iter().any(|sample| *sample != 0.0));
    assert_eq!(routed.len(), direct.len());
    if let Some(index) = direct.iter().zip(&routed).position(|(left, right)| left != right) {
        panic!(
            "SeqVerse PCM24 differs at sample {index}: direct={}, routed={}",
            direct[index], routed[index]
        );
    }
}

#[test]
#[ignore = "current Product, Note Lab 1.0.0, SDK 3.8.0 mda DX10 and FFmpeg PCM24"]
fn production_queue_routed_note_lab_transposes_dx10_stem() {
    let helper = native_stem_material("MONDRIAN_CLAP_TEST_HELPER");
    let note_lab = native_stem_material("MONDRIAN_NOTE_LAB_CLAP");
    let mda = native_stem_material("MONDRIAN_MDA_VST3_PLUGIN");
    let clap =
        DiscoveredClapAudioProcessorSpecResolver::discover(helper.clone(), [note_lab]).unwrap();
    let vst3 = DiscoveredVst3AudioProcessorSpecResolver::discover(helper, [mda]).unwrap();
    let descriptors = clap.descriptors();
    let effect = descriptors
        .iter()
        .find(|descriptor| descriptor.plugin_id == "studio.opendaw.note-lab")
        .unwrap();
    let descriptors = vst3.descriptors();
    let target = descriptors.iter().find(|descriptor| descriptor.name == "mda DX10").unwrap();
    assert_eq!(effect.version.as_deref(), Some("1.0.0"));
    assert_eq!(target.version.as_deref(), Some("3.8.0.0"));

    let render = native_stem_render(AudioChannelLayout::Stereo);
    let mut producer = clap.create_instance(&effect.plugin_id, render, None).unwrap();
    let mut instrument = vst3.create_instance(&target.class_id, render, None).unwrap();
    instrument.parameters.clear();
    let transpose = producer
        .parameters
        .iter()
        .find(|(_, parameter)| parameter.ui.display_name.as_deref() == Some("Transpose"))
        .map(|(id, _)| id.clone())
        .expect("Note Lab Transpose parameter");
    producer.parameters.retain(|id, _| *id == transpose);
    producer
        .set_parameter_automation(ExactAutomationCurve::new(transpose, 3.0).unwrap())
        .unwrap();
    let resolver: Arc<dyn AudioProcessorResolver> = Arc::new(IsolatedAudioProcessorResolver::new(
        Arc::new(InstalledStemNotes { clap, vst3 }),
    ));
    // The raw ABI reference emits key 67 at the same sample offsets after
    // a +3 semitone edit on a key 64 input.
    let run = |producer, key| {
        let [pcm] = render_native_note_graph_stems(
            instrument.clone(),
            producer,
            Arc::clone(&resolver),
            render,
            "vst3.note-input.0",
            &[(113..298, key, 0.75)],
            constant_note_timeline(TimelineTime::new(1, 2).unwrap()),
            STEM_END_FRAME,
            [("Instrument", AudioProcessorOutputPort::Main)],
        );
        pcm
    };
    let untransposed = run(None, 64);
    let direct = run(None, 67);
    assert!(direct.iter().any(|sample| *sample != 0.0));
    assert_ne!(
        untransposed, direct,
        "the isolated instrument must distinguish the two keys"
    );

    let routed = run(
        Some(StemNoteProducer {
            instance: producer,
            output_port: "clap.note-output.0",
            input_port: Some("clap.note-input.0"),
        }),
        64,
    );
    assert_eq!(routed.len(), direct.len());
    if let Some(index) = direct.iter().zip(&routed).position(|(left, right)| left != right) {
        panic!(
            "Note Lab PCM24 differs at sample {index}: direct={}, routed={}",
            direct[index], routed[index]
        );
    }
}

#[test]
#[ignore = "requires current native audio worker, owned UMP CLAP, SDK mda DX10 and FFmpeg PCM24"]
fn production_queue_routed_ump_notes_match_direct_dx10_stem() {
    let helper = native_stem_material("MONDRIAN_CLAP_TEST_HELPER");
    let ump = native_stem_material("MONDRIAN_UMP_THRU_CLAP");
    let mda = native_stem_material("MONDRIAN_MDA_VST3_PLUGIN");
    let clap = DiscoveredClapAudioProcessorSpecResolver::discover(helper.clone(), [ump]).unwrap();
    let vst3 = DiscoveredVst3AudioProcessorSpecResolver::discover(helper, [mda]).unwrap();
    let target = vst3
        .descriptors()
        .into_iter()
        .find(|descriptor| descriptor.name == "mda DX10")
        .unwrap();
    assert_eq!(target.version.as_deref(), Some("3.8.0.0"));

    let render = native_stem_render(AudioChannelLayout::Stereo);
    let producer = clap.create_instance("org.mondrian.lab.ump-note-thru", render, None).unwrap();
    let mut instrument = vst3.create_instance(&target.class_id, render, None).unwrap();
    instrument.parameters.clear();
    let resolver: Arc<dyn AudioProcessorResolver> = Arc::new(IsolatedAudioProcessorResolver::new(
        Arc::new(InstalledStemNotes { clap, vst3 }),
    ));
    let run = |producer| {
        let [pcm] = render_native_note_graph_stems(
            instrument.clone(),
            producer,
            Arc::clone(&resolver),
            render,
            "vst3.note-input.0",
            &[
                (113..298, 64, 49151.0 / 65535.0),
                (394..707, 69, 32132.0 / 65535.0),
            ],
            constant_note_timeline(TimelineTime::new(1, 2).unwrap()),
            STEM_END_FRAME,
            [("Instrument", AudioProcessorOutputPort::Main)],
        );
        pcm
    };
    let direct = run(None);
    assert!(direct.iter().any(|sample| *sample != 0.0));
    let routed = run(Some(StemNoteProducer {
        instance: producer,
        output_port: "clap.note-output.0",
        input_port: Some("clap.note-input.0"),
    }));
    assert_eq!(routed.len(), direct.len());
    if let Some(index) = direct.iter().zip(&routed).position(|(left, right)| left != right) {
        panic!(
            "routed UMP PCM24 differs at sample {index}: direct={}, routed={}",
            direct[index], routed[index]
        );
    }
}

fn assert_surge_scene_stems(
    instance: AudioProcessorInstance,
    resolver: Arc<dyn AudioProcessorResolver>,
    render: AudioRenderContract,
    note_port: &str,
    [scene_a, scene_b]: [&str; 2],
) {
    let outputs = [
        ("Stereo Out", AudioProcessorOutputPort::Main),
        (
            "Scene A Out",
            AudioProcessorOutputPort::Auxiliary { bus_key: scene_a.into() },
        ),
        (
            "Scene B Out",
            AudioProcessorOutputPort::Auxiliary { bus_key: scene_b.into() },
        ),
    ];
    for active_scene in 0..=1 {
        let mut instance = instance.clone();
        // Single mode with an explicit scene choice and the same captured state.
        for (name, value) in [
            ("Scene Mode", 0.0),
            ("Active Scene", f64::from(active_scene)),
        ] {
            let (id, _) = instance
                .parameters
                .iter()
                .find(|(_, parameter)| parameter.ui.display_name.as_deref() == Some(name))
                .unwrap_or_else(|| panic!("missing Surge parameter {name}"));
            let curve = ExactAutomationCurve::new(id.clone(), value).unwrap();
            instance.set_parameter_automation(curve).unwrap();
        }
        let pcm = render_native_note_stems(
            instance,
            resolver.clone(),
            render,
            note_port,
            (STEM_NOTE_ON..STEM_NOTE_OFF, 0.5),
            STEM_END_FRAME,
            outputs.clone(),
        );
        // Measure the held interval after attack. The inactive scene is silent.
        // Swapped or duplicated files fail one of the two jobs.
        let energy = |samples: &[f32]| {
            samples[(STEM_NOTE_ON + 2048) * 2..STEM_NOTE_OFF * 2]
                .iter()
                .map(|&sample| f64::from(sample).powi(2))
                .sum::<f64>()
        };
        let energies = pcm.each_ref().map(|samples| energy(samples));
        let active = active_scene as usize + 1;
        assert!(
            energies[0] > 1e-5 && energies[active] > 1e-5,
            "{energies:?}"
        );
        assert!(energies[3 - active] < 1e-10, "{energies:?}");
    }

    // Compare fresh instances restored from the same native state. Surge's
    // oscillator phase can vary, so compare power over windows of stereo PCM.
    assert!(instance.opaque_state.as_ref().is_some_and(|state| !state.is_empty()));
    let cutoff_frame = STEM_FPS.num / STEM_FPS.den;
    let long_end_frame = 3 * cutoff_frame;
    let cutoff = native_note_stem_frames(render.sample_rate, cutoff_frame);
    let long_end = native_note_stem_frames(render.sample_rate, long_end_frame);
    let chunk = export_audio_chunk_frames(render.sample_rate);
    assert!(cutoff.is_multiple_of(chunk));
    let export = |note_end, end_frame| {
        let [main] = render_native_note_stems(
            instance.clone(),
            resolver.clone(),
            render,
            note_port,
            ((chunk / 4)..note_end, 0.5),
            end_frame,
            [("Stereo Out", AudioProcessorOutputPort::Main)],
        );
        main
    };
    let released = export(cutoff, long_end_frame);
    let held = export(long_end, long_end_frame);
    let clipped = export(cutoff, cutoff_frame);
    let power = |pcm: &[f32], range: std::ops::Range<usize>| {
        let stereo = &pcm[range.start * 2..range.end * 2];
        stereo.iter().map(|&sample| f64::from(sample).powi(2)).sum::<f64>() / stereo.len() as f64
    };
    for pcm in [&released, &held, &clipped] {
        assert!(
            power(pcm, cutoff / 2..cutoff) > 1e-8,
            "note must be audible through cutoff"
        );
    }
    let held_late = power(&held, 2 * cutoff..long_end);
    let released_late = power(&released, 2 * cutoff..long_end);
    assert!(
        held_late > 1e-8 && released_late < held_late * 1e-4,
        "block-edge Note Off at {cutoff}: released {released_late:e}, held {held_late:e}"
    );
}

const STEM_RATE: u32 = 48_000;
const STEM_FPS: Rational = Rational::FPS_24;
const STEM_END_FRAME: i64 = 12;

fn native_note_stem_frames(sample_rate: u32, end_frame: i64) -> usize {
    (i64::from(sample_rate) * end_frame * STEM_FPS.den / STEM_FPS.num) as usize
}
const STEM_NOTE_ON: usize = 3072;
const STEM_NOTE_OFF: usize = 15_360;

fn native_stem_material(name: &str) -> PathBuf {
    let path = PathBuf::from(std::env::var_os(name).unwrap_or_else(|| panic!("missing {name}")));
    // Discovery accepts a VST3 bundle directory as well as a native binary.
    // Let the selected format's resolver validate the actual module.
    assert!(
        path.is_absolute() && path.exists(),
        "{name}: {}",
        path.display()
    );
    path
}

fn native_stem_render(channel_layout: AudioChannelLayout) -> AudioRenderContract {
    AudioRenderContract {
        sample_rate: STEM_RATE,
        channel_layout,
        ..reference_plugin_export_contract()
    }
}

fn render_native_note_stems<const N: usize>(
    instance: AudioProcessorInstance,
    resolver: Arc<dyn AudioProcessorResolver>,
    render: AudioRenderContract,
    note_port: &str,
    note: (std::ops::Range<usize>, f64),
    end_frame_exclusive: i64,
    outputs: [(&str, AudioProcessorOutputPort); N],
) -> [Vec<f32>; N] {
    render_native_note_graph_stems(
        instance,
        None,
        resolver,
        render,
        note_port,
        &[(note.0, 60, note.1)],
        constant_note_timeline(TimelineTime::new(1, 2).unwrap()),
        end_frame_exclusive,
        outputs,
    )
}

fn constant_note_timeline(quarter: TimelineTime) -> MusicalTimeline {
    MusicalTimeReference::new(TimelineTime::ZERO, quarter).unwrap().into()
}

fn note_meter_timeline(sample_rate: u32, on: usize, off: usize) -> MusicalTimeline {
    let rate = i64::from(sample_rate);
    let signature = |n, d| MusicalTimeSignature::new(n, d).unwrap();
    MusicalTimeline::from(
        MusicalTimeReference::new(TimelineTime::ZERO, TimelineTime::new(1, 2).unwrap())
            .unwrap()
            .with_time_signature(Some(signature(4, 4))),
    )
    .with_meter_changes(
        vec![
            MusicalMeterChange {
                time: TimelineTime::new(2 * on as i64 - 1, 2 * rate).unwrap(),
                signature: signature(5, 8),
            },
            MusicalMeterChange {
                time: TimelineTime::new(off as i64, rate).unwrap(),
                signature: signature(3, 4),
            },
        ]
        .into(),
    )
    .unwrap()
}

struct StemNoteProducer<'a> {
    instance: AudioProcessorInstance,
    output_port: &'a str,
    input_port: Option<&'a str>,
}

#[allow(clippy::too_many_arguments)]
fn render_native_note_graph_stems<const N: usize>(
    instance: AudioProcessorInstance,
    producer: Option<StemNoteProducer<'_>>,
    resolver: Arc<dyn AudioProcessorResolver>,
    render: AudioRenderContract,
    note_port: &str,
    notes: &[(std::ops::Range<usize>, u8, f64)],
    timeline: MusicalTimeline,
    end_frame_exclusive: i64,
    outputs: [(&str, AudioProcessorOutputPort); N],
) -> [Vec<f32>; N] {
    render_native_note_graph_stems_with_placement(
        instance,
        producer,
        resolver,
        render,
        note_port,
        notes,
        timeline,
        end_frame_exclusive,
        outputs,
        None,
    )
}

fn render_native_note_graph_stems_with_placement<const N: usize>(
    instance: AudioProcessorInstance,
    producer: Option<StemNoteProducer<'_>>,
    resolver: Arc<dyn AudioProcessorResolver>,
    render: AudioRenderContract,
    note_port: &str,
    notes: &[(std::ops::Range<usize>, u8, f64)],
    timeline: MusicalTimeline,
    end_frame_exclusive: i64,
    outputs: [(&str, AudioProcessorOutputPort); N],
    placement: Option<(usize, usize)>,
) -> [Vec<f32>; N] {
    assert!(ffmpeg_is_available_for_test());
    let processor_id = instance.id;
    let directory = tempfile::tempdir().unwrap();
    let output = directory.path().join("native-outputs.wavstems");
    let mut config = dummy_config(&output.to_string_lossy());
    config.preset = crate::preset::ExportPreset::audio_stems_pcm24();
    config.timeline.range = TimelineExportRange::WorkArea { start_frame: 0, end_frame_exclusive };
    let sequence = &mut config.timeline.sequence;
    sequence.settings.frame_rate = STEM_FPS;
    sequence.settings.audio_sample_rate = render.sample_rate;
    sequence.settings.audio_channel_layout = render.channel_layout;
    let track = sequence.audio_tracks[0].id;
    let producer_track = producer.as_ref().map(|_| sequence.add_audio_track());
    let program = &mut sequence.audio_program;
    program
        .track_channels
        .get_mut(&track)
        .unwrap()
        .strip
        .pre_fader
        .processors
        .push(instance);
    program.musical_timeline = Some(timeline);
    let note_target = if let Some((producer, upstream_track)) = producer.zip(producer_track) {
        let source_id = producer.instance.id;
        program
            .track_channels
            .get_mut(&upstream_track)
            .unwrap()
            .strip
            .pre_fader
            .processors
            .push(producer.instance);
        program.note_routes.push(mondrian_timeline::audio::AudioProcessorNoteRoute {
            id: mondrian_core::AudioRouteId::new(),
            source_id,
            output_port_key: producer.output_port.into(),
            target_id: processor_id,
            input_port_key: note_port.into(),
            enabled: true,
        });
        producer.input_port.map(|port| (upstream_track, source_id, port))
    } else {
        Some((track, processor_id, note_port))
    };
    if let Some((track_id, note_processor, input_port)) = note_target {
        let time =
            |sample| TimelineTime::new(sample as i64, i64::from(render.sample_rate)).unwrap();
        program.note_lanes.push(AudioNoteLane {
            schema_version: 1,
            id: AudioNoteLaneId::new(),
            target: AudioNoteTarget {
                track_id,
                processor_id: note_processor,
                input_port_key: input_port.into(),
            },
            notes: AuthoringList::from(
                notes
                    .iter()
                    .map(|(range, key, velocity)| AudioNote {
                        id: AudioNoteId::new(),
                        start: time(range.start),
                        end: time(range.end),
                        channel: 0,
                        key: *key,
                        on_velocity: *velocity,
                        off_velocity: 0.0,
                        initial_pressure: None,
                        pressure_points: None,
                        initial_tuning: None,
                        parameter_modulations: None,
                        tuning_points: None,
                    })
                    .collect::<Vec<_>>(),
            ),
        });
    }
    let main = program.outputs[0].id;
    let mut ids: [_; N] = std::array::from_fn(|index| {
        if index == 0 {
            main
        } else {
            ProgramOutputId::new()
        }
    });
    program.outputs.clear();
    program.routes.clear();
    let names = outputs.each_ref().map(|(name, _)| *name);
    for (id, (name, port)) in ids.into_iter().zip(outputs) {
        program.outputs.push(AudioProgramOutput {
            id,
            name: name.into(),
            main_source: ProgramOutputMainSource::RoutedInputs,
            strip: AudioChannelStrip::default(),
        });
        program.routes.push(AudioRoute::new(
            AudioRouteSource::ProcessorOutput { processor_id, port },
            AudioRouteDestination::Output(id),
        ));
    }

    if let Some((position, trim)) = placement {
        use mondrian_timeline::audio::AudioChannelStripOutputPort;

        let mut parent = mondrian_timeline::Sequence::new("Nested instrument stems");
        parent.settings = sequence.settings.clone();
        parent.audio_program.outputs.clear();
        parent.audio_program.routes.clear();
        let time =
            |sample| TimelineTime::new(sample as i64, i64::from(render.sample_rate)).unwrap();
        for (index, (id, name)) in ids.iter_mut().zip(names).enumerate() {
            let track_id = if index == 0 {
                parent.audio_tracks[0].id
            } else {
                parent.add_audio_track()
            };
            let mut clip = mondrian_timeline::Clip::new_nested_sequence(
                sequence.id,
                time(position),
                TimelineTime::new(1, 1).unwrap(),
                None,
            )
            .unwrap();
            clip.set_constant_source_time_map(
                time(trim),
                mondrian_core::TimeScale::new(1, 1).unwrap(),
            )
            .unwrap();
            parent.add_nested_audio_clip(track_id, clip, *id).unwrap();
            *id = ProgramOutputId::new();
            parent.audio_program.outputs.push(AudioProgramOutput {
                id: *id,
                name: name.into(),
                main_source: ProgramOutputMainSource::RoutedInputs,
                strip: AudioChannelStrip::default(),
            });
            parent.audio_program.routes.retain(|route| {
                !matches!(route.source, AudioRouteSource::Track { track_id: current, .. } if current == track_id)
            });
            parent.audio_program.routes.push(AudioRoute::new(
                AudioRouteSource::Track {
                    track_id,
                    port: AudioChannelStripOutputPort::PostMute,
                },
                AudioRouteDestination::Output(*id),
            ));
        }
        let child = std::mem::replace(sequence, parent);
        config.timeline.sequences.push(child);
    }

    let queue = RenderQueue::new_with_audio_processor_resolver(resolver);
    let id = queue.enqueue(RenderJob::new(config)).expect("admit all named Program Outputs");
    let terminal = wait_until(30_000, || {
        queue.list_jobs().iter().any(|job| job.id == id && job.status.is_terminal())
    });
    let closed = queue.shutdown_and_wait(Duration::from_secs(2));
    assert!(closed.all_resources_released(), "{closed:?}");
    assert!(terminal, "original job deadline");
    let job = queue.list_jobs().into_iter().find(|job| job.id == id).unwrap();
    assert!(
        matches!(job.status, JobStatus::Completed),
        "{:?}",
        job.status
    );
    assert!(
        closed.audio_native_children.children_registered > 0,
        "{closed:?}"
    );
    assert_eq!(
        (
            closed.audio_source_owners_started,
            closed.audio_source_owners_closed
        ),
        (1, 1)
    );

    let manifest: serde_json::Value = serde_json::from_slice(
        &std::fs::read(output.join(crate::audio_stems::AUDIO_STEM_MANIFEST_FILE_NAME)).unwrap(),
    )
    .unwrap();
    let frames = native_note_stem_frames(render.sample_rate, end_frame_exclusive);
    assert_eq!(manifest["sample_rate"], render.sample_rate);
    assert_eq!(manifest["sample_frames"], frames);
    let stems = manifest["stems"].as_array().unwrap();
    assert_eq!(stems.len(), names.len());
    let decoded = std::array::from_fn(|index| {
        let name = names[index];
        let file_name = crate::audio_stems::stem_file_name(index, ids[index]);
        assert_eq!(
            stems[index]["output_id"],
            serde_json::to_value(ids[index]).unwrap()
        );
        assert_eq!(stems[index]["name"], name);
        assert_eq!(stems[index]["file_name"], file_name);
        let pcm = decode_output_pcm(&output.join(file_name));
        assert_eq!(
            pcm.len(),
            frames * render.channel_count() * size_of::<f32>(),
            "{name}"
        );
        pcm.chunks_exact(size_of::<f32>())
            .map(|sample| {
                let value = f32::from_le_bytes(sample.try_into().unwrap());
                assert!(value.is_finite(), "{name}");
                value
            })
            .collect()
    });
    let mut published = std::fs::read_dir(directory.path()).unwrap();
    assert_eq!(published.next().unwrap().unwrap().path(), output);
    assert!(published.next().is_none(), "unexpected staging artifact");
    decoded
}

fn qualify(clap: bool, meter: bool) {
    qualify_music(
        clap,
        if meter {
            ExportMusic::Meter
        } else {
            ExportMusic::None
        },
    );
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ExportMusic {
    None,
    Meter,
    Steps,
    StepsWithMeter,
}

impl ExportMusic {
    fn timeline(self, rate: u32) -> Option<MusicalTimeline> {
        let time = |num, den| TimelineTime::new(num, den).unwrap();
        let rate = i64::from(rate);
        match self {
            Self::None => None,
            Self::Meter => Some(
                MusicalTimeReference::new(time(2, rate), time(3, 4))
                    .unwrap()
                    .with_time_signature(Some(
                        mondrian_core::MusicalTimeSignature::new(7, 8).unwrap(),
                    ))
                    .into(),
            ),
            Self::Steps | Self::StepsWithMeter => {
                let signature = |n, d| MusicalTimeSignature::new(n, d).unwrap();
                let with_meter = self == Self::StepsWithMeter;
                let basis = MusicalTimeReference::new(time(9, rate), time(1, 2))
                    .unwrap()
                    .with_time_signature(with_meter.then(|| signature(4, 4)));
                let changes = [
                    MusicalTempoChange::new(time(13, 2 * rate), time(3, 4)).unwrap(),
                    MusicalTempoChange::new(time(27, 4 * rate), time(1, 4)).unwrap(),
                    MusicalTempoChange::new(time(12, rate), time(3, 4)).unwrap(),
                ];
                let timeline = MusicalTimeline::with_tempo_changes(basis, changes.into()).unwrap();
                Some(if with_meter {
                    timeline
                        .with_meter_changes(
                            vec![
                                MusicalMeterChange {
                                    time: changes[1].time(),
                                    signature: signature(7, 8),
                                },
                                MusicalMeterChange {
                                    time: changes[2].time(),
                                    signature: signature(5, 4),
                                },
                            ]
                            .into(),
                        )
                        .unwrap()
                } else {
                    timeline
                })
            }
        }
    }
}

fn qualify_music(clap: bool, music: ExportMusic) {
    assert!(
        ffmpeg_is_available_for_test(),
        "real output qualification requires FFmpeg"
    );
    let native_path =
        |name| PathBuf::from(std::env::var_os(name).expect("native qualification input"));
    let directory = tempfile::tempdir().unwrap();
    let step_tempo = matches!(music, ExportMusic::Steps | ExportMusic::StepsWithMeter);
    let rates: &[u32] = if step_tempo {
        &[48_000]
    } else {
        &[44_100, 48_000]
    };
    let meter = music == ExportMusic::Meter;
    for &rate in rates {
        let render = AudioRenderContract {
            sample_rate: rate,
            processing_mode: AudioProcessingMode::Offline,
            ..reference_plugin_export_contract()
        };
        let (resolver, instances): (Arc<dyn AudioProcessorResolver>, Vec<AudioProcessorInstance>) =
            if clap {
                let catalog = Arc::new(
                    DiscoveredClapAudioProcessorSpecResolver::discover(
                        native_path("MONDRIAN_CLAP_TEST_HELPER"),
                        [native_path("MONDRIAN_CLAP_SIDECHAIN_TEST_PLUGIN")],
                    )
                    .unwrap(),
                );
                let mut state = vec![match music {
                    ExportMusic::None => 6,
                    ExportMusic::Meter => 16,
                    ExportMusic::Steps => 25,
                    ExportMusic::StepsWithMeter => 50,
                }];
                state.extend_from_slice(&0.5_f32.to_le_bytes());
                let instances = (0..2)
                    .map(|_| {
                        catalog
                            .create_instance(
                                "org.mondrian.fixture.sidechain",
                                render,
                                Some(state.clone()),
                            )
                            .unwrap()
                    })
                    .collect();
                (
                    Arc::new(IsolatedAudioProcessorResolver::new(catalog)),
                    instances,
                )
            } else {
                let catalog = Arc::new(
                    DiscoveredVst3AudioProcessorSpecResolver::discover(
                        native_path("MONDRIAN_VST3_TEST_HELPER"),
                        [native_path("MONDRIAN_VST3_SIDECHAIN_TEST_PLUGIN")],
                    )
                    .unwrap(),
                );
                // The fixture owns this component-state format. The existing SDK
                // accepts legacy raw component input and captures its canonical snapshot.
                let mut component = b"MSS1".to_vec();
                component.extend_from_slice(&1_u32.to_le_bytes());
                component.extend_from_slice(&0.5_f64.to_le_bytes());
                let mode: u32 = match music {
                    ExportMusic::None => 3,
                    ExportMusic::Meter => 9,
                    ExportMusic::Steps => 12,
                    ExportMusic::StepsWithMeter => 27,
                };
                component.extend_from_slice(&mode.to_le_bytes());
                let instances = (0..2)
                    .map(|_| {
                        catalog
                            .create_instance(
                                &catalog.descriptors()[0].class_id,
                                render,
                                Some(component.clone()),
                            )
                            .unwrap()
                    })
                    .collect();
                (
                    Arc::new(IsolatedAudioProcessorResolver::new(catalog)),
                    instances,
                )
            };
        let instances: Vec<_> = instances
            .into_iter()
            .map(|mut instance| {
                instance.parameters.clear();
                instance
            })
            .collect();
        let source = directory.path().join(format!("source-{rate}.wav"));
        write_source(&source, rate, if meter { 3 } else { 1 });
        let queue = RenderQueue::new_with_audio_processor_resolver(resolver);
        for stems in [false, true] {
            let output = directory.path().join(format!(
                "output-{rate}.{}",
                if stems { "wavstems" } else { "mov" }
            ));
            let mut config = dummy_config(&output.to_string_lossy());
            config.timeline.sequence.settings.frame_rate = Rational::FPS_25;
            config.timeline.sequence.settings.audio_sample_rate = rate;
            config.timeline.sequence.settings.audio_channel_layout = AudioChannelLayout::Stereo;
            config.timeline.sequence.audio_program.musical_timeline = music.timeline(rate);
            // 2.60..2.64 seconds spans bar1 at2.625+2/rate for both rates.
            let start_frame = if meter { 65 } else { 0 };
            config.timeline.range =
                TimelineExportRange::WorkArea { start_frame, end_frame_exclusive: start_frame + 1 };
            let asset = AssetId::new();
            let component = AudioSourceComponentId::primary();
            let track = config.timeline.sequence.audio_tracks[0].id;
            config
                .timeline
                .sequence
                .add_media_audio_clip(
                    track,
                    Clip::new(
                        asset,
                        TimelineTime::ZERO,
                        if meter {
                            TimelineTime::new(3, 1).unwrap()
                        } else {
                            TimelineTime::ONE
                        },
                    )
                    .unwrap(),
                    component,
                )
                .unwrap();
            config.timeline.sequence.audio_program.outputs[0]
                .strip
                .pre_fader
                .processors
                .push(instances[0].clone());
            if stems {
                let id = mondrian_core::ProgramOutputId::new();
                let mut strip = AudioChannelStrip::default();
                strip.pre_fader.processors.push(instances[1].clone());
                config.timeline.sequence.audio_program.outputs.push(AudioProgramOutput {
                    id,
                    name: "Second native stem".into(),
                    main_source: ProgramOutputMainSource::RoutedInputs,
                    strip,
                });
                config.timeline.sequence.audio_program.routes.push(AudioRoute::new(
                    AudioRouteSource::Track {
                        track_id: track,
                        port: AudioChannelStripOutputPort::PostMute,
                    },
                    AudioRouteDestination::Output(id),
                ));
                config.preset = crate::preset::ExportPreset::audio_stems_pcm24();
            } else {
                config.preset = crate::preset::ExportPreset::h264_aac_sdr_1080p();
                config.preset.resolution =
                    Some(crate::preset::Resolution { width: 16, height: 16 });
                let crate::preset::ExportArtifactEncoding::MediaFile(encoding) =
                    &mut config.preset.artifact
                else {
                    unreachable!()
                };
                encoding.container = crate::preset::Container::Mov;
                encoding.audio = crate::preset::AudioCodecConfig::Pcm { bit_depth: 24 };
            }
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
            let ids: Vec<_> =
                config.timeline.sequence.audio_program.outputs.iter().map(|o| o.id).collect();
            // Admission freezes the same real delivery/audio selection used by the worker.
            let id = queue.enqueue(RenderJob::new(config)).expect("admit native export");
            assert!(
                wait_until(30_000, || queue
                    .list_jobs()
                    .iter()
                    .any(|j| j.id == id && j.status.is_terminal())),
                "native export did not reach its original terminal boundary"
            );
            let job = queue.list_jobs().into_iter().find(|j| j.id == id).unwrap();
            assert!(matches!(job.status, JobStatus::Completed), "{job:?}");
            if stems {
                let manifest: serde_json::Value = serde_json::from_slice(
                    &std::fs::read(output.join(crate::audio_stems::AUDIO_STEM_MANIFEST_FILE_NAME))
                        .unwrap(),
                )
                .unwrap();
                assert_eq!(manifest["stems"].as_array().unwrap().len(), 2);
                for (index, id) in ids.into_iter().enumerate() {
                    assert_output(
                        &output.join(crate::audio_stems::stem_file_name(index, id)),
                        rate,
                        music,
                    );
                }
            } else {
                assert_output(&output, rate, music);
            }
            println!(
                "{}",
                serde_json::json!({
                    "case": "native-transport-production-queue",
                    "format": if clap { "clap" } else { "vst3" },
                    "authored_meter": meter || music == ExportMusic::StepsWithMeter,
                    "step_tempo": step_tempo,
                    "rate": rate, "stems": stems,
                    "artifacts": if stems { 2 } else { 1 },
                    "pcm_frames_per_artifact": rate / 25,
                    "video_encoder": job.diagnostics.visual.video_encoder,
                })
            );
        }
        let closed = queue.shutdown_and_wait(Duration::from_secs(2));
        assert!(closed.all_resources_released(), "{closed:?}");
        assert_eq!(closed.audio_source_owners_started, 2);
        assert_eq!(closed.audio_source_owners_closed, 2);
    }
}

fn write_source(path: &Path, rate: u32, seconds: u32) {
    write_source_with_samples(path, rate, seconds, |_| [0.25, -0.25]);
}

pub(super) fn write_source_with_samples(
    path: &Path,
    rate: u32,
    seconds: u32,
    mut samples: impl FnMut(usize) -> [f32; 2],
) {
    let data_bytes = rate * seconds * 2 * 4;
    let mut wave = BufWriter::new(std::fs::File::create(path).unwrap());
    wave.write_all(b"RIFF").unwrap();
    wave.write_all(&(36 + data_bytes).to_le_bytes()).unwrap();
    wave.write_all(b"WAVEfmt ").unwrap();
    wave.write_all(&16_u32.to_le_bytes()).unwrap();
    wave.write_all(&3_u16.to_le_bytes()).unwrap();
    wave.write_all(&2_u16.to_le_bytes()).unwrap();
    wave.write_all(&rate.to_le_bytes()).unwrap();
    wave.write_all(&(rate * 8).to_le_bytes()).unwrap();
    wave.write_all(&8_u16.to_le_bytes()).unwrap();
    wave.write_all(&32_u16.to_le_bytes()).unwrap();
    wave.write_all(b"data").unwrap();
    wave.write_all(&data_bytes.to_le_bytes()).unwrap();
    for frame in 0..rate * seconds {
        for sample in samples(frame as usize) {
            wave.write_all(&sample.to_le_bytes()).unwrap();
        }
    }
    wave.flush().unwrap();
}

pub(super) fn decode_output_pcm(path: &Path) -> Vec<u8> {
    let probe = crate::validator::probe_export_output(path).unwrap();
    assert_eq!(
        probe.audio.and_then(|a| a.codec_name).as_deref(),
        Some("pcm_s24le")
    );
    let mut command = mondrian_media::ffmpeg_command().unwrap();
    let decoded = command
        .args(["-nostdin", "-v", "error", "-xerror", "-i"])
        .arg(path)
        .args(["-map", "0:a:0", "-c:a", "pcm_f32le", "-f", "f32le", "-"])
        .output()
        .unwrap();
    assert!(
        decoded.status.success(),
        "{}",
        String::from_utf8_lossy(&decoded.stderr)
    );
    assert!(decoded.stderr.is_empty());
    decoded.stdout
}

fn assert_output(path: &Path, rate: u32, music: ExportMusic) {
    let decoded = decode_output_pcm(path);
    let frames = rate as usize / 25;
    assert_eq!(decoded.len(), frames * 2 * 4);
    for (frame, pair) in decoded.chunks_exact(8).enumerate() {
        // Independent dyadic PCM oracle: Main weight2, restored Gain.5,
        // explicit Playing+.125, canonical sample tag, and native PDC3 alignment.
        let sample = if music == ExportMusic::Meter {
            rate as usize * 65 / 25 + frame
        } else {
            frame
        };
        let music_gain = match music {
            ExportMusic::None => 0.0,
            ExportMusic::Meter => {
                80.0 / 1024.0
                    + if 8 * (sample as i64 - 2) < 21 * i64::from(rate) {
                        1.0 / 16.0
                    } else {
                        1.0 / 8.0
                    }
            }
            ExportMusic::Steps | ExportMusic::StepsWithMeter => match sample {
                ..7 => 120.0 / 1024.0,
                7..12 => 240.0 / 1024.0,
                _ => 80.0 / 1024.0,
            },
        };
        let expected = 0.5 * (0.625 + (sample % 251) as f32 / 1024.0 + music_gain);
        let left = f32::from_le_bytes(pair[..4].try_into().unwrap());
        let right = f32::from_le_bytes(pair[4..].try_into().unwrap());
        assert_eq!(
            [left, right],
            [expected, -expected],
            "{} frame{frame}",
            path.display()
        );
    }
}
