use super::*;
use crate::{
    AudioContinuityEpoch, AudioDecodedSource, AudioMediaResolver, AudioProgramRuntime,
    AudioRuntimeResourceGrant, AudioStateEntry, DiscoveredClapAudioProcessorSpecResolver,
    ResolvedAudioSource,
};
use mondrian_core::{
    AssetId, AudioNoteId, AudioNoteLaneId, AudioOwnerInstallationSource, AudioRouteId,
    AudioSourceComponentId, AuthoringList, ExecutionCancellationToken, MusicalTimeReference,
    TimeScale, TimelineTime, TimelineTransportActivity,
};
use mondrian_timeline::audio::{
    AudioNote, AudioNoteLane, AudioNoteTarget, AudioProcessorInstance, AudioProcessorNoteRoute,
    AudioRouteSource,
};
use mondrian_timeline::{Clip, Sequence};

struct Installed {
    clap: DiscoveredClapAudioProcessorSpecResolver,
    vst3: Vst3AudioProcessorSpecResolver,
}

impl IsolatedAudioProcessorSpecResolver for Installed {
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
            AudioProcessorDefinitionRef::Clap { .. } => self.clap.resolve(request),
            _ => self.vst3.resolve(request),
        }
    }
}

struct DrySignal;
impl AudioDecodedSource for DrySignal {
    fn read_interleaved(
        &self,
        _: i64,
        _: usize,
        output: &mut [f32],
        _: &ExecutionCancellationToken,
    ) -> Result<(), String> {
        output.fill(0.125);
        Ok(())
    }
}

struct TestMedia(Option<AssetId>);
impl AudioMediaResolver for TestMedia {
    fn resolve(
        &self,
        asset: AssetId,
        _: AudioSourceComponentId,
        _: u32,
    ) -> Result<ResolvedAudioSource, String> {
        assert_eq!(Some(asset), self.0);
        Ok(ResolvedAudioSource::new(
            mondrian_core::AudioChannelLayout::Stereo,
            Arc::new(DrySignal),
        ))
    }
}

fn fixture(name: &str) -> PathBuf {
    let path = PathBuf::from(std::env::var_os(name).expect("explicit native fixture material"));
    assert!(path.is_absolute() && path.is_file(), "{name}");
    path
}

#[test]
#[ignore = "requires Product worker, SeqVerse 1.1.0 and SDK 3.8.0 mda DX10"]
fn seqverse_generates_midi_notes_for_dx10_through_the_product_session() {
    for mode in [
        crate::AudioProcessingMode::Offline,
        crate::AudioProcessingMode::Realtime,
    ] {
        qualify_generated_notes(mode, Producer::SeqVerse, false);
    }
}

#[test]
#[ignore = "requires Product worker, Note Lab 1.0.0 and SDK 3.8.0 mda DX10"]
fn note_lab_routes_native_notes_without_audio_ports() {
    for mode in [
        crate::AudioProcessingMode::Offline,
        crate::AudioProcessingMode::Realtime,
    ] {
        qualify_generated_notes(mode, Producer::NoteLab, false);
    }
}

#[test]
#[ignore = "requires Product worker, SeqVerse 1.1.0 and SDK 3.8.0 mda DX10"]
fn seqverse_routes_generated_notes_inside_nested_sequence() {
    for mode in [
        crate::AudioProcessingMode::Offline,
        crate::AudioProcessingMode::Realtime,
    ] {
        qualify_generated_notes(mode, Producer::SeqVerse, true);
    }
}

#[test]
#[ignore = "requires released MidiFlux CLAP, Product worker and SDK mda DX10"]
fn midiflux_routes_authored_midi_notes_through_mixed_clap_ports() {
    for mode in [
        crate::AudioProcessingMode::Offline,
        crate::AudioProcessingMode::Realtime,
    ] {
        qualify_generated_notes(mode, Producer::MidiFlux, false);
    }
}

enum Producer {
    SeqVerse,
    NoteLab,
    UmpThru,
    MidiFlux,
}

