use super::*;
use crate::{
    AudioContinuityEpoch, AudioDecodedSource, AudioMediaResolver, AudioProgramRuntime,
    AudioRuntimeResourceGrant, AudioStateEntry, ResolvedAudioSource,
};
use mondrian_core::{
    AssetId, AudioOwnerInstallationSource, AudioSourceComponentId, ExecutionCancellationToken,
    MusicalMeterChange, MusicalTempoChange, MusicalTimeReference, MusicalTimeSignature,
    MusicalTimeline, TimeScale, TimelineTime, TimelineTimeRange, TimelineTransportActivity,
};
use mondrian_timeline::audio::AudioProcessorInstance;
use mondrian_timeline::{Clip, Sequence};

#[test]
#[ignore = "normal Product and owned CLAP sidechain modes 6 and 16"]
fn installed_clap_nested_transport_uses_owning_sequence() {
    nested_transport(true);
}

#[test]
#[ignore = "normal Product and owned VST3 sidechain modes 3 and 9"]
fn installed_vst3_nested_transport_uses_owning_sequence() {
    nested_transport(false);
}

#[test]
#[ignore = "normal Product and owned CLAP sidechain mode 25"]
fn installed_clap_step_tempo_survives_block_boundaries_and_seek() {
    step_tempo_transport(true, false);
}

#[test]
#[ignore = "normal Product and owned VST3 sidechain mode 12"]
fn installed_vst3_step_tempo_survives_block_boundaries_and_seek() {
    step_tempo_transport(false, false);
}

#[test]
#[ignore = "normal Product and owned CLAP sidechain mode 50"]
fn installed_clap_step_meter_survives_block_boundaries_and_seek() {
    step_tempo_transport(true, true);
}

#[test]
#[ignore = "normal Product and owned VST3 sidechain mode 27"]
fn installed_vst3_step_meter_survives_block_boundaries_and_seek() {
    step_tempo_transport(false, true);
}