fn qualify_generated_notes(mode: crate::AudioProcessingMode, producer: Producer, nested: bool) {
    // The pinned SeqVerse reference host at 120 BPM, 48 kHz and 251 frames
    // reports MIDI1: C4 at 0..6000, D4 at 12000..18000, both velocity 100.
    // This block size also keeps positive Note boundaries away from the
    // documented DX10 sixteen-sample slicer edge.
    const FRAMES: usize = 251;
    let note_only = matches!(producer, Producer::NoteLab | Producer::UmpThru);
    let (plugin, material, input_port, output_port, notes, blocks) = match producer {
        Producer::UmpThru => (
            "org.mondrian.lab.ump-note-thru",
            "MONDRIAN_UMP_THRU_CLAP",
            Some("clap.note-input.0"),
            "clap.note-output.0",
            vec![
                (113, 288, 64, 0, 49151.0 / 65535.0, 16384.0 / 65535.0),
                (394, 707, 69, 0, 32132.0 / 65535.0, 477.0 / 65535.0),
            ],
            8,
        ),
        Producer::NoteLab => {
            // The raw ABI reference passes On 113 and Off 288 through a
            // 251-frame split. Follow it with more completed notes than the
            // input ledger can retain at once.
            let mut notes = vec![(113, 288, 64, 0, 0.75, 0.25)];
            notes.extend((0..crate::AUDIO_NOTE_RECORDS).map(|i| {
                let on = 512 + i as i64 * 31;
                (on, on + 19, 64, 0, 0.75, 0.25)
            }));
            let end = notes.last().unwrap().1 as usize + 2 * FRAMES;
            (
                "studio.opendaw.note-lab",
                "MONDRIAN_NOTE_LAB_CLAP",
                Some("clap.note-input.0"),
                "clap.note-output.0",
                notes,
                end.div_ceil(FRAMES),
            )
        }
        Producer::SeqVerse => (
            "com.henrik.seqverse",
            "MONDRIAN_SEQVERSE_CLAP",
            None,
            "clap.note-output.4",
            vec![
                (0, 6000, 60, 0, 100.0 / 127.0, 0.0),
                (12000, 18000, 62, 0, 100.0 / 127.0, 0.0),
            ],
            81,
        ),
        Producer::MidiFlux => (
            "com.mtyas.midiflux",
            "MONDRIAN_MIDIFLUX_CLAP",
            Some("clap.note-input.32"),
            "clap.note-output.4",
            vec![
                (113, 288, 64, 0, 100.0 / 127.0, 0.0),
                (394, 707, 69, 0, 91.0 / 127.0, 0.0),
            ],
            16,
        ),
    };
    let helper = fixture("MONDRIAN_CLAP_TEST_HELPER");
    let producer_library = fixture(material);
    let render = AudioRenderContract {
        sample_rate: 48_000,
        max_block_frames: FRAMES,
        processing_mode: mode,
        processor_session_scratch_budget_bytes: 64 * 1024 * 1024,
        ..test_render_contract()
    };
    let clap =
        DiscoveredClapAudioProcessorSpecResolver::discover(helper, [producer_library]).unwrap();
    let transpose = matches!(producer, Producer::MidiFlux);
    let mut producer = clap.create_instance(plugin, render, None).unwrap();
    if transpose {
        let state = producer.opaque_state.take().expect("MidiFlux default state").to_vec();
        producer.opaque_state = Some(super::midiflux_transpose_state(state).into());
    }
    producer.parameters.clear();
    let (instrument, processors) = install_dx10(clap, render);

    let source_frames = blocks * FRAMES;
    let run = |routed: bool, placements: &[(usize, TimeScale)]| {
        let nested = !placements.is_empty();
        let mut total_frames = source_frames;
        let mut sequence = Sequence::new("Generated notes to DX10");
        sequence.settings.audio_sample_rate = render.sample_rate;
        sequence.settings.audio_channel_layout = render.channel_layout;
        sequence.audio_program.set_constant_musical_time_reference(Some(
            MusicalTimeReference::new(TimelineTime::ZERO, TimelineTime::new(1, 2).unwrap())
                .unwrap(),
        ));
        let instrument_track = sequence.audio_tracks[0].id;
        let upstream_track = sequence.audio_tracks[1].id;
        sequence
            .audio_program
            .track_channels
            .get_mut(&instrument_track)
            .unwrap()
            .strip
            .pre_fader
            .processors
            .push(instrument.clone());
        sequence.audio_program.routes.retain(|route| {
            matches!(route.source, AudioRouteSource::Track { track_id, .. }
                if track_id == instrument_track || (note_only && track_id == upstream_track))
        });
        let dry = note_only.then(AssetId::new);
        if let Some(asset) = dry {
            let duration =
                TimelineTime::new((blocks * FRAMES) as i64, i64::from(render.sample_rate)).unwrap();
            let clip = Clip::new(asset, TimelineTime::ZERO, duration).unwrap();
            sequence
                .add_media_audio_clip(upstream_track, clip, AudioSourceComponentId::primary())
                .unwrap();
        }
        if routed {
            sequence
                .audio_program
                .track_channels
                .get_mut(&upstream_track)
                .unwrap()
                .strip
                .pre_fader
                .processors
                .push(producer.clone());
            sequence.audio_program.note_routes.push(AudioProcessorNoteRoute {
                id: AudioRouteId::new(),
                source_id: producer.id,
                output_port_key: output_port.into(),
                target_id: instrument.id,
                input_port_key: "vst3.note-input.0".into(),
                enabled: true,
            });
        }
        if let Some(port) = if routed {
            input_port
        } else {
            Some("vst3.note-input.0")
        } {
            let time = |sample| TimelineTime::new(sample, i64::from(render.sample_rate)).unwrap();
            let target = if routed {
                AudioNoteTarget {
                    track_id: upstream_track,
                    processor_id: producer.id,
                    input_port_key: port.into(),
                }
            } else {
                AudioNoteTarget {
                    track_id: instrument_track,
                    processor_id: instrument.id,
                    input_port_key: port.into(),
                }
            };
            sequence.audio_program.note_lanes.push(AudioNoteLane {
                schema_version: 1,
                id: AudioNoteLaneId::new(),
                target,
                notes: AuthoringList::from(
                    notes
                        .iter()
                        .map(
                            |&(on, off, key, channel, on_velocity, off_velocity)| AudioNote {
                                id: AudioNoteId::new(),
                                start: time(on),
                                end: time(off),
                                channel,
                                key: if transpose && !routed {
                                    key + super::MIDIFLUX_TRANSPOSE
                                } else {
                                    key
                                },
                                on_velocity,
                                off_velocity,
                                initial_pressure: None,
                                pressure_points: None,
                                initial_tuning: None,
                                parameter_modulations: None,
                                tuning_points: None,
                            },
                        )
                        .collect::<Vec<_>>(),
                ),
            });
        }
        let mut root = Sequence::new("Parent of generated Note graph");
        root.settings.audio_sample_rate = render.sample_rate;
        root.settings.audio_channel_layout = render.channel_layout;
        let (program, children) = if nested {
            let time = |frame: usize| {
                TimelineTime::new(frame as i64, i64::from(render.sample_rate)).unwrap()
            };
            for (track, &(start, scale)) in placements.iter().enumerate() {
                let duration = (source_frames * scale.denominator() as usize)
                    .div_ceil(scale.numerator() as usize);
                total_frames = total_frames.max(start + duration);
                let mut placed =
                    Clip::new_nested_sequence(sequence.id, time(start), time(duration), None)
                        .unwrap();
                placed.set_constant_source_time_map(TimelineTime::ZERO, scale).unwrap();
                root.add_nested_audio_clip(
                    root.audio_tracks[track].id,
                    placed,
                    sequence.audio_program.outputs[0].id,
                )
                .unwrap();
            }
            (&root, std::slice::from_ref(&sequence))
        } else {
            (&sequence, &[][..])
        };
        let mut runtime = AudioProgramRuntime::build_with_processor_resolver_and_resource_grant(
            program,
            children,
            &TestMedia(dry),
            &processors,
            render,
            None,
            AudioRuntimeResourceGrant::new(usize::MAX, usize::MAX, usize::MAX),
        )
        .unwrap_or_else(|error| panic!("{plugin}, routed={routed}: {error:?}"));
        if nested {
            assert!(
                runtime.requires_state_entry(),
                "parent continuity covers its child graph"
            );
            assert!(matches!(
                runtime.enter_state(AudioStateEntry {
                    epoch: AudioContinuityEpoch::new(1),
                    start_sample: 0
                }),
                Err(crate::AudioExecutionError::ProcessorHost(
                    AudioProcessorHostError::NoteExecutionRefused(_)
                ))
            ));
        }
        let owner = AudioOwnerInstallationSource::new();
        let (registration, verifier) = owner.register().unwrap();
        runtime.bind_native_owner_installation(verifier).unwrap();
        let claim = owner.reserve_install(&registration, None).unwrap();
        let claim = owner.begin_commit(claim).unwrap().commit().unwrap();
        runtime
            .install_native_owner_bindings(&claim, &ExecutionCancellationToken::new())
            .unwrap();

        let total_blocks = total_frames.div_ceil(FRAMES);
        let mut pcm = vec![f32::NAN; total_blocks * FRAMES * render.channel_count()];
        let mut previous = None;
        for epoch in [1, 2] {
            pcm.fill(f32::NAN);
            runtime
                .enter_state(AudioStateEntry {
                    epoch: AudioContinuityEpoch::new(epoch),
                    start_sample: 0,
                })
                .unwrap();
            for (index, block) in pcm.chunks_exact_mut(FRAMES * render.channel_count()).enumerate()
            {
                runtime
                    .render_into(
                        AudioRenderRequest {
                            transport_activity: Some(TimelineTransportActivity::Playing),
                            start_sample: (index * FRAMES) as i64,
                            frames: FRAMES,
                        },
                        block,
                    )
                    .unwrap();
            }
            assert!(pcm.iter().all(|sample| sample.is_finite()));
            assert_eq!(
                pcm.chunks_exact(render.channel_count())
                    .position(|frame| frame.iter().any(|sample| *sample != 0.0)),
                Some(if note_only { 0 } else { notes[0].0 as usize })
            );
            if note_only {
                let note_start = 113 * render.channel_count();
                let channels = render.channel_count();
                let dry_frame = &pcm[..channels];
                assert!(dry_frame.iter().any(|sample| *sample != 0.0));
                assert!(pcm[..note_start].chunks_exact(channels).all(|frame| frame == dry_frame));
                assert!(pcm[note_start..].chunks_exact(channels).any(|frame| frame != dry_frame));
            }
            if let Some(previous) = &previous {
                assert!(
                    pcm == *previous,
                    "origin re-entry changed the Note chain PCM"
                );
            } else {
                previous = Some(pcm.clone());
            }
        }
        pcm
    };
    let direct = run(false, &[]);
    let single = [(0, TimeScale::ONE)];
    let routed = run(true, if nested { &single } else { &[] });
    assert_eq!(direct.len(), routed.len());
    if let Some(index) = direct.iter().zip(&routed).position(|(a, b)| a != b) {
        panic!(
            "{mode:?} PCM differs at sample {index}: direct={}, routed={}",
            direct[index], routed[index]
        );
    }
    if nested {
        // Stagger two occurrences by whole blocks, off the beat. DX10 then
        // sees the same block boundaries on each local clock as in the oracle.
        let stagger = blocks / 3;
        let offset = stagger * FRAMES * render.channel_count();
        let mixed = run(
            true,
            &[(0, TimeScale::ONE), (stagger * FRAMES, TimeScale::ONE)],
        );
        assert_eq!(mixed.len(), direct.len() + offset);
        for (i, &actual) in mixed.iter().enumerate() {
            let first = direct.get(i).copied().unwrap_or(0.0);
            let second = i.checked_sub(offset).map_or(0.0, |j| direct[j]);
            assert_eq!(
                actual,
                first + second,
                "{mode:?} overlapping placements at sample {i}"
            );
        }

        // The fast occurrence skips samples, the slow one repeats them.
        // Each instrument must still process every local Note exactly once.
        let shift = FRAMES / 2;
        let retimed = run(
            true,
            &[
                (0, TimeScale::new(3, 2).unwrap()),
                (shift, TimeScale::new(2, 3).unwrap()),
            ],
        );
        let channels = render.channel_count();
        let end = shift + (source_frames * 3).div_ceil(2);
        assert_eq!(retimed.len(), end.div_ceil(FRAMES) * FRAMES * channels);
        for (frame, samples) in retimed.chunks_exact(channels).enumerate() {
            for (lane, &actual) in samples.iter().enumerate() {
                let read = |n: usize| direct.get(n * channels + lane).copied().unwrap_or(0.0);
                let fast = read(frame * 3 / 2);
                let slow = frame.checked_sub(shift).map_or(0.0, |n| read(n * 2 / 3));
                assert_eq!(
                    actual,
                    fast + slow,
                    "{mode:?} retimed frame {frame}, lane {lane}"
                );
            }
        }
    }
}

fn install_dx10(
    clap: DiscoveredClapAudioProcessorSpecResolver,
    render: AudioRenderContract,
) -> (AudioProcessorInstance, IsolatedAudioProcessorResolver) {
    const DX10: &str = "5653544D4441786D6461206478313000";
    let helper = fixture("MONDRIAN_CLAP_TEST_HELPER");
    let mda = fixture("MONDRIAN_MDA_VST3_PLUGIN");
    let target = probe_vst3_plugin_registration(&helper, &mda, DX10, render, None).unwrap();
    let instrument = AudioProcessorInstance {
        id: mondrian_core::AudioProcessorInstanceId::new(),
        bypassed: false,
        definition: AudioProcessorDefinitionRef::Vst3 {
            class_id: target.class_id.clone(),
            vendor: target.vendor.clone(),
            schema_version: 1,
            binary_sha256: Some(target.binary_sha256),
        },
        parameters: Default::default(),
        opaque_state: None,
    };
    let processors = IsolatedAudioProcessorResolver::new(Arc::new(Installed {
        clap,
        vst3: Vst3AudioProcessorSpecResolver::new(helper, [target]).unwrap(),
    }));
    (instrument, processors)
}

#[test]
#[ignore = "requires Product, SeqVerse 1.1.0, mda DX10 and CLAP 4K EQ 2 1.0.6"]
fn generated_notes_and_delayed_inserts_match_explicit_loop_cuts() {
    use crate::processor_isolation::supervisor::wire_timing;

    let render = AudioRenderContract {
        max_block_frames: 251,
        processor_session_scratch_budget_bytes: 256 * 1024 * 1024,
        ..test_render_contract()
    };
    let clap = DiscoveredClapAudioProcessorSpecResolver::discover(
        fixture("MONDRIAN_CLAP_TEST_HELPER"),
        [
            fixture("MONDRIAN_SEQVERSE_CLAP"),
            fixture("MONDRIAN_DUSK_EQ_CLAP"),
        ],
    )
    .unwrap();
    let mut producer = clap.create_instance("com.henrik.seqverse", render, None).unwrap();
    producer.parameters.clear();
    let descriptors = clap.descriptors();
    let eq = descriptors.iter().find(|d| d.name.contains("4K EQ")).unwrap();
    assert_eq!(eq.version.as_deref(), Some("1.0.6"));
    let mut sequence = Sequence::new("SeqVerse → DX10 → delayed EQs");
    sequence.settings.audio_channel_layout = render.channel_layout;
    sequence.settings.audio_sample_rate = render.sample_rate;
    let program = &mut sequence.audio_program;
    program.set_constant_musical_time_reference(Some(
        MusicalTimeReference::new(TimelineTime::ZERO, TimelineTime::new(1, 2).unwrap()).unwrap(),
    ));
    let depth = 4;
    for _ in 0..depth {
        program.outputs[0]
            .strip
            .pre_fader
            .processors
            .push(clap.create_instance(&eq.plugin_id, render, None).unwrap());
    }
    let (instrument, processors) = install_dx10(clap, render);
    program.note_routes.push(AudioProcessorNoteRoute {
        id: AudioRouteId::new(),
        source_id: producer.id,
        output_port_key: "clap.note-output.4".into(),
        target_id: instrument.id,
        input_port_key: "vst3.note-input.0".into(),
        enabled: true,
    });
    let track = sequence.audio_tracks[0].id;
    let upstream = sequence.audio_tracks[1].id;
    program.routes.retain(|route| {
        matches!(route.source,
        AudioRouteSource::Track { track_id, .. } if track_id == track)
    });
    program
        .track_channels
        .get_mut(&track)
        .unwrap()
        .strip
        .pre_fader
        .processors
        .push(instrument);
    program
        .track_channels
        .get_mut(&upstream)
        .unwrap()
        .strip
        .pre_fader
        .processors
        .push(producer);

    // One beat contains two SeqVerse onsets. Each arm starts cold with the
    // same author state and crosses the same boundaries in execution time.
    let range = mondrian_core::AudioSampleLoop::from_timeline(
        mondrian_core::TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::new(1, 2).unwrap())
            .unwrap(),
        mondrian_core::AudioSampleRate::new(render.sample_rate).unwrap(),
    )
    .unwrap();
    let period = usize::try_from(range.end().sample()).unwrap();
    let run = |explicit: bool| {
        let runtime = AudioProgramRuntime::build_with_processor_resolver_and_resource_grant(
            &sequence,
            &[],
            &TestMedia(None),
            &processors,
            render,
            None,
            AudioRuntimeResourceGrant::new(usize::MAX, usize::MAX, usize::MAX),
        )
        .unwrap();
        let delay = runtime.public_output_lookahead_frames();
        let step = delay / depth;
        assert!(step > 0 && step * depth == delay && delay < render.max_block_frames);
        let mut delivery =
            crate::AudioProgramDeliveryRuntime::prepare_standard(runtime, render.channel_layout)
                .unwrap();
        let owner = AudioOwnerInstallationSource::new();
        let (registration, verifier) = owner.register().unwrap();
        delivery.bind_native_owner_installation(verifier).unwrap();
        let claim = owner
            .begin_commit(owner.reserve_install(&registration, None).unwrap())
            .unwrap()
            .commit()
            .unwrap();
        let cancel = ExecutionCancellationToken::new();
        delivery.install_native_owner_bindings(&claim, &cancel).unwrap();
        delivery.validate_native_author_source_closed(&cancel).unwrap();
        delivery
            .enter_playback_loop_cancellable(AudioContinuityEpoch::new(1), 0, range, &cancel)
            .unwrap();

        let channels = render.channel_count();
        let mut pcm = vec![f32::NAN; 3 * period * channels];
        let mut start = 0;
        let mut calls = 0;
        while start < pcm.len() / channels {
            let remaining = period - start % period;
            let mut frames = remaining.min(render.max_block_frames);
            if explicit {
                frames = frames.min(if remaining > delay {
                    remaining - delay
                } else {
                    step
                });
            }
            let request = AudioRenderRequest {
                start_sample: start as i64,
                frames,
                transport_activity: Some(TimelineTransportActivity::Playing),
            };
            let output = &mut pcm[start * channels..(start + frames) * channels];
            let (result, _, exchanges) =
                wire_timing::measure(|| delivery.render_into_cancellable(request, output, &cancel));
            result.unwrap();
            calls += exchanges.process.count;
            start += frames;
        }
        assert!(pcm.iter().all(|sample| sample.is_finite()));
        assert!(pcm.chunks_exact(period * channels).all(|beat| beat.iter().any(|&s| s != 0.0)));
        (pcm, calls)
    };
    let (reference, split_calls) = run(true);
    let (actual, calls) = run(false);
    assert!(
        calls < split_calls,
        "{calls} Process calls vs {split_calls} explicit"
    );
    for (index, (&expected, &sample)) in reference.iter().zip(&actual).enumerate() {
        assert_eq!(expected, sample, "loop sample {index}");
    }
    println!(
        "mixed loop: {} samples, {calls} calls vs {split_calls} explicit",
        actual.len()
    );
}