fn step_tempo_transport(clap: bool, meter_changes: bool) {
    let path =
        |key| PathBuf::from(std::env::var_os(key).expect("current native qualification input"));
    let render = AudioRenderContract {
        sample_rate: 48_000,
        max_block_frames: 8,
        processing_mode: AudioProcessingMode::Offline,
        processor_session_scratch_budget_bytes: 32 * 1024 * 1024,
        ..test_render_contract()
    };
    let (specs, mut processor): (Arc<dyn IsolatedAudioProcessorSpecResolver>, _) = if clap {
        let catalog = DiscoveredClapAudioProcessorSpecResolver::discover(
            path("MONDRIAN_CLAP_TEST_HELPER"),
            [path("MONDRIAN_CLAP_SIDECHAIN_TEST_PLUGIN")],
        )
        .unwrap();
        let mut state = vec![if meter_changes { 50 } else { 25 }];
        state.extend_from_slice(&0.5_f32.to_le_bytes());
        let processor = catalog
            .create_instance("org.mondrian.fixture.sidechain", render, Some(state))
            .unwrap();
        (Arc::new(catalog), processor)
    } else {
        let catalog = DiscoveredVst3AudioProcessorSpecResolver::discover(
            path("MONDRIAN_VST3_TEST_HELPER"),
            [path("MONDRIAN_VST3_SIDECHAIN_TEST_PLUGIN")],
        )
        .unwrap();
        let processor = catalog
            .create_instance(
                &catalog.descriptors()[0].class_id,
                render,
                Some(vst3_sidechain_snapshot(
                    0.5,
                    if meter_changes { 27 } else { 12 },
                )),
            )
            .unwrap();
        (Arc::new(catalog), processor)
    };
    // Use each fixture's restored gain. This test isolates clock delivery
    // from the independently verified parameter queue tests.
    processor.parameters.clear();
    let resolver = IsolatedAudioProcessorResolver::new(specs);
    let rate = i64::from(render.sample_rate);
    let time = |sample| TimelineTime::new(sample, rate).unwrap();
    let duration = |denominator| TimelineTime::new(1, denominator).unwrap();
    let basis = MusicalTimeReference::new(time(9), duration(2)).unwrap();
    let slow = TimelineTime::new(3, 4).unwrap();
    let steps = [
        MusicalTempoChange::new(TimelineTime::new(13, 2 * rate).unwrap(), slow).unwrap(),
        MusicalTempoChange::new(TimelineTime::new(27, 4 * rate).unwrap(), duration(4)).unwrap(),
        MusicalTempoChange::new(time(12), slow).unwrap(),
    ];
    let mut sequence = Sequence::new("step tempo");
    sequence.settings.audio_channel_layout = render.channel_layout;
    let signature = |n, d| MusicalTimeSignature::new(n, d).unwrap();
    let timeline = if meter_changes {
        MusicalTimeline::with_tempo_changes(
            basis.with_time_signature(Some(signature(4, 4))),
            steps.into(),
        )
        .unwrap()
        .with_meter_changes(
            vec![
                MusicalMeterChange { time: steps[1].time(), signature: signature(7, 8) },
                MusicalMeterChange { time: steps[2].time(), signature: signature(5, 4) },
            ]
            .into(),
        )
        .unwrap()
    } else {
        MusicalTimeline::with_tempo_changes(basis, steps.into()).unwrap()
    };
    sequence.audio_program.musical_timeline = Some(timeline);
    insert_processor(&mut sequence, processor);
    sequence
        .add_media_audio_clip(
            sequence.audio_tracks[0].id,
            Clip::new(AssetId::new(), TimelineTime::ZERO, time(32)).unwrap(),
            AudioSourceComponentId::primary(),
        )
        .unwrap();
    let mut runtime = AudioProgramRuntime::build_with_processor_resolver(
        &sequence,
        &[],
        &IndexedMedia,
        &resolver,
        render,
        None,
    )
    .unwrap();
    let latency = runtime.public_output_lookahead_frames();
    assert_eq!(latency, 3);
    let installation = AudioOwnerInstallationSource::new();
    install_runtime(&mut runtime, &installation);
    let seek_windows: [(i64, &[usize]); 4] = [
        (5, &[1_usize, 8][..]),
        (5, &[4, 5][..]),
        (7, &[2, 5][..]),
        (12, &[2][..]),
    ];
    for (epoch, (start, partitions)) in seek_windows.into_iter().enumerate() {
        runtime
            .enter_state(AudioStateEntry {
                epoch: AudioContinuityEpoch::new(epoch as u64 + 1),
                start_sample: start,
            })
            .unwrap();
        let mut position = start;
        for &frames in partitions {
            let mut pcm = vec![f32::NAN; frames * 2];
            runtime
                .render_into(
                    AudioRenderRequest {
                        transport_activity: Some(TimelineTransportActivity::Playing),
                        start_sample: position,
                        frames,
                    },
                    &mut pcm,
                )
                .unwrap();
            for (index, pair) in pcm.chunks_exact(2).enumerate() {
                let sample = position + index as i64;
                let bpm = match sample {
                    ..7 => 120.0,
                    7..12 => 240.0,
                    _ => 80.0,
                };
                let gain = 0.5 + (sample % 251) as f32 / 1024.0 + bpm / 1024.0 + 0.125;
                let expected = 2.0 * media_sample(sample) * gain;
                assert_eq!(
                    *pair,
                    [expected, -0.5 * expected],
                    "sample {sample}, epoch {epoch}"
                );
            }
            position += frames as i64;
        }
    }

    // Both loop ends straddle tempo changes. The fixture checks the SDK's
    // exact beat endpoints and tags the resulting PCM only on cycle callbacks.
    let cycle = mondrian_core::AudioSampleLoop::from_timeline(
        mondrian_core::TimelineTimeRange::new(time(5), time(9)).unwrap(),
        mondrian_core::AudioSampleRate::new(render.sample_rate).unwrap(),
    )
    .unwrap();
    runtime
        .enter_state(AudioStateEntry {
            epoch: AudioContinuityEpoch::new(seek_windows.len() as u64 + 1),
            start_sample: cycle.start().sample(),
        })
        .unwrap();
    let cancellation = ExecutionCancellationToken::new();
    let mut execution = cycle.start().sample();
    for frames in [8, 5, 6, 8] {
        let request = AudioRenderRequest {
            transport_activity: Some(TimelineTransportActivity::Playing),
            start_sample: execution,
            frames,
        };
        let mut pcm = vec![f32::NAN; frames * 2];
        runtime
            .preflight_render_cancellable(request, &cancellation, Some(cycle))
            .unwrap();
        runtime
            .render_into_admitted_cancellable(request, &mut pcm, &cancellation, Some(cycle))
            .unwrap();
        for (index, pair) in pcm.chunks_exact(2).enumerate() {
            let sample = cycle.project_sample(execution + index as i64);
            let bpm = match sample {
                ..7 => 120.0,
                7..12 => 240.0,
                _ => 80.0,
            };
            let gain = 0.5 + (sample % 251) as f32 / 1024.0 + bpm / 1024.0 + 0.25 + 0.125;
            let expected = 2.0 * media_sample(sample) * gain;
            assert_eq!(
                *pair,
                [expected, -0.5 * expected],
                "cycle at sample {sample}"
            );
        }
        execution += frames as i64;
    }
}