#[test]
#[ignore = "requires exact worker and owned UMP fixture"]
fn ump_thru_routes_midi2_note_output_to_dx10() {
    for mode in [
        crate::AudioProcessingMode::Offline,
        crate::AudioProcessingMode::Realtime,
    ] {
        qualify_generated_notes(mode, Producer::UmpThru, false);
    }
}

#[test]
#[ignore = "requires the matching native Worker and owned CLAP UMP Group probe"]
fn generated_ump_groups_have_independent_voices_and_release_samples() {
    const SOURCE: &str = "org.mondrian.lab.ump-group-source";
    const SINK: &str = "org.mondrian.lab.ump-group-sink";
    let clap = Arc::new(
        DiscoveredClapAudioProcessorSpecResolver::discover(
            fixture("MONDRIAN_CLAP_TEST_HELPER"),
            [fixture("MONDRIAN_UMP_GROUPS_CLAP")],
        )
        .unwrap(),
    );
    let resolver = IsolatedAudioProcessorResolver::new(clap.clone());
    for processing_mode in [
        crate::AudioProcessingMode::Offline,
        crate::AudioProcessingMode::Realtime,
    ] {
        let render = AudioRenderContract {
            sample_rate: 48_000,
            max_block_frames: 257,
            processing_mode,
            processor_session_scratch_budget_bytes: 64 * 1024 * 1024,
            ..test_render_contract()
        };
        let source = clap.create_instance(SOURCE, render, None).unwrap();
        let target = clap.create_instance(SINK, render, None).unwrap();
        let mut sequence = Sequence::new("Independent UMP group voices");
        sequence.settings.audio_channel_layout = render.channel_layout;
        sequence.audio_program.set_constant_musical_time_reference(Some(
            MusicalTimeReference::new(TimelineTime::ZERO, TimelineTime::new(1, 2).unwrap())
                .unwrap(),
        ));
        let (source_id, target_id) = (source.id, target.id);
        for (track, instance) in sequence.audio_tracks.iter().zip([target, source]) {
            sequence
                .audio_program
                .track_channels
                .get_mut(&track.id)
                .unwrap()
                .strip
                .pre_fader
                .processors
                .push(instance);
        }
        sequence.audio_program.note_routes.push(AudioProcessorNoteRoute {
            id: AudioRouteId::new(),
            source_id,
            output_port_key: "clap.note-output.0".into(),
            target_id,
            input_port_key: "clap.note-input.0".into(),
            enabled: true,
        });
        let mut runtime = AudioProgramRuntime::build_with_processor_resolver_and_resource_grant(
            &sequence,
            &[],
            &TestMedia(None),
            &resolver,
            render,
            None,
            AudioRuntimeResourceGrant::new(usize::MAX, usize::MAX, usize::MAX),
        )
        .unwrap();
        let owner = AudioOwnerInstallationSource::new();
        let (registration, verifier) = owner.register().unwrap();
        runtime.bind_native_owner_installation(verifier).unwrap();
        let claim = owner.reserve_install(&registration, None).unwrap();
        let claim = owner.begin_commit(claim).unwrap().commit().unwrap();
        runtime
            .install_native_owner_bindings(&claim, &ExecutionCancellationToken::new())
            .unwrap();
        let channels = render.channel_count();
        let mut pcm = vec![f32::NAN; 126 * channels];
        for epoch in [1, 2] {
            runtime
                .enter_state(AudioStateEntry {
                    epoch: AudioContinuityEpoch::new(epoch),
                    start_sample: 0,
                })
                .unwrap();
            for (start, end) in [(0, 37), (37, 64), (64, 95), (95, 126)] {
                runtime
                    .render_into(
                        AudioRenderRequest {
                            transport_activity: Some(TimelineTransportActivity::Playing),
                            start_sample: start as i64,
                            frames: end - start,
                        },
                        &mut pcm[start * channels..end * channels],
                    )
                    .unwrap();
            }
            for (sample, frame) in pcm.chunks_exact(channels).enumerate() {
                let expected = match sample {
                    31..39 => 1.0 / 8.0,
                    39..47 | 48..50 => 3.0 / 8.0,
                    47..48 => 4.0 / 8.0,
                    50..54 => 6.0 / 8.0,
                    54..58 | 61..67 => 7.0 / 8.0,
                    58..61 => 1.0,
                    67..101 => 5.0 / 8.0,
                    _ => 0.0,
                };
                assert!(
                    frame.iter().all(|&value| value == expected),
                    "{processing_mode:?} epoch {epoch} sample {sample}: {frame:?}"
                );
            }
        }
    }
}

const TUNING_PRODUCER: &str = "org.mondrian.lab.sustained-tuning";

#[test]
#[ignore = "requires the matching worker, owned CLAP tuning source and PlainOldSynth CLAP 0.9.1"]
fn generated_clap_tuning_reaches_plain_old_synth() {
    qualify_tuning_with_plain_old_synth("MONDRIAN_SUSTAINED_TUNING_CLAP", false);
}

#[test]
#[ignore = "requires the matching worker, owned UMP pitch source and PlainOldSynth CLAP 0.9.1"]
fn generated_ump_onset_reaches_plain_old_synth() {
    qualify_tuning_with_plain_old_synth("MONDRIAN_UMP_ONSET_CLAP", true);
}

fn qualify_tuning_with_plain_old_synth(source_fixture: &str, onset_only: bool) {
    let catalog = Arc::new(
        DiscoveredClapAudioProcessorSpecResolver::discover(
            fixture("MONDRIAN_CLAP_TEST_HELPER"),
            [
                fixture(source_fixture),
                fixture("MONDRIAN_PLAIN_OLD_SYNTH_CLAP"),
            ],
        )
        .unwrap(),
    );
    let definitions = catalog.descriptors();
    let synth = definitions.iter().find(|plugin| plugin.plugin_id != TUNING_PRODUCER).unwrap();
    assert_eq!(synth.version.as_deref(), Some("0.9.1"));
    let resolver = IsolatedAudioProcessorResolver::new(catalog.clone());
    for mode in [
        crate::AudioProcessingMode::Offline,
        crate::AudioProcessingMode::Realtime,
    ] {
        let render = tuning_render(mode);
        let source = catalog.create_instance(TUNING_PRODUCER, render, None).unwrap();
        let target = catalog.create_instance(&synth.plugin_id, render, None).unwrap();
        let case = if onset_only {
            RoutedExpressionCase::UmpOnset
        } else {
            RoutedExpressionCase::Tuning
        };
        qualify_generated_expression(&resolver, render, source, target, "clap.note-input.0", case);
    }
}

#[test]
#[ignore = "requires the matching worker, owned CLAP tuning source and Steinberg SDK Note Expression Synth"]
fn generated_clap_tuning_reaches_vst3_note_expression_synth() {
    qualify_vst3_note_expression_source(
        "MONDRIAN_SUSTAINED_TUNING_CLAP",
        RoutedExpressionCase::Tuning,
    );
}