fn install_runtime(runtime: &mut AudioProgramRuntime, installation: &AudioOwnerInstallationSource) {
    let (registration, verifier) = installation.register().unwrap();
    runtime.bind_native_owner_installation(verifier).unwrap();
    let claim = installation
        .reserve_install(&registration, None)
        .and_then(|reservation| installation.begin_commit(reservation))
        .unwrap()
        .commit()
        .unwrap();
    runtime
        .install_native_owner_bindings(&claim, &ExecutionCancellationToken::new())
        .unwrap();
}

struct IndexedMedia;

fn media_sample(sample: i64) -> f32 {
    ((sample % 31) - 15) as f32 / 1024.0
}

impl AudioDecodedSource for IndexedMedia {
    fn read_interleaved(
        &self,
        start: i64,
        frames: usize,
        destination: &mut [f32],
        _: &ExecutionCancellationToken,
    ) -> Result<(), String> {
        assert_eq!(destination.len(), frames * 2);
        for (offset, pair) in destination.chunks_exact_mut(2).enumerate() {
            let input = media_sample(start + offset as i64);
            pair.copy_from_slice(&[input, -0.5 * input]);
        }
        Ok(())
    }
}

impl AudioMediaResolver for IndexedMedia {
    fn resolve(
        &self,
        _: AssetId,
        _: AudioSourceComponentId,
        _: u32,
    ) -> Result<ResolvedAudioSource, String> {
        Ok(ResolvedAudioSource::new(
            AudioChannelLayout::Stereo,
            Arc::new(Self),
        ))
    }
}