#[test]
#[ignore = "requires matching worker, owned Pitch Bend source and Steinberg SDK Note Expression Synth"]
fn generated_clap_pitch_bend_reaches_vst3_note_expression_synth() {
    // The SDK sample maps Pitch Bend to Master Tuning with a fixed ±2 semitone range.
    qualify_vst3_note_expression_source(
        "MONDRIAN_GENERATED_CHANNEL_CC_CLAP",
        RoutedExpressionCase::ChannelPitchBend { semitones: 2.0, rescan: false },
    );
}

fn qualify_vst3_note_expression_source(source_env: &str, case: RoutedExpressionCase) {
    let helper = fixture("MONDRIAN_CLAP_TEST_HELPER");
    let source_fixture = fixture(source_env);
    let synth_fixture = fixture("MONDRIAN_VST3_NOTE_EXPRESSION_SYNTH");
    for mode in [
        crate::AudioProcessingMode::Offline,
        crate::AudioProcessingMode::Realtime,
    ] {
        let render = if matches!(case, RoutedExpressionCase::ChannelPitchBend { .. }) {
            AudioRenderContract { max_block_frames: 256, ..tuning_render(mode) }
        } else {
            tuning_render(mode)
        };
        let clap = DiscoveredClapAudioProcessorSpecResolver::discover(
            helper.clone(),
            [source_fixture.clone()],
        )
        .unwrap();
        let source = clap.create_instance(TUNING_PRODUCER, render, None).unwrap();
        let native = probe_vst3_plugin_registration(
            &helper,
            &synth_fixture,
            "6EE65CD1B83A4AF480AA7929AEA6B8A0",
            render,
            None,
        )
        .unwrap();
        let target = AudioProcessorInstance {
            id: mondrian_core::AudioProcessorInstanceId::new(),
            bypassed: false,
            definition: AudioProcessorDefinitionRef::Vst3 {
                class_id: native.class_id.clone(),
                vendor: native.vendor.clone(),
                schema_version: 1,
                binary_sha256: Some(native.binary_sha256),
            },
            parameters: Default::default(),
            opaque_state: None,
        };
        let resolver = IsolatedAudioProcessorResolver::new(Arc::new(Installed {
            clap,
            vst3: Vst3AudioProcessorSpecResolver::new(helper.clone(), [native]).unwrap(),
        }));
        qualify_generated_expression(&resolver, render, source, target, "vst3.note-input.0", case);
    }
}

#[test]
#[ignore = "requires matching worker, owned Pitch Bend source and published Surge XT 1.3.4 VST3"]
fn generated_clap_pitch_bend_reaches_vst3_surge() {
    let helper = fixture("MONDRIAN_VST3_TEST_HELPER");
    let source_fixture = fixture("MONDRIAN_GENERATED_CHANNEL_CC_CLAP");
    let synth_fixture = fixture("MONDRIAN_SURGE_XT_VST3_DLL");
    let catalog = crate::DiscoveredVst3AudioProcessorSpecResolver::discover(
        helper.clone(),
        [synth_fixture.clone()],
    )
    .unwrap();
    let synth = catalog
        .descriptors()
        .into_iter()
        .find(|descriptor| descriptor.name == "Surge XT")
        .unwrap();
    assert_eq!(synth.version.as_deref(), Some("1.3.4"));
    let semitones = 5.0;
    for mode in [
        crate::AudioProcessingMode::Offline,
        crate::AudioProcessingMode::Realtime,
    ] {
        let render = AudioRenderContract { max_block_frames: 256, ..tuning_render(mode) };
        let clap = DiscoveredClapAudioProcessorSpecResolver::discover(
            helper.clone(),
            [source_fixture.clone()],
        )
        .unwrap();
        let source = clap.create_instance(TUNING_PRODUCER, render, None).unwrap();
        let mut target = catalog.create_instance(&synth.class_id, render, None).unwrap();
        let native = probe_vst3_plugin_registration(
            &helper,
            &synth_fixture,
            &synth.class_id,
            render,
            target.opaque_state.as_deref().map(Vec::as_slice),
        )
        .unwrap();
        // Set a nondefault range explicitly for both scenes, using the release's
        // documented pitch-bend parameter domain (0–24 semitones).
        let mut ranges = 0;
        for descriptor in native
            .parameters
            .iter()
            .filter(|parameter| parameter.name.contains("Pitch Bend Up Range"))
        {
            let id = descriptor.parameter_id().unwrap();
            let value = descriptor.author_scalar_from_normalized(semitones / 24.0).unwrap();
            target
                .parameters
                .get_mut(&id)
                .unwrap()
                .set_automation(mondrian_core::ExactAutomationCurve::new(id, value).unwrap())
                .unwrap();
            ranges += 1;
        }
        assert_eq!(ranges, 2, "both native scene range controls");
        let resolver = IsolatedAudioProcessorResolver::new(Arc::new(Installed {
            clap,
            vst3: Vst3AudioProcessorSpecResolver::new(helper.clone(), [native]).unwrap(),
        }));
        qualify_generated_expression(
            &resolver,
            render,
            source,
            target,
            "vst3.note-input.0",
            RoutedExpressionCase::ChannelPitchBend { semitones, rescan: true },
        );
    }
}

#[test]
#[ignore = "requires matching worker, owned pressure source and published Surge XT 1.3.4 CLAP"]
fn generated_clap_pressure_modulates_one_held_surge_voice() {
    qualify_generated_surge_expression(
        "MONDRIAN_GENERATED_PRESSURE_CLAP",
        RoutedExpressionCase::Pressure,
    );
}

#[test]
#[ignore = "requires matching worker, owned Choke source and published Surge XT 1.3.4 CLAP"]
fn generated_clap_choke_stops_held_surge_voices() {
    qualify_generated_surge_expression(
        "MONDRIAN_GENERATED_CHOKE_CLAP",
        RoutedExpressionCase::Choke,
    );
}

#[test]
#[ignore = "requires matching worker, owned channel source and published Surge XT 1.3.4 CLAP"]
fn generated_clap_channel_modwheel_changes_both_held_surge_voices() {
    qualify_generated_surge_expression(
        "MONDRIAN_GENERATED_CHANNEL_CC_CLAP",
        RoutedExpressionCase::ChannelModWheel,
    );
}

fn qualify_generated_surge_expression(source_env: &str, case: RoutedExpressionCase) {
    let helper = fixture("MONDRIAN_CLAP_TEST_HELPER");
    let library = fixture("MONDRIAN_SURGE_XT_CLAP_DLL");
    let source_fixture = fixture(source_env);
    let catalog = Arc::new(
        DiscoveredClapAudioProcessorSpecResolver::discover(
            helper.clone(),
            [source_fixture, library.clone()],
        )
        .unwrap(),
    );
    let target = catalog
        .descriptors()
        .into_iter()
        .find(|plugin| plugin.plugin_id == "org.surge-synth-team.surge-xt")
        .unwrap();
    assert!(target.version.as_deref().is_some_and(|version| version.starts_with("1.3.4")));
    let resolver = IsolatedAudioProcessorResolver::new(catalog.clone());
    for mode in [
        crate::AudioProcessingMode::Offline,
        crate::AudioProcessingMode::Realtime,
    ] {
        let render = AudioRenderContract { max_block_frames: 256, ..tuning_render(mode) };
        let source = catalog.create_instance(TUNING_PRODUCER, render, None).unwrap();
        let mut instrument = catalog.create_instance(&target.plugin_id, render, None).unwrap();
        let modulator = match case {
            RoutedExpressionCase::Pressure => {
                Some(super::portable_instrument::SurgePitchModulator::PolyAftertouch)
            }
            RoutedExpressionCase::ChannelModWheel => {
                Some(super::portable_instrument::SurgePitchModulator::ModWheel)
            }
            _ => None,
        };
        if let Some(modulator) = modulator {
            let state = instrument.opaque_state.as_ref().unwrap();
            instrument.opaque_state = Some(
                super::portable_instrument::surge_pitch_modulation_patch(state, modulator).into(),
            );
        }
        let offer = crate::probe_clap_note_processing_offer(
            &helper,
            &library,
            &target.plugin_id,
            render,
            instrument.opaque_state.as_deref().map(Vec::as_slice),
        )
        .unwrap();
        let port = offer
            .notes
            .contract
            .ports
            .iter()
            .find(|port| match case {
                RoutedExpressionCase::Pressure => port.supports_pressure,
                RoutedExpressionCase::Choke => port.supports_choke,
                RoutedExpressionCase::ChannelModWheel => {
                    port.channel_input != crate::AudioChannelInput::Unsupported
                }
                _ => unreachable!(
                    "this published instrument test uses pressure, Choke and channel controls"
                ),
            })
            .expect("published Surge native Note input");
        qualify_generated_expression(&resolver, render, source, instrument, &port.port_key, case);
    }
}

#[derive(Clone, Copy)]
enum RoutedExpressionCase {
    Tuning,
    UmpOnset,
    Pressure,
    Choke,
    ChannelModWheel,
    ChannelPitchBend { semitones: f64, rescan: bool },
}

fn tuning_render(processing_mode: crate::AudioProcessingMode) -> AudioRenderContract {
    AudioRenderContract {
        sample_rate: 48_000,
        max_block_frames: 257,
        processing_mode,
        processor_session_scratch_budget_bytes: 64 * 1024 * 1024,
        ..test_render_contract()
    }
}