fn nested_transport(clap: bool) {
    let path =
        |key| PathBuf::from(std::env::var_os(key).expect("current native qualification input"));
    let clap_catalog = clap.then(|| {
        Arc::new(
            DiscoveredClapAudioProcessorSpecResolver::discover(
                path("MONDRIAN_CLAP_TEST_HELPER"),
                [path("MONDRIAN_CLAP_SIDECHAIN_TEST_PLUGIN")],
            )
            .unwrap(),
        )
    });
    let vst_catalog = (!clap).then(|| {
        Arc::new(
            DiscoveredVst3AudioProcessorSpecResolver::discover(
                path("MONDRIAN_VST3_TEST_HELPER"),
                [path("MONDRIAN_VST3_SIDECHAIN_TEST_PLUGIN")],
            )
            .unwrap(),
        )
    });
    let specs: Arc<dyn IsolatedAudioProcessorSpecResolver> = if let Some(catalog) = &clap_catalog {
        catalog.clone()
    } else {
        vst_catalog.as_ref().unwrap().clone()
    };
    let processors = IsolatedAudioProcessorResolver::new(specs);
    let render = AudioRenderContract {
        sample_rate: 48_000,
        processing_mode: AudioProcessingMode::Offline,
        processor_session_scratch_budget_bytes: 32 * 1024 * 1024,
        ..test_render_contract()
    };
    let instance = |has_music| {
        let mut processor = if let Some(catalog) = &clap_catalog {
            let mut state = vec![if has_music { 16 } else { 6 }];
            state.extend_from_slice(&0.5_f32.to_le_bytes());
            catalog
                .create_instance("org.mondrian.fixture.sidechain", render, Some(state))
                .unwrap()
        } else {
            let catalog = vst_catalog.as_ref().unwrap();
            let state = vst3_sidechain_snapshot(0.5, if has_music { 9 } else { 3 });
            catalog
                .create_instance(&catalog.descriptors()[0].class_id, render, Some(state))
                .unwrap()
        };
        processor.parameters.clear();
        processor
    };
    let time = |sample| TimelineTime::new(sample, i64::from(render.sample_rate)).unwrap();
    let reference = MusicalTimeReference::new(time(2), TimelineTime::new(3, 4).unwrap())
        .unwrap()
        .with_time_signature(Some(MusicalTimeSignature::new(7, 8).unwrap()));
    let placement = 19;
    let range = TimelineTimeRange::new(time(placement), time(placement + 24)).unwrap();
    for child_has_music in [true, false] {
        let mut root = Sequence::new("root transport");
        let mut child = Sequence::new("child transport");
        for (sequence, has_music) in [(&mut root, !child_has_music), (&mut child, child_has_music)]
        {
            sequence.settings.audio_channel_layout = render.channel_layout;
            sequence
                .audio_program
                .set_constant_musical_time_reference(has_music.then_some(reference));
            insert_processor(sequence, instance(has_music));
        }
        child
            .add_media_audio_clip(
                child.audio_tracks[0].id,
                Clip::new(AssetId::new(), TimelineTime::ZERO, time(64)).unwrap(),
                AudioSourceComponentId::primary(),
            )
            .unwrap();
        let mut clip =
            Clip::new_nested_sequence(child.id, time(placement), time(24), None).unwrap();
        clip.set_constant_source_time_map(TimelineTime::ZERO, TimeScale::new(3, 2).unwrap())
            .unwrap();
        root.add_nested_audio_clip(
            root.audio_tracks[0].id,
            clip,
            child.audio_program.outputs[0].id,
        )
        .unwrap();
        let sequences = [child];
        let closure =
            crate::compile_audio_dependency_closure(&root, &sequences, None, range).unwrap();
        for prepared in [false, true] {
            let mut runtime = if prepared {
                AudioProgramRuntime::build_from_precompiled_closure_for_range_with_processor_resolver_and_resource_grant(
                    &root, &sequences, &IndexedMedia, &processors, render, None, range, &closure,
                    AudioRuntimeResourceGrant::new(usize::MAX, usize::MAX, usize::MAX),
                )
            } else {
                AudioProgramRuntime::build_with_processor_resolver(
                    &root, &sequences, &IndexedMedia, &processors, render, None,
                )
            }
            .unwrap();
            assert_eq!(runtime.public_output_lookahead_frames(), 3);
            let installation = AudioOwnerInstallationSource::new();
            install_runtime(&mut runtime, &installation);

            for (epoch, offset, partitions) in [(1, 0, [4, 4, 4, 2]), (2, 3, [3, 4, 3, 4])] {
                let mut position = placement + offset;
                runtime
                    .enter_state(AudioStateEntry {
                        epoch: AudioContinuityEpoch::new(epoch),
                        start_sample: position,
                    })
                    .unwrap();
                for frames in partitions {
                    let mut pcm = vec![f32::NAN; frames * 2];
                    runtime
                        .render_into(
                            AudioRenderRequest {
                                transport_activity: Some(TimelineTransportActivity::Playing),
                                start_sample: position,
                                frames,
                            },
                            &mut pcm,
                        )
                        .unwrap();
                    for (index, pair) in pcm.chunks_exact(2).enumerate() {
                        let sample = position + index as i64;
                        let source = (3 * (sample - placement)).div_euclid(2);
                        let child = media_sample(source) * signal_gain(source, child_has_music);
                        let expected = child * signal_gain(sample, !child_has_music);
                        assert!(
                            (pair[0] - expected).abs() <= 2.0e-6
                                && (pair[1] + 0.5 * expected).abs() <= 1.0e-6,
                            "clap={clap} child_has_music={child_has_music} prepared={prepared} \
                             epoch={epoch} root_sample={sample} child_sample={source}: {pair:?} \
                             expected {expected} and {}",
                            -0.5 * expected
                        );
                    }
                    position += frames as i64;
                }
            }
        }
    }
}

fn insert_processor(sequence: &mut Sequence, processor: AudioProcessorInstance) {
    let track = sequence.audio_tracks[0].id;
    sequence
        .audio_program
        .track_channels
        .get_mut(&track)
        .unwrap()
        .strip
        .pre_fader
        .processors
        .push(processor);
}

fn signal_gain(sample: i64, has_music: bool) -> f32 {
    // 7/8 at 80 BPM stays in bar -1 before sample 2 and in bar 0 over the
    // remaining fixture window. Each native fixture validates its own ABI.
    let meter = if has_music {
        80.0 / 1024.0 + if sample < 2 { 0.0 } else { 1.0 / 16.0 }
    } else {
        0.0
    };
    2.0 * (0.5 + (sample % 251) as f32 / 1024.0 + meter + 0.125)
}