fn qualify_generated_expression(
    resolver: &IsolatedAudioProcessorResolver,
    render: AudioRenderContract,
    source: AudioProcessorInstance,
    target: AudioProcessorInstance,
    target_port: &str,
    case: RoutedExpressionCase,
) {
    let mut sequence = Sequence::new("Generated CLAP note expressions");
    sequence.settings.audio_channel_layout = render.channel_layout;
    let program = &mut sequence.audio_program;
    program.set_constant_musical_time_reference(Some(
        MusicalTimeReference::new(TimelineTime::ZERO, TimelineTime::new(1, 2).unwrap()).unwrap(),
    ));
    let (source_id, target_id) = (source.id, target.id);
    let target_parameter_count = target.parameters.len();
    for (track, instance) in sequence.audio_tracks.iter().zip([target, source]) {
        program
            .track_channels
            .get_mut(&track.id)
            .unwrap()
            .strip
            .pre_fader
            .processors
            .push(instance);
    }
    program.note_routes.push(AudioProcessorNoteRoute {
        id: AudioRouteId::new(),
        source_id,
        output_port_key: "clap.note-output.0".into(),
        target_id,
        input_port_key: target_port.into(),
        enabled: true,
    });
    let mut runtime = AudioProgramRuntime::build_with_processor_resolver_and_resource_grant(
        &sequence,
        &[],
        &TestMedia(None),
        resolver,
        render,
        None,
        AudioRuntimeResourceGrant::new(usize::MAX, usize::MAX, usize::MAX),
    )
    .unwrap();
    let owner = AudioOwnerInstallationSource::new();
    let (registration, verifier) = owner.register().unwrap();
    runtime.bind_native_owner_installation(verifier).unwrap();
    let claim = owner.reserve_install(&registration, None).unwrap();
    let claim = owner.begin_commit(claim).unwrap().commit().unwrap();
    runtime
        .install_native_owner_bindings(&claim, &ExecutionCancellationToken::new())
        .unwrap();
    runtime
        .enter_state(AudioStateEntry {
            epoch: AudioContinuityEpoch::new(1),
            start_sample: 0,
        })
        .unwrap();

    let current_owner = |runtime: &AudioProgramRuntime| {
        use super::native_runtime_owner::{lease_for_processor, Cursors};
        let mut cursors = Cursors::default();
        runtime.visit_continuity_evidence(&mut cursors).expect("actual Runtime cursors");
        let mut matches = cursors
            .processors
            .iter()
            .filter(|processor| processor.occurrence.instance_id == target_id);
        let processor = *matches.next().expect("native processor occurrence");
        assert!(matches.next().is_none(), "ambiguous processor occurrence");
        lease_for_processor(runtime, &cursors, processor)
    };
    let surge_object = if matches!(
        case,
        RoutedExpressionCase::Pressure
            | RoutedExpressionCase::Choke
            | RoutedExpressionCase::ChannelModWheel
            | RoutedExpressionCase::ChannelPitchBend { rescan: true, .. }
    ) {
        Some(runtime.observe_native_owner_object(current_owner(&runtime)).unwrap())
    } else {
        None
    };
    let accept_rescans = |runtime: &mut AudioProgramRuntime, sequence: &mut Sequence, object| {
        super::native_rescan_author::accept_actual_rescans_for_owner(
            runtime,
            sequence,
            &owner,
            object,
            super::native_rescan_author::RescanPolicy {
                max_values: target_parameter_count,
                max_state_bytes: 64 * 1024,
                allow_nonterminal: false,
                max_handoffs: 3,
            },
            current_owner,
        );
    };
    if let Some(object) = surge_object {
        accept_rescans(&mut runtime, &mut sequence, object);
    }
    let channels = render.channel_count();
    let mut pcm = vec![f32::NAN; 2 * render.sample_rate as usize * channels];
    for (index, block) in pcm.chunks_mut(render.max_block_frames * channels).enumerate() {
        let request = AudioRenderRequest {
            transport_activity: Some(TimelineTransportActivity::Playing),
            start_sample: (index * render.max_block_frames) as i64,
            frames: block.len() / channels,
        };
        match runtime.render_into(request, block) {
            Ok(()) => {}
            Err(crate::AudioExecutionError::NativeAuthorPending(hold))
                if surge_object.is_some() =>
            {
                assert_eq!(hold.target.instance, target_id);
                assert!(block.iter().all(|sample| sample.is_nan()));
                accept_rescans(&mut runtime, &mut sequence, surge_object.unwrap());
                runtime.render_into(request, block).unwrap();
            }
            Err(error) => panic!("generated expression at block {index}: {error:?}"),
        }
    }
    assert!(pcm.iter().all(|sample| sample.is_finite()));

    let hertz = |pitch: f64| 440.0 * 2.0_f64.powf((pitch - 69.0) / 12.0);
    // The source emits a +0.5 expression before On at sample 31, then a
    // wildcard +1 and exact +3 at 16131, a reset at 32199 and Off at 48137.
    // Guard intervals accommodate the receiving instrument's envelope.
    let pitch_bend_windows = match case {
        RoutedExpressionCase::ChannelPitchBend { semitones, .. } => Some([
            (3_000..14_000, 60.0, 60.0 + semitones),
            (3_000..14_000, 69.0, 69.0 + semitones),
            (22_000..30_000, 60.0 + semitones, 60.0),
            (22_000..30_000, 69.0 + semitones, 69.0),
            (37_000..46_000, 60.0, 60.0 + semitones),
            (37_000..46_000, 69.0, 69.0 + semitones),
        ]),
        _ => None,
    };
    let windows: &[(std::ops::Range<usize>, f64, f64)] = match case {
        RoutedExpressionCase::ChannelPitchBend { .. } => pitch_bend_windows.as_ref().unwrap(),
        RoutedExpressionCase::UmpOnset => &[
            (3_000..14_000, 60.0 + 323.0 / 512.0, 60.0),
            (19_000..30_000, 61.0 + 323.0 / 512.0, 61.0),
            (35_000..46_000, 60.0 + 323.0 / 512.0, 61.0),
        ],
        RoutedExpressionCase::Tuning => &[
            (3_000..14_000, 60.5, 60.0),
            (19_000..30_000, 63.0, 60.5),
            (35_000..46_000, 60.0, 63.0),
            (3_000..14_000, 69.0, 70.0),
            (19_000..30_000, 70.0, 69.0),
            (35_000..46_000, 69.0, 70.0),
        ],
        RoutedExpressionCase::Pressure => &[
            (3_000..14_000, 60.0, 67.0),
            (22_000..30_000, 67.0, 60.0),
            (37_000..46_000, 60.0, 67.0),
            (3_000..14_000, 69.0, 76.0),
            (22_000..30_000, 69.0, 76.0),
            (37_000..46_000, 69.0, 76.0),
        ],
        RoutedExpressionCase::Choke => &[
            (3_000..14_000, 60.0, 67.0),
            (3_000..14_000, 69.0, 76.0),
            (19_000..30_000, 69.0, 60.0),
        ],
        RoutedExpressionCase::ChannelModWheel => &[
            (3_000..14_000, 60.0, 67.0),
            (3_000..14_000, 69.0, 76.0),
            (22_000..30_000, 67.0, 60.0),
            (22_000..30_000, 76.0, 69.0),
            (37_000..46_000, 60.0, 67.0),
            (37_000..46_000, 69.0, 76.0),
        ],
    };
    for (window, pitch, alternative) in windows.iter().cloned() {
        let held = &pcm[window.start * channels..window.end * channels];
        let power = |frequency: f64| {
            let factor =
                2.0 * (std::f64::consts::TAU * frequency / f64::from(render.sample_rate)).cos();
            let frames = held.len() / channels;
            let (a, b) =
                held.iter().step_by(channels).enumerate().fold((0.0, 0.0), |(a, b), (i, &x)| {
                    let weight =
                        0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / frames as f64).cos();
                    (f64::from(x) * weight + factor * a - b, a)
                });
            a * a + b * b - factor * a * b
        };
        let (expected, other) = (power(hertz(pitch)), power(hertz(alternative)));
        assert!(
            expected > 1e-4 && expected > 16.0 * other,
            "{:?} {target_port} {window:?} MIDI pitch {pitch}: {expected}/{other}",
            render.processing_mode
        );
    }
    if matches!(case, RoutedExpressionCase::Choke) {
        let peak = |range: std::ops::Range<usize>| {
            pcm[range.start * channels..range.end * channels]
                .iter()
                .map(|sample| sample.abs())
                .fold(0.0_f32, f32::max)
        };
        // A direct SDK run of Surge XT's default patch on Apple Silicon
        // returns both Note Ends but retains a short filter/effect decay.
        // Before the later Off, require a 60 dB reduction from the held
        // voice and then near-silence, including this native decay.
        let held = peak(19_000..30_000);
        let tail = peak(37_000..46_000);
        let settled = peak(40_000..46_000);
        assert!(
            held > 0.0 && tail < held * 1e-3 && settled < 1e-5,
            "wildcard Choke held peak {held}, tail {tail}, settled {settled}"
        );
    }
    assert!(pcm[84_000 * channels..].iter().all(|sample| sample.abs() < 1e-5));
}
