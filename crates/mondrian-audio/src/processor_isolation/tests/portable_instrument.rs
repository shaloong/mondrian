//! Real CLAP/VST3 instruments through the public Note/Runtime/Graph/state paths.
//! Finite PCM/seek/settlement acceptance, not a synth algorithm or RT oracle.

use crate as audio;
use audio::{
    probe_clap_note_processing_offer, probe_clap_plugin_registration,
    probe_vst3_plugin_registration, AudioCompileRequest, AudioContinuityEpoch, AudioExecutionError,
    AudioMediaResolver, AudioProcessingMode, AudioProgramRuntime, AudioRenderContract,
    AudioRenderRequest, AudioRuntimeResourceGrant, AudioStateEntry, ClapMainAudioInput,
    DiscoveredClapAudioProcessorSpecResolver, DiscoveredVst3AudioProcessorSpecResolver,
    IsolatedAudioProcessorResolver, ResolvedAudioSource, Vst3MainAudioInput,
};
use mondrian_core::{
    AssetId, AudioChannelLayout, AudioNoteId, AudioNoteLaneId, AudioOwnerInstallationSource,
    AudioSampleLoop, AudioSampleRate, AudioSourceComponentId, AuthoringList,
    ExecutionCancellationToken, MusicalTimeReference, MusicalTimeSignature,
    NativeChildSettlementRegistrar, TimelineTime, TimelineTimeRange,
};
use mondrian_timeline::audio::{AudioNote, AudioNoteLane, AudioNoteTarget};
use mondrian_timeline::{
    AudioProcessorInstance, AudioProcessorOutputPort, AudioRoute, AudioRouteDestination,
    AudioRouteSource, Sequence,
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use super::super::IsolatedAudioProcessorSpecResolver;
use super::native_child_census::Census;
use super::native_rescan_author::{accept_actual_rescans, RescanPolicy};
use super::native_runtime_owner::{owner, owner_with_session_count, Cursors};

const ID: &str = "org.surge-synth-team.surge-xt";
const BLOCK: usize = 256;
const TOTAL: usize = 16_384;
const ON: i64 = 127;
const OFF: i64 = 8_193;
const SUSTAIN_START: usize = 2_048;
const SUSTAIN_END: usize = 6_144;
const SENTINEL: f32 = f32::from_bits(0x7fc0_5a31);

struct NoMedia(Arc<AtomicUsize>);
impl AudioMediaResolver for NoMedia {
    fn resolve(
        &self,
        _: AssetId,
        _: AudioSourceComponentId,
        _: u32,
    ) -> Result<ResolvedAudioSource, String> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err("instrument-only score must not resolve media".into())
    }
}

struct InstrumentCapture {
    sample_loop: Option<AudioSampleLoop>,
    frames: usize,
    pcm: Vec<f32>,
}

fn run_project(
    sequence: &mut Sequence,
    catalog: Arc<dyn IsolatedAudioProcessorSpecResolver>,
    render: AudioRenderContract,
    starts: &[i64],
    parameter_count: usize,
    block_frames: &[usize],
    mut capture: Option<&mut InstrumentCapture>,
) -> usize {
    assert!(!block_frames.is_empty());
    assert!(block_frames.iter().all(|n| *n > 0 && *n <= render.max_block_frames));
    let media_calls = Arc::new(AtomicUsize::new(0));
    let resolver = IsolatedAudioProcessorResolver::new(catalog);
    let mut runtime = AudioProgramRuntime::build_with_processor_resolver_and_resource_grant(
        sequence,
        &[],
        &NoMedia(media_calls.clone()),
        &resolver,
        render,
        None,
        AudioRuntimeResourceGrant::new(1, 64 * 1024 * 1024, 32 * 1024 * 1024),
    )
    .expect("real instrument Runtime and original validation shutdown");
    let census = Arc::new(Census::default());
    let registrar = NativeChildSettlementRegistrar::try_new(census.clone()).unwrap();
    runtime.bind_native_child_settlement(&registrar).unwrap();
    // Runtime retains its own counted branch for current and future children.
    // Retire the test's root capability before asserting eventual quiescence.
    drop(registrar);
    assert!(
        census.lock().scopes > 0,
        "Runtime retains the settlement domain"
    );
    assert!(
        census.lock().children > 0,
        "actual processing child must be retained"
    );
    let source = AudioOwnerInstallationSource::new();
    let (registration, verifier) = source.register().unwrap();
    runtime.bind_native_owner_installation(verifier).unwrap();
    let claim = source
        .reserve_install(&registration, None)
        .and_then(|r| source.begin_commit(r))
        .unwrap()
        .commit()
        .unwrap();
    let cancel = ExecutionCancellationToken::new();
    assert_eq!(
        runtime.install_native_owner_bindings(&claim, &cancel).unwrap(),
        1
    );
    runtime.validate_native_author_source_closed(&cancel).unwrap();
    let cold = runtime.observe_native_owner_object(owner(&runtime)).unwrap();
    assert_ne!(cold.process_id().get(), std::process::id());
    let reference = sequence.audio_program.musical_time_reference();
    let score = sequence.audio_program.note_lanes.clone();
    let routes = sequence.audio_program.routes.clone();
    let policy = RescanPolicy {
        max_values: parameter_count,
        max_state_bytes: 64 * 1024,
        allow_nonterminal: false,
        max_handoffs: 3,
    };
    let mut frames = 0;
    let sample_loop = capture.as_ref().and_then(|capture| capture.sample_loop);
    let render_frames = capture.as_ref().map_or(TOTAL, |capture| capture.frames);
    for (index, start) in starts.iter().copied().enumerate() {
        runtime.validate_native_author_source_closed(&cancel).unwrap();
        runtime
            .enter_state(AudioStateEntry {
                epoch: AudioContinuityEpoch::new(index as u64 + 1),
                start_sample: start,
            })
            .expect("canonical Note entry/seek, with format-owned reset and identity policy");
        let object = runtime.observe_native_owner_object(owner(&runtime)).unwrap();
        if index == 0 {
            assert_eq!(object, cold, "first Note entry binds the prepared object");
        }
        accept_actual_rescans(&mut runtime, sequence, &source, object, policy);
        // Observe fixed timeline windows independently of request partitions.
        // A one-frame request can legitimately land on a waveform's zero crossing.
        // For the original fixed-block case these are the same windows/threshold.
        let sustain_start = SUSTAIN_START.max(start as usize + 2 * render.max_block_frames);
        assert!(sustain_start < SUSTAIN_END);
        let mut sustain_energy =
            vec![0.0_f64; (SUSTAIN_END - sustain_start).div_ceil(render.max_block_frames)];
        let mut sample = start as usize;
        let mut partition = 0;
        while sample < render_frames {
            let count = block_frames[partition % block_frames.len()].min(render_frames - sample);
            let request = AudioRenderRequest {
                transport_activity: None,
                start_sample: sample as i64,
                frames: count,
            };
            let mut pcm = vec![SENTINEL; count * render.channel_count()];
            let mut before = Cursors::default();
            runtime.visit_continuity_evidence(&mut before).unwrap();
            let render_block = |runtime: &mut AudioProgramRuntime, pcm: &mut [f32]| {
                runtime.preflight_render_cancellable(request, &cancel, sample_loop)?;
                runtime.render_into_admitted_cancellable(request, pcm, &cancel, sample_loop)
            };
            match render_block(&mut runtime, &mut pcm) {
                Ok(()) => {}
                Err(AudioExecutionError::NativeAuthorPending(_)) => {
                    assert!(pcm.iter().all(|v| v.to_bits() == SENTINEL.to_bits()));
                    let mut held = Cursors::default();
                    runtime.visit_continuity_evidence(&mut held).unwrap();
                    assert_eq!(
                        before.sessions, held.sessions,
                        "held request is not consumed"
                    );
                    assert_eq!(before.processors, held.processors);
                    accept_actual_rescans(&mut runtime, sequence, &source, object, policy);
                    render_block(&mut runtime, &mut pcm).expect("same unconsumed PCM request");
                }
                Err(error) => panic!("native Note processing at {sample}: {error:?}"),
            }
            assert!(
                pcm.iter().all(|v| v.is_finite()),
                "no skipped or partial native output"
            );
            for (offset, pair) in pcm.chunks_exact(render.channel_count()).enumerate() {
                if capture.is_none() && sample + offset < ON as usize {
                    assert!(
                        pair.iter().all(|v| *v == 0.0),
                        "no sound before the explicit Note: epoch={index}, entry={start}, sample={}, values={pair:?}", sample + offset
                    );
                }
                if (sustain_start..SUSTAIN_END).contains(&(sample + offset)) {
                    let window = (sample + offset - sustain_start) / render.max_block_frames;
                    sustain_energy[window] +=
                        pair.iter().map(|v| f64::from(*v).powi(2)).sum::<f64>();
                }
            }
            if let Some(capture) = capture.as_mut() {
                capture.pcm.extend(pcm);
            }
            accept_actual_rescans(&mut runtime, sequence, &source, object, policy);
            assert_eq!(
                runtime.observe_native_owner_object(owner(&runtime)).unwrap(),
                object
            );
            frames += count;
            sample += count;
            partition += 1;
        }
        for (window, energy) in sustain_energy.into_iter().enumerate() {
            assert!(
                energy > 1e-12,
                "held Note must reach actual Main PCM in timeline window {}",
                sustain_start + window * render.max_block_frames
            );
        }
        assert_eq!(sequence.audio_program.musical_time_reference(), reference);
        assert_eq!(sequence.audio_program.note_lanes, score);
        assert_eq!(sequence.audio_program.routes, routes);
        assert_eq!(runtime.resource_footprint().media_window_bytes, 0);
    }
    runtime.validate_native_author_source_closed(&cancel).unwrap();
    drop(runtime);
    assert_eq!(media_calls.load(Ordering::SeqCst), 0);
    let ended = census.lock();
    assert!(!ended.unavailable);
    assert_eq!((ended.scopes, ended.children), (0, 0));
    assert!(
        ended.settled > 0,
        "original owners must report actual child settlement"
    );
    frames
}

fn instrument_sequence(
    instance: AudioProcessorInstance,
    port_key: String,
    render: AudioRenderContract,
) -> Sequence {
    instrument_sequence_for_notes(instance, port_key, render, [(ON, OFF)])
}

fn instrument_sequence_for_notes(
    instance: AudioProcessorInstance,
    port_key: String,
    render: AudioRenderContract,
    notes: impl IntoIterator<Item = (i64, i64)>,
) -> Sequence {
    let instance_id = instance.id;
    let mut sequence = Sequence::new("Portable real instrument Note/seek/state");
    sequence.settings.audio_sample_rate = render.sample_rate;
    sequence.settings.audio_channel_layout = render.channel_layout;
    sequence.audio_program.set_constant_musical_time_reference(Some(
        MusicalTimeReference::new(
            TimelineTime::new(-13, 8).unwrap(),
            TimelineTime::new(1, 2).unwrap(),
        )
        .unwrap()
        .with_time_signature(Some(MusicalTimeSignature::new(7, 8).unwrap())),
    ));
    for channel in sequence.audio_program.track_channels.values_mut() {
        channel.strip.input_trim_db = 0.0;
        channel.strip.fader_db = 0.0;
        channel.strip.fader_automation = None;
    }
    for output in sequence.audio_program.outputs.iter_mut() {
        output.strip.input_trim_db = 0.0;
        output.strip.fader_db = 0.0;
        output.strip.fader_automation = None;
    }
    let track = sequence.audio_tracks[0].id;
    sequence
        .audio_program
        .track_channels
        .get_mut(&track)
        .unwrap()
        .strip
        .pre_fader
        .processors
        .push(instance);
    let time = |sample| TimelineTime::new(sample, i64::from(render.sample_rate)).unwrap();
    let notes: Vec<_> = notes.into_iter().collect();
    sequence.audio_program.note_lanes.push(AudioNoteLane {
        schema_version: 1,
        id: AudioNoteLaneId::new(),
        target: AudioNoteTarget {
            track_id: track,
            processor_id: instance_id,
            input_port_key: port_key,
        },
        notes: AuthoringList::from(
            notes
                .iter()
                .map(|&(start, end)| AudioNote {
                    id: AudioNoteId::new(),
                    start: time(start),
                    end: time(end),
                    channel: 0,
                    key: 60,
                    on_velocity: 0.75,
                    off_velocity: 0.25,
                    initial_pressure: None,
                    pressure_points: None,
                    initial_tuning: None,
                    parameter_modulations: None,
                    tuning_points: None,
                })
                .collect::<Vec<_>>(),
        ),
    });
    let output = sequence.audio_program.outputs[0].id;
    sequence.audio_program.routes.clear();
    sequence.audio_program.routes.push(AudioRoute::new(
        AudioRouteSource::ProcessorOutput {
            processor_id: instance_id,
            port: AudioProcessorOutputPort::Main,
        },
        AudioRouteDestination::Output(output),
    ));
    assert!(sequence.audio_program.sidechain_routes.is_empty());
    let compiled =
        audio::compile_audio_program(&sequence, AudioCompileRequest::program(output)).unwrap();
    assert_eq!(compiled.note_lanes.len(), 1);
    let mut scheduled: Vec<_> =
        compiled.note_lanes[0].notes.iter().map(|note| (note.start, note.end)).collect();
    let mut expected: Vec<_> =
        notes.into_iter().map(|(start, end)| (time(start), time(end))).collect();
    scheduled.sort_unstable();
    expected.sort_unstable();
    assert_eq!(scheduled, expected);
    drop(compiled);
    serde_json::from_slice(&serde_json::to_vec(&sequence).unwrap()).unwrap()
}

#[test]
#[ignore = "requires the normal Product and unmodified Clack PolySynth example"]
fn clap_polysynth_wakes_for_each_note_at_the_authored_sample() {
    render_polysynth_boundaries(false, None);
}

#[test]
#[ignore = "requires the normal Product and unmodified Clack PolySynth example"]
fn clap_polysynth_meter_notes_and_volume_share_sample_boundaries() {
    render_polysynth_boundaries(true, None);
}

#[test]
#[ignore = "requires the normal Product and unmodified Clack PolySynth example"]
fn clap_root_notes_mix_with_trimmed_nested_pcm() {
    let start = 112;
    let trim = 11;
    let length = 592;
    let dry = render_polysynth_boundaries(true, None);
    let mixed = render_polysynth_boundaries(true, Some((start, trim, length)));
    for (sample, (dry, mixed)) in dry.into_iter().zip(mixed).enumerate() {
        let sample = sample as i64;
        let backing = if (start..start + length).contains(&sample) {
            (sample - start + trim + 1) as f32
        } else {
            0.0
        };
        assert_eq!(mixed, dry + backing, "mixed PCM at sample {sample}");
    }
}

fn polysynth(
    render: AudioRenderContract,
) -> (
    Arc<DiscoveredClapAudioProcessorSpecResolver>,
    AudioProcessorInstance,
    String,
    usize,
) {
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_CLAP_TEST_HELPER").unwrap());
    let plugin = PathBuf::from(std::env::var_os("MONDRIAN_CLAP_POLYSYNTH").unwrap());
    let catalog = Arc::new(
        DiscoveredClapAudioProcessorSpecResolver::discover(helper.clone(), [plugin.clone()])
            .unwrap(),
    );
    let [descriptor]: [_; 1] = catalog.descriptors().try_into().unwrap();
    assert_eq!(descriptor.plugin_id, "org.rust-audio.clack.polysynth");
    let instance = catalog.create_instance(&descriptor.plugin_id, render, None).unwrap();
    let offer = probe_clap_note_processing_offer(
        &helper,
        &plugin,
        &descriptor.plugin_id,
        render,
        instance.opaque_state.as_ref().map(AsRef::as_ref),
    )
    .unwrap();
    assert_eq!(offer.main_audio_input(), ClapMainAudioInput::Absent);
    let [port] = offer.notes.contract.ports.as_slice() else {
        panic!("expected one real native Note port");
    };
    (
        catalog,
        instance,
        port.port_key.clone(),
        offer.notes.contract.limits.input_events,
    )
}

#[test]
#[ignore = "requires the normal Product and unmodified Clack PolySynth example"]
fn clap_nested_note_clips_chase_and_keep_distinct_native_instances() {
    use mondrian_core::TimeScale;
    use mondrian_timeline::Clip;

    let render = AudioRenderContract {
        channel_layout: AudioChannelLayout::Mono,
        ..render_contract(48_000, 64)
    };
    let (catalog, instance, port_key, input_limit) = polysynth(render);
    let child = instrument_sequence_for_notes(instance, port_key, render, [(12, 111)]);
    let mut dense_child = child.clone();
    // This burst is outside the first child cache block (trim + 64) and
    // inside the second fill driven by the parent's first 64-frame block.
    for _ in 0..=input_limit {
        let lane = &mut dense_child.audio_program.note_lanes[0];
        let mut note = lane.notes[0].clone();
        note.id = AudioNoteId::new();
        note.start = TimelineTime::new(112, i64::from(render.sample_rate)).unwrap();
        note.end = TimelineTime::new(124, i64::from(render.sample_rate)).unwrap();
        lane.notes.push(note);
    }
    let mut root = Sequence::new("Two trimmed placements of one instrument score");
    root.settings.audio_channel_layout = render.channel_layout;
    let track = root.audio_tracks[0].id;
    let time = |sample| TimelineTime::new(sample, i64::from(render.sample_rate)).unwrap();
    let placements = [3_i64, 173];
    let speed = 2;
    let trim = 41;
    let length = 101;
    for position in placements {
        let mut clip =
            Clip::new_nested_sequence(child.id, time(position), time(length), None).unwrap();
        clip.set_constant_source_time_map(time(trim), TimeScale::new(speed, 1).unwrap())
            .unwrap();
        root.add_nested_audio_clip(track, clip, child.audio_program.outputs[0].id)
            .unwrap();
    }
    let resolver = IsolatedAudioProcessorResolver::new(catalog);
    let media_calls = Arc::new(AtomicUsize::new(0));
    let build = |child| {
        AudioProgramRuntime::build_with_processor_resolver_and_resource_grant(
            &root,
            std::slice::from_ref(child),
            &NoMedia(media_calls.clone()),
            &resolver,
            render,
            None,
            AudioRuntimeResourceGrant::new(3, 64 * 1024 * 1024, 32 * 1024 * 1024),
        )
        .unwrap()
    };
    let mut runtime = build(&child);
    assert_eq!(runtime.resource_footprint().runtime_occurrences, 3);
    let entry = AudioStateEntry {
        epoch: AudioContinuityEpoch::new(1),
        start_sample: 0,
    };
    assert!(matches!(
        runtime.enter_state(entry),
        Err(AudioExecutionError::ProcessorHost(
            audio::AudioProcessorHostError::NoteExecutionRefused(_)
        ))
    ));
    let census = Arc::new(Census::default());
    let registrar = NativeChildSettlementRegistrar::try_new(census.clone()).unwrap();
    runtime.bind_native_child_settlement(&registrar).unwrap();
    drop(registrar);
    let cancel = ExecutionCancellationToken::new();
    let install = |runtime: &mut AudioProgramRuntime| {
        let source = AudioOwnerInstallationSource::new();
        let (registration, verifier) = source.register().unwrap();
        runtime.bind_native_owner_installation(verifier).unwrap();
        let claim = source
            .reserve_install(&registration, None)
            .and_then(|r| source.begin_commit(r))
            .unwrap()
            .commit()
            .unwrap();
        assert_eq!(
            runtime.install_native_owner_bindings(&claim, &cancel).unwrap(),
            2
        );
        (source, registration)
    };
    let _installed = install(&mut runtime);
    runtime.enter_state(entry).unwrap();
    let mut pcm = [SENTINEL; 320];
    let mut start = 0;
    for frames in [64, 57, 64, 64, 64, 7] {
        runtime
            .render_into(
                AudioRenderRequest {
                    transport_activity: None,
                    start_sample: start as i64,
                    frames,
                },
                &mut pcm[start..start + frames],
            )
            .unwrap();
        start += frames;
    }
    assert_eq!(start, pcm.len());
    for (sample, actual) in pcm.iter().copied().enumerate() {
        let position = sample as i64;
        let sounding = placements
            .iter()
            .any(|&start| (start..start + (111 - trim) / speed).contains(&position));
        assert!(actual.is_finite(), "unwritten PCM at {sample}");
        assert_eq!(
            actual != 0.0,
            sounding,
            "chase or original Off at sample {sample}"
        );
    }
    let [first, second] = placements.map(|start| start as usize);
    assert_eq!(
        &pcm[first..first + length as usize],
        &pcm[second..second + length as usize]
    );

    let mut cursors = Cursors::default();
    runtime.visit_continuity_evidence(&mut cursors).unwrap();
    assert_eq!((cursors.sessions.len(), cursors.processors.len()), (3, 2));
    let mut processes = Vec::new();
    for processor in cursors.processors {
        let audio::AudioProcessorCursorState::Active { epoch, .. } = processor.state else {
            panic!("nested Note owner must be active");
        };
        let lease = runtime
            .native_owner_lease(audio::AudioNativeProcessorAddress {
                root: cursors.sessions[0].identity,
                local: processor.identity,
                occurrence: processor.occurrence,
                epoch: Some(epoch),
            })
            .unwrap();
        processes.push(runtime.observe_native_owner_object(lease).unwrap().process_id());
    }
    assert_ne!(processes[0], processes[1]);
    assert_eq!(media_calls.load(Ordering::SeqCst), 0);
    runtime.validate_native_author_source_closed(&cancel).unwrap();
    drop(runtime);
    let settled = census.lock();
    assert!(!settled.unavailable);
    assert_eq!(
        (settled.scopes, settled.children, settled.settled),
        (0, 0, 2)
    );
    drop(settled);

    let mut looped = build(&child);
    let registrar = NativeChildSettlementRegistrar::try_new(census.clone()).unwrap();
    looped.bind_native_child_settlement(&registrar).unwrap();
    drop(registrar);
    let _loop_installation = install(&mut looped);
    looped.enter_state(entry).unwrap();
    let cycle = 40;
    let range = AudioSampleLoop::from_timeline(
        TimelineTimeRange::new(TimelineTime::ZERO, time(cycle)).unwrap(),
        AudioSampleRate::new(render.sample_rate).unwrap(),
    )
    .unwrap();
    let mut first_object = None;
    for start_sample in [0, cycle, 2 * cycle] {
        let request = AudioRenderRequest {
            transport_activity: None,
            start_sample,
            frames: cycle as usize,
        };
        let mut pcm = vec![SENTINEL; request.frames];
        looped.preflight_render_cancellable(request, &cancel, Some(range)).unwrap();
        looped
            .render_into_admitted_cancellable(request, &mut pcm, &cancel, Some(range))
            .unwrap();
        for (frame, value) in pcm.into_iter().enumerate() {
            let sounding =
                (placements[0]..placements[0] + (111 - trim) / speed).contains(&(frame as i64));
            assert!(value.is_finite());
            assert_eq!(
                value != 0.0,
                sounding,
                "retimed Note at parent {start_sample}+{frame}"
            );
        }
        let mut cursors = Cursors::default();
        looped.visit_continuity_evidence(&mut cursors).unwrap();
        let mut active = cursors.processors.into_iter().filter_map(|processor| {
            let audio::AudioProcessorCursorState::Active { epoch, .. } = processor.state else {
                return None;
            };
            Some((processor, epoch))
        });
        let (processor, epoch) = active.next().expect("first tracked placement must sound");
        assert!(
            active.next().is_none(),
            "the second placement is outside the loop"
        );
        let lease = looped
            .native_owner_lease(audio::AudioNativeProcessorAddress {
                root: cursors.sessions[0].identity,
                local: processor.identity,
                occurrence: processor.occurrence,
                epoch: Some(epoch),
            })
            .unwrap();
        let identity = (epoch, looped.observe_native_owner_object(lease).unwrap());
        assert_eq!(*first_object.get_or_insert(identity), identity);
    }
    drop(looped);
    let settled = census.lock();
    assert!(!settled.unavailable);
    assert_eq!(
        (settled.scopes, settled.children, settled.settled),
        (0, 0, 4)
    );
    drop(settled);

    let mut dense = build(&dense_child);
    let _installed = install(&mut dense);
    dense.enter_state(entry).unwrap();
    let mut before = Cursors::default();
    dense.visit_continuity_evidence(&mut before).unwrap();
    let mut untouched = [SENTINEL; 64];
    assert!(matches!(
        dense.render_into(
            AudioRenderRequest {
                transport_activity: None,
                start_sample: 0,
                frames: untouched.len()
            },
            &mut untouched,
        ),
        Err(AudioExecutionError::ProcessorHost(
            audio::AudioProcessorHostError::NoteExecutionRefused("Note input event capacity")
        ))
    ));
    assert!(untouched.iter().all(|sample| sample.to_bits() == SENTINEL.to_bits()));
    let mut after = Cursors::default();
    dense.visit_continuity_evidence(&mut after).unwrap();
    assert_eq!(before.sessions, after.sessions);
    assert_eq!(before.processors, after.processors);
}

fn render_polysynth_boundaries(
    meter_and_gain: bool,
    backing: Option<(i64, i64, i64)>,
) -> [f32; 896] {
    use mondrian_core::{
        AutomationSegmentInterpolation, ExactAutomationCurve, ExactAutomationKeyframe,
        MusicalMeterChange, MusicalTimeline, ParameterId,
    };
    let render = AudioRenderContract {
        channel_layout: AudioChannelLayout::Mono,
        ..render_contract(48_000, 64)
    };
    let (catalog, mut instance, port_key, _) = polysynth(render);
    let notes = [(143, 347), (521, 719)];
    let (on, off) = notes[0];
    let unmute = on + 8;
    let rate = i64::from(render.sample_rate);
    if meter_and_gain {
        let mut volume =
            ExactAutomationCurve::new(ParameterId::new_static("clap.param.1"), 0.5).unwrap();
        for (sample, gain) in [(on, 0.0), (unmute, 0.5), (off, 1.0)] {
            let mut key =
                ExactAutomationKeyframe::linear(TimelineTime::new(sample, rate).unwrap(), gain);
            key.interpolation_to_next = AutomationSegmentInterpolation::Hold;
            volume.set_keyframe(key).unwrap();
        }
        instance.set_parameter_automation(volume).unwrap();
    }
    let mut sequence = instrument_sequence_for_notes(instance, port_key, render, notes);
    if meter_and_gain {
        let basis = sequence.audio_program.musical_time_reference().unwrap();
        sequence.audio_program.musical_timeline = Some(
            MusicalTimeline::from(basis)
                .with_meter_changes(
                    vec![
                        MusicalMeterChange {
                            time: TimelineTime::new(2 * on - 1, 2 * rate).unwrap(),
                            signature: MusicalTimeSignature::new(5, 8).unwrap(),
                        },
                        MusicalMeterChange {
                            time: TimelineTime::new(off, rate).unwrap(),
                            signature: MusicalTimeSignature::new(3, 4).unwrap(),
                        },
                    ]
                    .into(),
                )
                .unwrap(),
        );
    }
    let mut children = Vec::new();
    if let Some((start, trim, length)) = backing {
        use mondrian_core::TimeScale;
        use mondrian_timeline::Clip;

        let time = |samples| TimelineTime::new(samples, rate).unwrap();
        let child = crate::tests::sequence_with_audio_clip();
        let track_id = sequence.add_audio_track();
        let mut clip =
            Clip::new_nested_sequence(child.id, time(start), time(length), None).unwrap();
        clip.set_constant_source_time_map(time(trim), TimeScale::new(1, 1).unwrap())
            .unwrap();
        sequence
            .add_nested_audio_clip(track_id, clip, child.audio_program.outputs[0].id)
            .unwrap();
        children.push(child);
    }
    let resolver = IsolatedAudioProcessorResolver::new(catalog);
    let media_calls = Arc::new(AtomicUsize::new(0));
    let no_media = NoMedia(media_calls.clone());
    let media: &dyn AudioMediaResolver = if backing.is_some() {
        &crate::tests::RampResolver
    } else {
        &no_media
    };
    let mut runtime = AudioProgramRuntime::build_with_processor_resolver_and_resource_grant(
        &sequence,
        &children,
        media,
        &resolver,
        render,
        None,
        AudioRuntimeResourceGrant::new(1 + children.len(), 64 * 1024 * 1024, 32 * 1024 * 1024),
    )
    .unwrap();
    assert_eq!(
        runtime.resource_footprint().runtime_occurrences,
        1 + children.len()
    );
    let census = Arc::new(Census::default());
    let registrar = NativeChildSettlementRegistrar::try_new(census.clone()).unwrap();
    runtime.bind_native_child_settlement(&registrar).unwrap();
    drop(registrar);
    let source = AudioOwnerInstallationSource::new();
    let (registration, verifier) = source.register().unwrap();
    runtime.bind_native_owner_installation(verifier).unwrap();
    let claim = source
        .reserve_install(&registration, None)
        .and_then(|r| source.begin_commit(r))
        .unwrap()
        .commit()
        .unwrap();
    let cancel = ExecutionCancellationToken::new();
    assert_eq!(
        runtime.install_native_owner_bindings(&claim, &cancel).unwrap(),
        1
    );
    runtime
        .enter_state(AudioStateEntry {
            epoch: AudioContinuityEpoch::new(1),
            start_sample: 0,
        })
        .unwrap();
    let native = runtime
        .observe_native_owner_object(owner_with_session_count(&runtime, 1 + children.len()))
        .unwrap();
    assert_ne!(native.process_id().get(), std::process::id());
    let mut pcm = [SENTINEL; 896];
    let mut start = 0;
    for frames in [47, 64, 31].into_iter().cycle() {
        let frames = frames.min(pcm.len() - start);
        if frames == 0 {
            break;
        }
        runtime
            .render_into(
                AudioRenderRequest {
                    transport_activity: None,
                    start_sample: start as i64,
                    frames,
                },
                &mut pcm[start..start + frames],
            )
            .unwrap();
        start += frames;
    }
    if backing.is_none() {
        for (sample, value) in pcm.into_iter().enumerate() {
            let position = sample as i64;
            let sounding = notes.iter().any(|&(on, off)| (on..off).contains(&position))
                && !(meter_and_gain && (on..unmute).contains(&position));
            assert!(value.is_finite(), "sample {sample} missing");
            assert_eq!(
                value != 0.0,
                sounding,
                "sample {sample} at a native Note boundary"
            );
        }
    }
    assert_eq!(
        runtime
            .observe_native_owner_object(owner_with_session_count(&runtime, 1 + children.len()))
            .unwrap(),
        native
    );
    assert_eq!(media_calls.load(Ordering::SeqCst), 0);
    runtime.validate_native_author_source_closed(&cancel).unwrap();
    drop(runtime);
    let settled = census.lock();
    assert!(!settled.unavailable);
    assert_eq!(
        (settled.scopes, settled.children, settled.settled),
        (0, 0, 1)
    );
    pcm
}

#[test]
#[ignore = "requires current Product and owned CLAP NoteGate native library"]
fn clap_retained_restart_chases_spanning_note_and_delivers_original_off() {
    verify_clap_note_restart("org.mondrian.fixture.note-gate.retained-restart", Ok(1.0));
}

#[test]
#[ignore = "requires current Product and owned CLAP NoteGate native library"]
fn clap_retained_restart_rejects_removal_of_an_authored_note_port() {
    verify_clap_note_restart(
        "org.mondrian.fixture.note-gate.removes-note-input",
        Err(&[(0x8000_0017, 0)]),
    );
}

#[test]
#[ignore = "requires current Product and owned CLAP NoteGate native library"]
fn clap_retained_restart_moves_native_index_without_changing_authored_port() {
    // The fixture doubles the voice weight on native input 1.
    verify_clap_note_restart(
        "org.mondrian.fixture.note-gate.reorders-note-inputs",
        Ok(2.0),
    );
}

#[test]
#[ignore = "requires current Product and owned CLAP NoteGate native library"]
fn clap_retained_restart_repacks_audio_and_reorders_notes_in_one_worker() {
    verify_clap_note_restart(
        "org.mondrian.fixture.note-gate.repacks-note-and-audio",
        Ok(2.0),
    );
}

#[test]
#[ignore = "requires current Product and owned CLAP NoteGate native library"]
fn clap_retained_restart_inserts_mpe_only_input_without_losing_authored_note() {
    verify_clap_note_restart("org.mondrian.fixture.note-gate.inserts-mpe-input", Ok(2.0));
}

#[test]
#[ignore = "requires current Product and owned CLAP NoteGate native library"]
fn clap_retained_restart_reports_a_new_executable_note_input_before_activation() {
    verify_clap_note_restart(
        "org.mondrian.fixture.note-gate.inserts-clap-note-input",
        Err(&[(0x8000_0017, 0), (0, 1)]),
    );
    verify_clap_note_restart_score(
        "org.mondrian.fixture.note-gate.inserts-clap-note-input",
        Err(&[(0x8000_0017, 0), (0, 1)]),
        None,
        RestartVerification::Automatic,
    );
}

#[test]
#[ignore = "requires current Product and owned CLAP NoteGate native library"]
fn clap_retained_restart_installs_added_note_and_pcm_ports_together() {
    verify_clap_note_restart(
        "org.mondrian.fixture.note-gate.inserts-note-and-audio",
        Ok(2.0),
    );
}

#[test]
#[ignore = "requires current Product and owned CLAP NoteGate native library"]
fn clap_retained_restart_removes_note_end_capacity_while_repacking_pcm() {
    verify_clap_note_restart_score(
        "org.mondrian.fixture.note-gate.shrinks-note-ends-and-adds-audio",
        Ok(1.0),
        Some(Midi1ReplacementScore::Adjacent),
        RestartVerification::Automatic,
    );
}

#[test]
#[ignore = "requires current Product and owned CLAP NoteGate native library"]
fn clap_retained_restart_adds_note_end_capacity_while_repacking_pcm() {
    verify_clap_note_restart(
        "org.mondrian.fixture.note-gate.grows-note-ends-and-adds-audio",
        Ok(1.0),
    );
}

#[test]
#[ignore = "requires current Product and owned CLAP NoteGate native library"]
fn clap_retained_restart_resizes_note_end_capacity_with_installed_pcm() {
    verify_clap_note_restart_score(
        "org.mondrian.fixture.note-gate.shrinks-note-ends",
        Ok(1.0),
        Some(Midi1ReplacementScore::Adjacent),
        RestartVerification::Reopen,
    );
    verify_clap_note_restart_score(
        "org.mondrian.fixture.note-gate.grows-note-ends",
        Ok(1.0),
        None,
        RestartVerification::Reopen,
    );
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Midi1ReplacementScore {
    Overlapping,
    Adjacent,
}

#[test]
#[ignore = "requires current Product and owned CLAP NoteGate native library"]
fn clap_retained_restart_checks_key_overlap_when_input_switches_to_midi1() {
    for score in [
        Midi1ReplacementScore::Overlapping,
        Midi1ReplacementScore::Adjacent,
    ] {
        verify_clap_note_restart_score(
            "org.mondrian.fixture.note-gate.switches-note-to-midi1",
            Err(&[(0, 0), (0x8000_0017, 1)]),
            Some(score),
            RestartVerification::Manual,
        );
    }
}

#[test]
#[ignore = "requires current Product and owned CLAP NoteGate native library"]
fn clap_dirty_note_restart_publishes_configuration_before_reopen() {
    verify_clap_note_restart_score(
        "org.mondrian.fixture.note-gate.grows-note-ends",
        Ok(1.0),
        None,
        RestartVerification::AuthorReopen,
    );
}

fn verify_clap_note_restart(plugin_id: &str, expected_restart: Result<f32, &[(u32, u16)]>) {
    verify_clap_note_restart_score(
        plugin_id,
        expected_restart,
        None,
        RestartVerification::Manual,
    );
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RestartVerification {
    Manual,
    Automatic,
    Reopen,
    AuthorReopen,
}

fn state_for_topology_change(restart_after_frames: u32) -> Vec<u8> {
    let mut state = b"MNR2".to_vec();
    state.extend_from_slice(&1.0_f64.to_le_bytes());
    state.extend_from_slice(&0_u32.to_le_bytes());
    state.extend_from_slice(&restart_after_frames.to_le_bytes());
    state.push(0);
    state
}

fn verify_clap_note_restart_score(
    plugin_id: &str,
    expected_restart: Result<f32, &[(u32, u16)]>,
    midi1_score: Option<Midi1ReplacementScore>,
    verification: RestartVerification,
) {
    use crate::AudioNoteCompletionPolicy::{NativeEnd, SuccessfulKeyOffBlock};
    const BLOCK: usize = 4;
    // Cross the threshold in the third block. The default restarts after two.
    let requested_restart = 9_u32;
    let resume = i64::from(requested_restart.next_multiple_of(BLOCK as u32));
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_CLAP_TEST_HELPER").unwrap());
    let plugin = PathBuf::from(std::env::var_os("MONDRIAN_CLAP_NOTE_RESTART_PLUGIN").unwrap());
    let catalog = Arc::new(
        DiscoveredClapAudioProcessorSpecResolver::discover(helper.clone(), [plugin.clone()])
            .unwrap(),
    );
    let render = AudioRenderContract {
        channel_layout: AudioChannelLayout::Mono,
        ..render_contract(48_000, BLOCK)
    };
    let mut state = state_for_topology_change(requested_restart);
    if verification == RestartVerification::AuthorReopen {
        state[20] = 2;
    }
    let instance = catalog.create_instance(plugin_id, render, Some(state)).unwrap();
    let offer = probe_clap_note_processing_offer(
        &helper,
        &plugin,
        plugin_id,
        render,
        instance.opaque_state.as_ref().map(AsRef::as_ref),
    )
    .unwrap();
    let port = offer.notes.contract.ports.first().unwrap().port_key.clone();
    let off = if midi1_score.is_some() {
        resume + BLOCK as i64 + 3
    } else {
        resume + 3
    };
    let second = midi1_score.map(|score| {
        (
            if score == Midi1ReplacementScore::Overlapping {
                off - 1
            } else {
                off
            },
            off + 3,
        )
    });
    let mut sequence =
        instrument_sequence_for_notes(instance, port, render, [(1, off)].into_iter().chain(second));
    let resolver = IsolatedAudioProcessorResolver::new(catalog);
    let media = NoMedia(Arc::new(AtomicUsize::new(0)));
    let mut runtime = AudioProgramRuntime::build_with_processor_resolver_and_resource_grant(
        &sequence,
        &[],
        &media,
        &resolver,
        render,
        None,
        // Reprepare admits both the live and prospective Session before retirement.
        AudioRuntimeResourceGrant::new(1, 128 * 1024 * 1024, 32 * 1024 * 1024),
    )
    .unwrap();
    assert_eq!(runtime.public_output_lookahead_frames(), 0);
    let census = Arc::new(Census::default());
    let registrar = NativeChildSettlementRegistrar::try_new(census.clone()).unwrap();
    runtime.bind_native_child_settlement(&registrar).unwrap();
    drop(registrar);
    let source = AudioOwnerInstallationSource::new();
    let (registration, verifier) = source.register().unwrap();
    runtime.bind_native_owner_installation(verifier.clone()).unwrap();
    let claim = source
        .reserve_install(&registration, None)
        .and_then(|r| source.begin_commit(r))
        .unwrap()
        .commit()
        .unwrap();
    let cancel = ExecutionCancellationToken::new();
    assert_eq!(
        runtime.install_native_owner_bindings(&claim, &cancel).unwrap(),
        1
    );
    runtime
        .enter_state(AudioStateEntry {
            epoch: AudioContinuityEpoch::new(1),
            start_sample: 0,
        })
        .unwrap();
    let before = owner(&runtime);
    let native = runtime.observe_native_owner_object(before).unwrap();
    assert_ne!(native.process_id().get(), std::process::id());
    let block = |start_sample| AudioRenderRequest {
        transport_activity: None,
        start_sample,
        frames: BLOCK,
    };
    let mut pcm = [SENTINEL; BLOCK];
    let velocity = (0.75_f64 * 127.0).round() / 127.0;
    let held = if offer.notes.contract.ports[0].completion == SuccessfulKeyOffBlock {
        ((1.0 + velocity) / 32.0) as f32
    } else {
        1.75_f32 / 32.0
    };
    runtime.render_into(block(0), &mut pcm).unwrap();
    assert_eq!(pcm, [0.0, held, held, held]);
    for start in (BLOCK as i64..resume).step_by(BLOCK) {
        runtime.render_into(block(start), &mut pcm).unwrap();
        assert_eq!(pcm, [held; BLOCK]);
    }
    pcm.fill(SENTINEL);
    let Err(AudioExecutionError::ReprepareRequired(ticket)) =
        runtime.render_into(block(resume), &mut pcm)
    else {
        panic!("expected the actual native request_restart");
    };
    assert!(pcm.iter().all(|sample| sample.to_bits() == SENTINEL.to_bits()));
    let operation = if expected_restart.is_err() && verification == RestartVerification::Manual {
        runtime.service_native_reprepare(ticket, &cancel)
    } else {
        runtime.service_pending_native_reprepare(ticket.product_notice(), &cancel)
    };
    let finish = |mut runtime: AudioProgramRuntime| {
        assert_eq!(media.0.load(Ordering::SeqCst), 0);
        runtime.validate_native_author_source_closed(&cancel).unwrap();
        drop(runtime);
        let settled = census.lock();
        assert!(!settled.unavailable);
        assert_eq!(
            (settled.scopes, settled.children, settled.settled),
            (0, 0, 1)
        );
    };
    let (operation, resumed_port_weight) = if let Err(expected_ports) = expected_restart
        && verification == RestartVerification::Manual
    {
        let error = operation.unwrap_err();
        let previously_bound = offer.notes.contract.ports.first().unwrap().native_id;
        let lane_id = sequence.audio_program.note_lanes[0].id;
        if midi1_score == Some(Midi1ReplacementScore::Overlapping) {
            assert!(
                matches!(&error, crate::NativeAudioReprepareError::Compile(reason)
                    if reason.to_string().contains("overlapping Notes")),
                "expected exact MIDI 1 score refusal, got {error:?}"
            );
        } else if expected_ports.iter().any(|&(id, _)| id == previously_bound) {
            assert!(
                matches!(
                    error,
                    crate::NativeAudioReprepareError::ClapNoteInputChangeRequired
                ),
                "expected replacement admission, got {error:?}"
            );
        } else {
            assert!(
                matches!(error, crate::NativeAudioReprepareError::ClapNoteInputRemoved {
                    lane, native_id,
                } if lane == lane_id && native_id == previously_bound),
                "expected exact missing author binding, got {error:?}"
            );
        }
        let proposal = runtime.native_reprepare_clap_note_input_proposal(ticket).unwrap();
        let ports = proposal
            .ports()
            .map(|port| {
                let policy = if midi1_score.is_some() && port.native_id == previously_bound {
                    SuccessfulKeyOffBlock
                } else {
                    NativeEnd
                };
                assert_eq!(port.completion, policy);
                (port.native_id, port.native_index)
            })
            .collect::<Vec<_>>();
        assert_eq!(ports, expected_ports);
        let new_contract = runtime.native_reprepare_clap_note_input_contract(ticket);
        if midi1_score == Some(Midi1ReplacementScore::Overlapping)
            || !expected_ports.iter().any(|&(id, _)| id == previously_bound)
        {
            assert!(new_contract.is_err());
        } else {
            let contract = new_contract.expect("admitted replacement contract");
            assert_eq!(contract.ports.len(), expected_ports.len());
            assert_eq!(contract.limits, offer.notes.contract.limits);
            for (prepared, observed) in contract.ports.iter().zip(proposal.ports()) {
                assert_eq!(prepared.native_id, observed.native_id);
                assert_eq!(prepared.native_index, observed.native_index);
                assert_eq!(prepared.completion, observed.completion);
            }
            let retained =
                contract.ports.iter().find(|port| port.native_id == previously_bound).unwrap();
            assert_eq!(
                retained.port_key,
                sequence.audio_program.note_lanes[0].target.input_port_key
            );
        }
        let original = *proposal;
        let audio = runtime.native_reprepare_audio_port_proposal(ticket);
        if expected_ports.iter().any(|&(id, _)| id == previously_bound) {
            assert!(
                audio.is_err(),
                "the Note-only fixture retained its PCM roster"
            );
        } else {
            let audio = audio.expect("removed Note input also changes PCM outputs");
            assert_eq!(audio.control_token, original.control_token);
            assert_eq!(audio.observed_cohort, original.observed_cohort);
            assert_eq!(audio.auxiliary_outputs().len(), 1);
        }
        let stage = runtime.stage_native_reprepare_clap_note_inputs(ticket, &cancel);
        if midi1_score == Some(Midi1ReplacementScore::Overlapping)
            || !expected_ports.iter().any(|&(id, _)| id == previously_bound)
        {
            assert!(stage.is_err(), "invalid score cannot reserve child storage");
        } else {
            let actual = stage.expect("same stopped child admitted the replacement binding");
            assert!(actual > 0 && actual <= 3 * original.contract_storage_bound().unwrap());
            assert!(runtime.stage_native_reprepare_clap_note_inputs(ticket, &cancel).is_err());
        }
        assert_eq!(
            runtime.repeat_stopped_note_service_for_test(ticket).unwrap(),
            crate::NativeConfigurationControlOutcome::CapabilityRefused(
                crate::NativeConfigurationRefusal::AwaitingInstallation,
            ),
        );
        assert_eq!(
            runtime.native_reprepare_clap_note_input_proposal(ticket).unwrap(),
            &original
        );
        let capture = runtime.capture_native_reprepare_clap_note_inputs(ticket, &cancel);
        verifier.validate(&claim).unwrap();
        assert!(runtime.render_into(block(resume), &mut pcm).is_err());
        assert!(pcm.iter().all(|sample| sample.to_bits() == SENTINEL.to_bits()));
        if midi1_score == Some(Midi1ReplacementScore::Overlapping)
            || !expected_ports.iter().any(|&(id, _)| id == previously_bound)
        {
            assert!(
                capture.is_err(),
                "a refused Note contract cannot reactivate"
            );
            finish(runtime);
            return;
        }
        let captured = capture.expect("same stopped child captures the admitted config");
        assert!(runtime.native_reprepare_configuration(&captured).unwrap().starts_with(b"MNR2"));
        assert!(runtime.capture_native_reprepare_clap_note_inputs(ticket, &cancel).is_err());
        let weight = if midi1_score.is_some() { 1.0 } else { 2.0 };
        (captured, weight)
    } else {
        (operation.unwrap(), expected_restart.unwrap_or(2.0))
    };
    let captured_state = (verification == RestartVerification::Reopen)
        .then(|| runtime.native_reprepare_configuration(&operation).unwrap().to_vec());
    runtime
        .prepare_native_reprepare_plan(&operation, verifier.clone(), &cancel)
        .unwrap();
    let mut authorization = source
        .authorize_runtime_installation(
            source.reserve_install(&registration, Some(&claim)).unwrap(),
        )
        .unwrap();
    let receipt = runtime
        .install_native_reprepare_plan(&operation, &mut authorization, &cancel)
        .unwrap();
    verifier.validate(receipt.claim()).unwrap();
    assert_ne!(receipt.identity(), before.address().root);
    runtime.finish_native_reprepare_retirement(receipt.retire()).unwrap();
    let entry = AudioStateEntry {
        epoch: AudioContinuityEpoch::new(2),
        start_sample: resume,
    };
    runtime.enter_state(entry).unwrap();
    let after = owner(&runtime);
    assert_ne!(after.binding(), before.binding());
    assert_eq!(runtime.observe_native_owner_object(after).unwrap(), native);
    if verification == RestartVerification::AuthorReopen {
        pcm.fill(SENTINEL);
        let Err(AudioExecutionError::NativeAuthorPending(hold)) =
            runtime.render_into(block(resume), &mut pcm)
        else {
            panic!("the new configuration must retain dirty state before first DSP");
        };
        assert_eq!(hold.target, after.editor_target());
        assert!(pcm.iter().all(|sample| sample.to_bits() == SENTINEL.to_bits()));
        let (handoffs, rescans) = accept_actual_rescans(
            &mut runtime,
            &mut sequence,
            &source,
            native,
            RescanPolicy {
                max_values: 0,
                max_state_bytes: 64,
                allow_nonterminal: false,
                max_handoffs: 1,
            },
        );
        assert_eq!(
            (handoffs, rescans),
            (1, 0),
            "one plugin-origin coherent state publication"
        );
    }
    runtime.render_into(block(resume), &mut pcm).unwrap();
    let resumed = if midi1_score.is_some() {
        // Raw MIDI 1 carries a 7-bit velocity; use its exact decoded sample.
        ((1.0 + velocity) / 64.0) as f32
    } else {
        (1.75_f32 / 32.0) * 0.5 * resumed_port_weight
    };
    assert_eq!(
        pcm, [resumed; BLOCK],
        "one chased voice at the new continuity boundary"
    );
    if midi1_score.is_none() {
        runtime.render_into(block(resume + BLOCK as i64), &mut pcm).unwrap();
        assert_eq!(pcm, [resumed * 0.75, resumed * 0.5, resumed * 0.25, 0.0]);
        runtime.render_into(block(resume + 2 * BLOCK as i64), &mut pcm).unwrap();
        assert_eq!(
            pcm, [0.0; BLOCK],
            "the exact Off and native End settle the voice"
        );
    }
    finish(runtime);

    if verification == RestartVerification::AuthorReopen {
        let target = &sequence.audio_program.note_lanes[0].target;
        let channel = &sequence.audio_program.track_channels[&target.track_id];
        let mut expected = state_for_topology_change(requested_restart);
        expected[20] = 1;
        let durable = channel.strip.pre_fader.processors[0].opaque_state.as_ref().unwrap();
        assert_eq!(durable.as_slice(), expected);
        verify_reopened_note_restart(sequence, None, &resolver, render, resume, resumed);
    } else if let Some(state) = captured_state {
        verify_reopened_note_restart(sequence, Some(state), &resolver, render, resume, resumed);
    }
}

fn verify_reopened_note_restart(
    mut sequence: Sequence,
    captured_state: Option<Vec<u8>>,
    resolver: &IsolatedAudioProcessorResolver,
    render: AudioRenderContract,
    resume: i64,
    resumed: f32,
) {
    let score = sequence.audio_program.note_lanes.clone();
    if let Some(captured_state) = captured_state {
        let target = &score[0].target;
        let channel = sequence.audio_program.track_channels.get_mut(&target.track_id).unwrap();
        let processor = channel
            .strip
            .pre_fader
            .processors
            .iter_mut()
            .find(|processor| processor.id == target.processor_id)
            .unwrap();
        processor.opaque_state = Some(captured_state.into());
    }
    let reloaded: Sequence =
        serde_json::from_slice(&serde_json::to_vec(&sequence).unwrap()).unwrap();
    assert_eq!(reloaded.audio_program.note_lanes, score);
    assert_eq!(reloaded.audio_program.routes, sequence.audio_program.routes);

    let media = NoMedia(Arc::new(AtomicUsize::new(0)));
    let census = Arc::new(Census::default());
    let registrar = NativeChildSettlementRegistrar::try_new(census.clone()).unwrap();
    let mut runtime = AudioProgramRuntime::build_observing_native_child_settlement(
        &reloaded,
        &[],
        &media,
        resolver,
        render,
        AudioCompileRequest::program(reloaded.audio_program.outputs[0].id),
        AudioRuntimeResourceGrant::new(1, 64 * 1024 * 1024, 32 * 1024 * 1024),
        Some(&registrar),
    )
    .unwrap();
    drop(registrar);
    assert!(census.lock().children > 0, "actual cold processing child");
    let source = AudioOwnerInstallationSource::new();
    let (registration, verifier) = source.register().unwrap();
    runtime.bind_native_owner_installation(verifier).unwrap();
    let claim = source
        .reserve_install(&registration, None)
        .and_then(|reservation| source.begin_commit(reservation))
        .unwrap()
        .commit()
        .unwrap();
    let cancel = ExecutionCancellationToken::new();
    assert_eq!(
        runtime.install_native_owner_bindings(&claim, &cancel).unwrap(),
        1
    );
    let frames = render.max_block_frames;
    let mut pcm = vec![SENTINEL; frames];
    for (index, start_sample) in [0, resume].into_iter().enumerate() {
        runtime
            .enter_state(AudioStateEntry {
                epoch: AudioContinuityEpoch::new(index as u64 + 1),
                start_sample,
            })
            .unwrap();
        runtime
            .render_into(
                AudioRenderRequest { transport_activity: None, start_sample, frames },
                &mut pcm,
            )
            .unwrap();
        if start_sample == 0 {
            assert_eq!(pcm[0], 0.0);
            assert!(
                pcm[1..].iter().all(|&sample| sample == resumed),
                "cold PCM {pcm:?}, expected {resumed}"
            );
        } else {
            assert!(
                pcm.iter().all(|&sample| sample == resumed),
                "seek PCM {pcm:?}, expected {resumed}"
            );
        }
    }
    runtime.validate_native_author_source_closed(&cancel).unwrap();
    drop(runtime);
    let settled = census.lock();
    assert!(!settled.unavailable);
    assert_eq!((settled.scopes, settled.children), (0, 0));
    assert!(settled.settled > 0);
    assert_eq!(media.0.load(Ordering::SeqCst), 0);
}

fn render_contract(sample_rate: u32, max_block_frames: usize) -> AudioRenderContract {
    AudioRenderContract {
        sample_rate,
        channel_layout: AudioChannelLayout::Stereo,
        max_block_frames,
        processing_mode: AudioProcessingMode::Offline,
        processor_session_scratch_budget_bytes: 64 * 1024 * 1024,
        public_output_lookahead_budget_frames: 4096,
        compensation_delay_scratch_budget_bytes: 64 * 1024 * 1024,
    }
}

fn exercise_project(
    mut sequence: Sequence,
    catalog: Arc<dyn IsolatedAudioProcessorSpecResolver>,
    render: AudioRenderContract,
    parameter_count: usize,
    block_frames: &[usize],
) -> usize {
    let frames = run_project(
        &mut sequence,
        catalog.clone(),
        render,
        &[0, SUSTAIN_START as i64, 0],
        parameter_count,
        block_frames,
        None,
    );
    let mut reloaded: Sequence =
        serde_json::from_slice(&serde_json::to_vec(&sequence).unwrap()).unwrap();
    frames
        + run_project(
            &mut reloaded,
            catalog,
            render,
            &[0],
            parameter_count,
            block_frames,
            None,
        )
}

#[test]
#[ignore = "requires matching normal Product and unmodified Surge XT CLAP1.3.4 in MONDRIAN_CLAP_TEST_HELPER / MONDRIAN_SURGE_XT_CLAP_DLL"]
fn surge_captured_state_notes_active_seek_project_reload_and_native_settlement() {
    let render = render_contract(48_000, BLOCK);
    let (instance, port, catalog, parameter_count) = surge_clap_instrument(render);
    let sequence = instrument_sequence(instance, port, render);
    let frames = exercise_project(sequence, catalog, render, parameter_count, &[BLOCK]);
    println!("native Surge XT instrument verified: frames={frames}, epochs=4, project_reload=1");
}

#[test]
#[ignore = "requires the current audio worker and unmodified Surge XT 1.3.4 CLAP"]
fn surge_clap_authored_onset_pressure_changes_held_and_chased_pitch() {
    let render = render_contract(48_000, BLOCK);
    let (mut instance, port, catalog, parameter_count) = surge_clap_instrument(render);
    let state = instance.opaque_state.as_ref().unwrap();
    instance.opaque_state =
        Some(surge_pitch_modulation_patch(state, SurgePitchModulator::PolyAftertouch).into());
    // A block-start event avoids conflating the pressure test with the
    // released Surge build's inner-block Note On quantization.
    let onset = BLOCK as i64;
    let end = (32 * BLOCK) as i64;
    let measure = |pressure, timed_pressure, start| {
        let mut sequence =
            instrument_sequence_for_notes(instance.clone(), port.clone(), render, [(onset, end)]);
        let note = &mut sequence.audio_program.note_lanes[0].notes[0];
        note.initial_pressure = pressure;
        if let Some(value) = timed_pressure {
            note.pressure_points = Some(
                [mondrian_timeline::audio::AudioNoteExpressionPoint {
                    offset: TimelineTime::new((4 * BLOCK) as i64, i64::from(render.sample_rate))
                        .unwrap(),
                    value,
                }]
                .into(),
            );
        }
        let mut sequence: Sequence =
            serde_json::from_slice(&serde_json::to_vec(&sequence).unwrap()).unwrap();
        let mut capture = InstrumentCapture {
            sample_loop: None,
            frames: end as usize,
            pcm: Vec::new(),
        };
        assert_eq!(
            run_project(
                &mut sequence,
                catalog.clone(),
                render,
                &[start],
                parameter_count,
                &[BLOCK],
                Some(&mut capture)
            ),
            (end - start) as usize
        );
        let channels = render.channel_count();
        // Let Surge's Poly AT smoothing settle before measuring pitch.
        let first = 12 * BLOCK - start as usize;
        let last = 24 * BLOCK - start as usize;
        let window = &capture.pcm[channels * first..channels * last];
        let power = |key: i32| {
            let hz = 440.0 * 2.0_f64.powf(f64::from(key - 69) / 12.0);
            let step = std::f64::consts::TAU * hz / f64::from(render.sample_rate);
            let (real, imag) = window.chunks_exact(channels).enumerate().fold(
                (0.0, 0.0),
                |(real, imag), (frame, sample)| {
                    let (sin, cos) = (frame as f64 * step).sin_cos();
                    (
                        real + f64::from(sample[0]) * cos,
                        imag + f64::from(sample[0]) * sin,
                    )
                },
            );
            (real * real + imag * imag) / (window.len() / channels).pow(2) as f64
        };
        (power(60), power(67))
    };
    let dry = measure(None, None, 0);
    let pressed = measure(Some(1.0), None, 0);
    let chased = measure(Some(1.0), None, (3 * BLOCK) as i64);
    let timed = measure(None, Some(1.0), 0);
    let timed_chased = measure(None, Some(1.0), (7 * BLOCK) as i64);
    println!("Surge XT Poly AT power at keys 60 / 67: unpressed={dry:?}, pressed={pressed:?}, chased={chased:?}, timed={timed:?}, timed_chased={timed_chased:?}");
    assert!(
        dry.0 > 1e-8 && dry.0 > 16.0 * dry.1,
        "unpressed key 60 {dry:?}"
    );
    for pair in [pressed, chased, timed, timed_chased] {
        assert!(
            pair.1 > 1e-8 && pair.1 > 16.0 * pair.0,
            "pressed key 67 {pair:?}"
        );
    }
}

#[test]
#[ignore = "requires the current audio worker and unmodified Surge XT 1.3.4 CLAP"]
fn surge_clap_isolated_note_modulation_preserves_the_other_voice() {
    use crate::{
        AudioKernelBackend, AudioNoteEndEvent, AudioNoteEvent, AudioNoteInputPayload,
        AudioParameterEventBatch, AudioProcessorAudioIo, AudioProcessorAuxiliaryInputBusContract,
        AudioProcessorAuxiliaryOutputBusContract, AudioProcessorInputBus,
        AudioProcessorInsertionPoint, AudioProcessorMainAndInputBuses, AudioProcessorOccurrence,
        AudioProcessorOccurrenceOwner, AudioProcessorOutputBus, AudioProcessorPrepareRequest,
        AudioProcessorProcessContext, AudioProcessorResolver,
    };

    struct Block<'a> {
        notes: &'a [crate::AudioProcessorEvent],
        pcm: [f32; BLOCK * 2],
        ends: Vec<AudioNoteEndEvent>,
        inputs: &'a [(AudioProcessorAuxiliaryInputBusContract, Vec<f32>)],
        outputs: &'a mut [(AudioProcessorAuxiliaryOutputBusContract, Vec<f32>)],
    }
    impl AudioProcessorAudioIo for Block<'_> {
        fn performance_events(&self) -> &[crate::AudioProcessorEvent] {
            self.notes
        }
        fn try_push_note_end(&mut self, end: AudioNoteEndEvent) -> bool {
            if self.ends.len() == self.ends.capacity() {
                return false;
            }
            self.ends.push(end);
            true
        }
        fn main_layout(&self) -> AudioChannelLayout {
            AudioChannelLayout::Stereo
        }
        fn frames(&self) -> usize {
            BLOCK
        }
        fn main_interleaved(&mut self) -> &mut [f32] {
            &mut self.pcm
        }
        fn auxiliary_input(&self, key: &str) -> Option<AudioProcessorInputBus<'_>> {
            let (port, pcm) = self.inputs.iter().find(|(port, _)| port.bus_key == key)?;
            Some(AudioProcessorInputBus {
                bus_key: &port.bus_key,
                channel_layout: port.channel_layout,
                frames: BLOCK,
                interleaved: pcm,
            })
        }
        fn main_and_auxiliary_input(
            &mut self,
            key: &str,
        ) -> Option<AudioProcessorMainAndInputBuses<'_>> {
            let (port, pcm) = self.inputs.iter().find(|(port, _)| port.bus_key == key)?;
            Some(AudioProcessorMainAndInputBuses {
                main_layout: AudioChannelLayout::Stereo,
                frames: BLOCK,
                main_interleaved: &mut self.pcm,
                auxiliary: AudioProcessorInputBus {
                    bus_key: &port.bus_key,
                    channel_layout: port.channel_layout,
                    frames: BLOCK,
                    interleaved: pcm,
                },
            })
        }
        fn auxiliary_output(&mut self, key: &str) -> Option<AudioProcessorOutputBus<'_>> {
            let (port, pcm) = self.outputs.iter_mut().find(|(port, _)| port.bus_key == key)?;
            Some(AudioProcessorOutputBus {
                bus_key: &port.bus_key,
                channel_layout: port.channel_layout,
                frames: BLOCK,
                interleaved: pcm,
            })
        }
    }

    let render = render_contract(48_000, BLOCK);
    let (instance, _, catalog, _) = surge_clap_instrument(render);
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_CLAP_TEST_HELPER").unwrap());
    let library = PathBuf::from(std::env::var_os("MONDRIAN_SURGE_XT_CLAP_DLL").unwrap());
    let state = instance.opaque_state.as_deref().map(Vec::as_slice);
    let registration =
        probe_clap_plugin_registration(&helper, &library, ID, render, state).unwrap();
    let pitch = registration
        .parameters
        .iter()
        .find(|p| p.name == "A Osc 1 Pitch")
        .expect("Surge XT Scene A oscillator pitch");
    assert!(pitch.per_note_modulation && !pitch.read_only);
    let ids: Vec<_> = instance.parameters.keys().cloned().collect();
    let pitch_id = pitch.parameter_id().unwrap();
    let lane = u16::try_from(ids.iter().position(|id| id == &pitch_id).unwrap()).unwrap();
    let empty_parameter_ranges = vec![0..0; ids.len()];
    let census = Arc::new(Census::default());
    let registrar = NativeChildSettlementRegistrar::try_new(census.clone()).unwrap();
    let factory = IsolatedAudioProcessorResolver::new(catalog)
        .prepare(
            AudioProcessorPrepareRequest::new(
                AudioProcessorOccurrence {
                    instance_id: instance.id,
                    owner: AudioProcessorOccurrenceOwner::Output(
                        mondrian_core::ProgramOutputId::new(),
                    ),
                    insertion: AudioProcessorInsertionPoint::PreFader,
                },
                &instance.definition,
                &instance.parameters,
                state,
                render,
            )
            .with_note_input_requested(true)
            .with_native_child_settlement_registrar(Some(&registrar)),
        )
        .unwrap();
    let inputs: Vec<_> = factory
        .auxiliary_input_contract()
        .buses
        .into_iter()
        .map(|port| {
            let silent = vec![0.0; BLOCK * port.channel_layout.channel_count()];
            (port, silent)
        })
        .collect();
    let mut outputs: Vec<_> = factory
        .auxiliary_output_contract()
        .buses
        .into_iter()
        .map(|port| {
            let pcm = vec![0.0; BLOCK * port.channel_layout.channel_count()];
            (port, pcm)
        })
        .collect();
    let mut synth = factory.create(Some(&registrar)).unwrap();
    synth.enter_state(0).unwrap();
    let first = AudioNoteEvent {
        ump_group: 0,
        sample_offset: 0,
        port_index: 0,
        native_note_id: 37,
        key: 60,
        channel: 0,
        payload: AudioNoteInputPayload::On(0.75),
    };
    let second = AudioNoteEvent { native_note_id: 38, key: 67, ..first };
    let on = [first, second];
    let changed = [AudioNoteEvent {
        sample_offset: (BLOCK / 2) as u32,
        payload: AudioNoteInputPayload::ParameterModulation {
            lane,
            amount: (pitch.max_value - pitch.min_value) / 8.0,
        },
        ..second
    }];
    let reset = [AudioNoteEvent {
        sample_offset: (BLOCK / 2) as u32,
        payload: AudioNoteInputPayload::ParameterModulation { lane, amount: 0.0 },
        ..second
    }];
    let off = on.map(|event| AudioNoteEvent { payload: AudioNoteInputPayload::Off(0.25), ..event });
    let mut output = Vec::new();
    for index in 0..60 {
        let notes: &[_] = match index {
            0 => &on,
            16 => &changed,
            32 => &reset,
            48 => &off,
            _ => &[],
        };
        let notes: Vec<crate::AudioProcessorEvent> =
            notes.iter().copied().map(Into::into).collect();
        let start = (index * BLOCK) as i64;
        outputs.iter_mut().for_each(|(_, pcm)| pcm.fill(0.0));
        let mut block = Block {
            notes: &notes,
            pcm: [0.0; BLOCK * 2],
            ends: Vec::with_capacity(16),
            inputs: &inputs,
            outputs: &mut outputs,
        };
        let context = AudioProcessorProcessContext::new(
            AudioRenderRequest {
                start_sample: start,
                frames: BLOCK,
                transport_activity: None,
            },
            AudioSampleRate::new(render.sample_rate).unwrap(),
            render.channel_layout,
            render.processing_mode,
            AudioKernelBackend::ScalarReference,
        );
        synth
            .process(
                context,
                &mut block,
                AudioParameterEventBatch::new(start, BLOCK, &ids, &empty_parameter_ranges, &[]),
            )
            .unwrap();
        assert!(block.pcm.iter().all(|x| x.is_finite()));
        output.extend(block.pcm);
    }
    drop(synth);
    drop(factory);
    drop(registrar);
    let settled = census.lock();
    assert!(!settled.unavailable && settled.settled > 0);
    assert_eq!((settled.scopes, settled.children), (0, 0));
    let power_at_keys = |first_block: usize, end_block: usize| {
        surge_chord_power(
            &output[first_block * BLOCK * 2..end_block * BLOCK * 2],
            render.sample_rate,
        )
    };
    let before = power_at_keys(4, 16);
    let during = power_at_keys(20, 32);
    let restored = power_at_keys(36, 48);
    println!("Surge XT scoped modulation at keys 60/67: before={before:?}, during={during:?}, restored={restored:?}");
    assert!(before[0].min(before[1]) > 1e-9 && restored[0].min(restored[1]) > 1e-9);
    assert!(during[0] > 0.5 * before[0] && during[0] < 2.0 * before[0]);
    assert!(during[1] < 0.25 * before[1] && during[1] < 0.25 * restored[1]);
}

fn surge_chord_power(pcm: &[f32], sample_rate: u32) -> [f64; 2] {
    let frames = pcm.len() / 2;
    [60, 67].map(|key| {
        let hz = 440.0 * 2.0_f64.powf(f64::from(key - 69) / 12.0);
        let phase = std::f64::consts::TAU * hz / f64::from(sample_rate);
        let (re, im) = pcm.chunks_exact(2).enumerate().fold((0.0, 0.0), |(re, im), (n, sample)| {
            let weight = 0.5 - 0.5 * (std::f64::consts::TAU * n as f64 / frames as f64).cos();
            let (sin, cos) = (phase * n as f64).sin_cos();
            let value = weight * f64::from(sample[0]);
            (re + value * cos, im + value * sin)
        });
        (re * re + im * im) / frames.pow(2) as f64
    })
}

#[test]
#[ignore = "requires the current audio worker and unmodified Surge XT 1.3.4 CLAP"]
fn surge_clap_authored_note_modulation_chases_the_exact_voice() {
    use mondrian_timeline::audio::{AudioNoteExpressionPoint, AudioNoteParameterModulation};

    let render = render_contract(48_000, BLOCK);
    let (instance, port, catalog, parameter_count) = surge_clap_instrument(render);
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_CLAP_TEST_HELPER").unwrap());
    let library = PathBuf::from(std::env::var_os("MONDRIAN_SURGE_XT_CLAP_DLL").unwrap());
    let state = instance.opaque_state.as_deref().map(Vec::as_slice);
    let registration =
        probe_clap_plugin_registration(&helper, &library, ID, render, state).unwrap();
    let pitch = registration
        .parameters
        .iter()
        .find(|p| p.name == "A Osc 1 Pitch" && p.per_note_modulation && !p.read_only)
        .expect("Surge XT Scene A oscillator pitch admits exact-voice modulation");
    let start_modulation = 16 * BLOCK + BLOCK / 2;
    let clear_modulation = 32 * BLOCK + BLOCK / 2;
    let mut sequence =
        instrument_sequence_for_notes(instance, port, render, [(0, (48 * BLOCK) as i64); 2]);
    let notes = &mut sequence.audio_program.note_lanes[0].notes;
    notes[0].key = 60;
    notes[1].key = 67;
    let point = |offset: usize, value| AudioNoteExpressionPoint {
        offset: TimelineTime::new(offset as i64, i64::from(render.sample_rate)).unwrap(),
        value,
    };
    notes[1].parameter_modulations = Some(
        [AudioNoteParameterModulation {
            parameter: pitch.parameter_id().unwrap(),
            points: [
                point(start_modulation, (pitch.max_value - pitch.min_value) / 8.0),
                point(clear_modulation, 0.0),
            ]
            .into(),
        }]
        .into(),
    );
    let sequence: Sequence = serde_json::from_slice(&serde_json::to_vec(&sequence).unwrap())
        .expect("project round-trip");
    let mut control = sequence.clone();
    control.audio_program.note_lanes[0].notes[1].parameter_modulations = None;
    let seek = 18 * BLOCK + 13;
    let record = |mut sequence: Sequence, starts: &[i64]| {
        let mut capture = InstrumentCapture { sample_loop: None, frames: TOTAL, pcm: Vec::new() };
        run_project(
            &mut sequence,
            catalog.clone(),
            render,
            starts,
            parameter_count,
            &[BLOCK, BLOCK / 2 + 17],
            Some(&mut capture),
        );
        capture.pcm
    };
    for (mode, starts, segments) in [
        (
            "linear and retained seek",
            vec![0, seek as i64],
            vec![(0, 0), (seek, TOTAL)],
        ),
        ("cold seek", vec![seek as i64], vec![(seek, 0)]),
    ] {
        let untreated = record(control.clone(), &starts);
        let modulated = record(sequence.clone(), &starts);
        let total_frames = starts.iter().map(|start| TOTAL - *start as usize).sum::<usize>();
        assert_eq!(untreated.len(), total_frames * 2);
        assert_eq!(modulated.len(), total_frames * 2);
        for (origin, index) in segments {
            let measure = |pcm: &[f32], start, end| {
                let first = index + start - origin;
                let end = index + end - origin;
                surge_chord_power(&pcm[first * 2..end * 2], render.sample_rate)
            };
            let base = measure(&untreated, 21 * BLOCK, 32 * BLOCK);
            let active = measure(&modulated, 21 * BLOCK, 32 * BLOCK);
            let restored = measure(&modulated, 36 * BLOCK, 47 * BLOCK);
            let unmodulated = measure(&untreated, 36 * BLOCK, 47 * BLOCK);
            println!("Surge XT authored modulation ({mode}, entry {origin}): base={base:?}, active={active:?}, restored={restored:?}, control end={unmodulated:?}");
            assert!(base[0].min(base[1]) > 1e-9 && unmodulated[0].min(unmodulated[1]) > 1e-9);
            assert!(active[0] > 0.5 * base[0] && active[0] < 2.0 * base[0]);
            assert!(active[1] < 0.25 * base[1]);
            assert!(restored[1] > 0.5 * unmodulated[1] && restored[1] < 2.0 * unmodulated[1]);
        }
    }
}

#[test]
#[ignore = "requires the current audio worker and unmodified Surge XT 1.3.4 CLAP"]
fn authored_tuning_pcm_surge_clap() {
    let render = render_contract(48_000, BLOCK);
    let (instance, port, catalog, parameter_count) = surge_clap_instrument(render);
    verify_authored_tuning_pcm(instance, port, catalog, render, parameter_count);
}

#[test]
#[ignore = "requires the current audio worker and Steinberg SDK Note Expression Synth"]
fn authored_tuning_pcm_steinberg_vst3() {
    let render = render_contract(48_000, BLOCK);
    let helper =
        PathBuf::from(std::env::var_os("MONDRIAN_VST3_TEST_HELPER").expect("audio worker"));
    let plugin = PathBuf::from(
        std::env::var_os("MONDRIAN_VST3_NOTE_EXPRESSION_TEST_PLUGIN").expect("SDK synth"),
    );
    let catalog = Arc::new(
        DiscoveredVst3AudioProcessorSpecResolver::discover(helper.clone(), [plugin.clone()])
            .expect("isolated SDK synth discovery"),
    );
    let class = "6EE65CD1B83A4AF480AA7929AEA6B8A0";
    let mut instance = catalog.create_instance(class, render, None).unwrap();
    let state = instance.opaque_state.as_ref().expect("captured SDK synth state");
    let registration = probe_vst3_plugin_registration(&helper, &plugin, class, render, Some(state))
        .expect("SDK synth registration from the authored state");
    assert_eq!(registration.main_audio_input, Vst3MainAudioInput::Absent);
    let [bus] = registration.event_bus_contract.inputs.as_slice() else {
        panic!("expected one SDK synth note input");
    };
    let port = format!("vst3.note-input.{}", bus.native_index);
    for (name, value) in [
        ("Master Tuning", 0.5),
        ("Tuning Range", 0.0),
        ("Noise Volume", 0.0),
        ("Sinus Volume", 1.0),
        ("Triangle Volume", 0.0),
        ("Square Volume", 0.0),
    ] {
        let descriptor = registration
            .parameters
            .iter()
            .find(|param| param.name == name)
            .unwrap_or_else(|| panic!("missing SDK synth parameter {name}"));
        let id = descriptor.parameter_id().unwrap();
        let scalar = descriptor.author_scalar_from_normalized(value).unwrap();
        instance
            .parameters
            .get_mut(&id)
            .unwrap()
            .set_automation(mondrian_core::ExactAutomationCurve::new(id, scalar).unwrap())
            .unwrap();
    }
    verify_authored_tuning_pcm(
        instance,
        port,
        catalog,
        render,
        registration.parameters.len(),
    );
}

#[test]
#[ignore = "requires the current Audio Worker and the owned VST3 tuning oracle"]
fn vst3_runtime_tuning_removal_checks_the_installed_score() {
    let helper =
        PathBuf::from(std::env::var_os("MONDRIAN_VST3_TEST_HELPER").expect("Audio Worker"));
    let plugin =
        PathBuf::from(std::env::var_os("MONDRIAN_VST3_NOTE_ORACLE_PLUGIN").expect("Note oracle"));
    let catalog = Arc::new(
        DiscoveredVst3AudioProcessorSpecResolver::discover(helper.clone(), [plugin.clone()])
            .unwrap(),
    );
    let class = "6E4F05A12D8B4C639F017B42A4C2E611";
    let frames = 16;
    let render = render_contract(48_000, frames);
    let mut state = b"VST3HOST_STATE\0\0".to_vec();
    for length in [1_u32, 12, 12] {
        state.extend_from_slice(&length.to_le_bytes());
    }
    // The first Note sends a one-shot Data Exchange message to the controller.
    // A state capture after delivery cannot replay the component command.
    state.extend_from_slice(b"MNE9\x09\0\0\0\0\0\0\0");
    state.extend_from_slice(b"MNT1\x01\0\0\0\x01\0\0\0");
    let native =
        probe_vst3_plugin_registration(&helper, &plugin, class, render, Some(&state)).unwrap();
    let bus = native
        .event_bus_contract
        .inputs
        .as_slice()
        .iter()
        .find(|bus| bus.host_active)
        .expect("the primary Event input");
    let port = format!("vst3.note-input.{}", bus.native_index);
    for score_uses_tuning in [false, true] {
        let instance = catalog.create_instance(class, render, Some(state.clone())).unwrap();
        let mut sequence = instrument_sequence_for_notes(
            instance,
            port.clone(),
            render,
            [(0, (8 * frames) as i64)],
        );
        if score_uses_tuning {
            sequence.audio_program.note_lanes[0].notes[0].initial_tuning = Some(12.0);
        }
        let media_calls = Arc::new(AtomicUsize::new(0));
        let resolver = IsolatedAudioProcessorResolver::new(catalog.clone());
        let mut runtime = AudioProgramRuntime::build_with_processor_resolver_and_resource_grant(
            &sequence,
            &[],
            &NoMedia(media_calls.clone()),
            &resolver,
            render,
            None,
            // Reprepare briefly accounts for both the current and the replacement bank.
            AudioRuntimeResourceGrant::new(1, 128 * 1024 * 1024, 32 * 1024 * 1024),
        )
        .unwrap();
        let census = Arc::new(Census::default());
        let registrar = NativeChildSettlementRegistrar::try_new(census.clone()).unwrap();
        runtime.bind_native_child_settlement(&registrar).unwrap();
        drop(registrar);
        let source = AudioOwnerInstallationSource::new();
        let (registration, verifier) = source.register().unwrap();
        runtime.bind_native_owner_installation(verifier.clone()).unwrap();
        let claim = source
            .begin_commit(source.reserve_install(&registration, None).unwrap())
            .unwrap()
            .commit()
            .unwrap();
        let cancel = ExecutionCancellationToken::new();
        runtime.install_native_owner_bindings(&claim, &cancel).unwrap();
        let entry = |epoch, start_sample| AudioStateEntry {
            epoch: AudioContinuityEpoch::new(epoch),
            start_sample,
        };
        runtime.enter_state(entry(1, 0)).unwrap();
        let initial = runtime.observe_native_owner_object(owner(&runtime)).unwrap();
        let mut pcm = vec![0.0; frames * render.channel_count()];
        let (request, ticket) = (0..4)
            .find_map(|block| {
                let request = AudioRenderRequest {
                    transport_activity: None,
                    start_sample: (block * frames) as i64,
                    frames,
                };
                match runtime.render_into(request, &mut pcm) {
                    Ok(()) => {
                        let amplitude = if score_uses_tuning { 0.55 } else { 0.375 };
                        assert!(pcm
                            .chunks_exact(2)
                            .all(|pair| pair == [amplitude, -0.5 * amplitude]));
                        None
                    }
                    Err(AudioExecutionError::ReprepareRequired(ticket)) => Some((request, ticket)),
                    Err(error) => panic!("expected the controller's tuning restart: {error:?}"),
                }
            })
            .expect("the native Data Exchange message reached the controller");
        assert!(ticket.request.request().includes_vst3_note_expression_change());
        let result = runtime.service_native_reprepare(ticket, &cancel);
        if score_uses_tuning {
            assert!(
                matches!(
                    result,
                    Err(audio::NativeAudioReprepareError::Admission(
                        "VST3 tuning capability is still used by the score"
                    ))
                ),
                "{result:?}"
            );
            assert_eq!(
                source.current_claim().unwrap().unwrap().generation(),
                claim.generation()
            );
            assert_eq!(
                runtime.observe_native_owner_object(owner(&runtime)).unwrap(),
                initial
            );
            pcm.fill(123.0);
            assert_eq!(
                runtime.render_into(request, &mut pcm),
                Err(AudioExecutionError::ReprepareRequired(ticket))
            );
            assert!(pcm.iter().all(|sample| *sample == 123.0));
        } else {
            let operation = result.unwrap();
            assert_eq!(
                operation.configuration_identity().vst3_tuning_channels,
                Some([0; audio::AUDIO_NOTE_INPUT_PORTS])
            );
            runtime.prepare_native_reprepare_plan(&operation, verifier, &cancel).unwrap();
            let mut authorization = source
                .authorize_runtime_installation(
                    source.reserve_install(&registration, Some(&claim)).unwrap(),
                )
                .unwrap();
            let installed = runtime
                .install_native_reprepare_plan(&operation, &mut authorization, &cancel)
                .unwrap();
            runtime.finish_native_reprepare_retirement(installed.retire()).unwrap();
            assert!(matches!(
                runtime.enter_state(entry(1, request.start_sample)),
                Err(AudioExecutionError::ProcessorHost(
                    audio::AudioProcessorHostError::NoteExecutionRefused(_)
                ))
            ));
            runtime.enter_state(entry(2, request.start_sample)).unwrap();
            let fresh = runtime.observe_native_owner_object(owner(&runtime)).unwrap();
            assert_eq!(fresh.process_id(), initial.process_id());
            assert!(fresh.object_serial() > initial.object_serial());
            runtime.render_into(request, &mut pcm).unwrap();
            assert!(pcm.chunks_exact(2).all(|pair| pair == [0.375, -0.1875]));
        }
        drop(runtime);
        assert_eq!(media_calls.load(Ordering::SeqCst), 0);
        let ended = census.lock();
        assert!(!ended.unavailable);
        assert_eq!((ended.scopes, ended.children), (0, 0));
    }
}

fn verify_authored_tuning_pcm(
    instance: AudioProcessorInstance,
    port: String,
    catalog: Arc<dyn IsolatedAudioProcessorSpecResolver>,
    render: AudioRenderContract,
    parameter_count: usize,
) {
    use mondrian_timeline::audio::AudioNoteExpressionPoint;

    const END: usize = 40 * BLOCK;
    const CHANGE: usize = 12 * BLOCK;
    const SEEK: usize = 16 * BLOCK;
    const KEY: i32 = 60;
    // Separate the measured fundamentals from one another's low harmonics.
    const LOW: i32 = -8;
    const HIGH: i32 = 7;
    let mut sequence = instrument_sequence_for_notes(
        instance,
        port,
        render,
        [(BLOCK as i64, END as i64), (2 * BLOCK as i64, END as i64)],
    );
    let note = &mut sequence.audio_program.note_lanes[0].notes[0];
    assert_eq!(i32::from(note.key), KEY);
    note.initial_tuning = Some(f64::from(LOW));
    note.tuning_points = Some(
        [AudioNoteExpressionPoint {
            offset: TimelineTime::new((CHANGE - BLOCK) as i64, i64::from(render.sample_rate))
                .unwrap(),
            value: f64::from(HIGH),
        }]
        .into(),
    );
    let stored = serde_json::to_vec(&sequence).unwrap();
    let capture = |start: usize| {
        let mut sequence = serde_json::from_slice(&stored).unwrap();
        let mut out = InstrumentCapture { sample_loop: None, frames: END, pcm: Vec::new() };
        assert_eq!(
            run_project(
                &mut sequence,
                catalog.clone(),
                render,
                &[start as i64],
                parameter_count,
                &[BLOCK],
                Some(&mut out),
            ),
            END - start,
        );
        assert_eq!(out.pcm.len(), (END - start) * render.channel_count());
        out.pcm
    };
    let channels = render.channel_count();
    let power = |pcm: &[f32], start: usize, first: usize, end: usize| {
        let window = &pcm[channels * (first - start)..channels * (end - start)];
        let frames = window.len() / channels;
        [LOW, 0, HIGH].map(|semitones| {
            let hz = 440.0 * 2.0_f64.powf(f64::from(KEY + semitones - 69) / 12.0);
            let phase = std::f64::consts::TAU * hz / f64::from(render.sample_rate);
            let (re, im) = window.chunks_exact(channels).enumerate().fold(
                (0.0, 0.0),
                |(re, im), (index, sample)| {
                    let t = index as f64;
                    let weight = 0.5 - 0.5 * (std::f64::consts::TAU * t / frames as f64).cos();
                    let (sin, cos) = (phase * t).sin_cos();
                    let value = f64::from(sample[0]) * weight;
                    (re + value * cos, im + value * sin)
                },
            );
            (re * re + im * im) / frames.pow(2) as f64
        })
    };
    let playback = capture(0);
    let sought = capture(SEEK);
    let before = power(&playback, 0, 4 * BLOCK, CHANGE);
    let after = power(&playback, 0, 21 * BLOCK, 37 * BLOCK);
    let chased = power(&sought, SEEK, 21 * BLOCK, 37 * BLOCK);
    println!("two same-key voices at {LOW}, 0, {HIGH} semitones: before={before:?}, after={after:?}, chased={chased:?}");
    assert!(before[0].min(before[1]) > 1e-8 && before[0].min(before[1]) > 16.0 * before[2]);
    for [low, natural, high] in [after, chased] {
        assert!(natural.min(high) > 1e-8 && natural.min(high) > 16.0 * low,
            "both voices must remain audible after the first voice changes tuning: {low}, {natural}, {high}");
    }
}

pub(super) enum SurgePitchModulator {
    PolyAftertouch,
    ModWheel,
}

pub(super) fn surge_pitch_modulation_patch(
    state: &[u8],
    modulator: SurgePitchModulator,
) -> Vec<u8> {
    // Upstream release_xt_1.3.4 SurgePatch::save_patch stores a 32-byte sub3
    // header followed by XML and any wavetable data. The shipped
    // ModulationSource.h identifies Poly AT and Modwheel. This fixture changes one test preset
    // parameter's modrouting and leaves the native plugin and its assets intact.
    const HEADER: usize = 32;
    assert_eq!(&state[..4], b"sub3");
    let size = u32::from_le_bytes(state[4..8].try_into().unwrap()) as usize;
    let (xml, remainder) = state[HEADER..].split_at(size);
    let terminated = xml.ends_with(b"\0");
    let xml = std::str::from_utf8(xml.strip_suffix(b"\0").unwrap_or(xml)).unwrap();
    let start = xml.find("<a_pitch ").expect("scene A pitch parameter");
    let end = start + xml[start..].find("/>").expect("unmodulated pitch parameter");
    assert!(!xml[start..end].contains('>'));
    assert!(xml[start..end].contains("extend_range=\"0\""));
    let source = match modulator {
        SurgePitchModulator::PolyAftertouch => 3,
        SurgePitchModulator::ModWheel => 6,
    };
    let xml = format!(
        "{}><modrouting source=\"{source}\" depth=\"7.0\" /></a_pitch>{}",
        &xml[..end],
        &xml[end + 2..],
    );
    let mut output = state[..HEADER].to_vec();
    let updated_size = u32::try_from(xml.len() + usize::from(terminated)).unwrap();
    output[4..8].copy_from_slice(&updated_size.to_le_bytes());
    output.extend_from_slice(xml.as_bytes());
    if terminated {
        output.push(0);
    }
    output.extend_from_slice(remainder);
    output
}

fn surge_clap_instrument(
    render: AudioRenderContract,
) -> (
    AudioProcessorInstance,
    String,
    Arc<DiscoveredClapAudioProcessorSpecResolver>,
    usize,
) {
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_CLAP_TEST_HELPER").expect("Product"));
    let library = PathBuf::from(std::env::var_os("MONDRIAN_SURGE_XT_CLAP_DLL").expect("Surge XT"));
    let catalog = Arc::new(
        DiscoveredClapAudioProcessorSpecResolver::discover(helper.clone(), [library.clone()])
            .expect("actual isolated instrument discovery"),
    );
    let descriptors = catalog.descriptors();
    let descriptor = descriptors.iter().find(|d| d.plugin_id == ID).expect("actual Surge XT");
    let version = descriptor.version.as_deref().expect("native version metadata").to_owned();
    assert!(
        version.starts_with("1.3.4"),
        "this finite input is Surge XT1.3.4"
    );
    let captured = probe_clap_plugin_registration(&helper, &library, ID, render, None)
        .expect("actual native processing registration");
    let initial = catalog.create_instance(ID, render, None).expect("actual native state capture");
    let state = initial.opaque_state.expect("actual native state extension").to_vec();
    assert!(!state.is_empty() && state.len() <= 64 * 1024);
    let offer = probe_clap_note_processing_offer(&helper, &library, ID, render, Some(&state))
        .expect("same-restored-instance native Note and processing offer");
    assert_eq!(offer.main_audio_input(), ClapMainAudioInput::Absent);
    assert!(offer.main_input_name.is_none());
    assert_eq!(captured.main_audio_input, ClapMainAudioInput::Absent);
    assert_eq!(offer.auxiliary_outputs(), captured.auxiliary_outputs);
    let port = offer.notes.contract.ports.first().expect("negotiated native Note port").clone();
    println!(
        "native instrument input: version={version}, latency={}, state_bytes={}, parameters={}, note_ports={}",
        offer.latency_frames(), state.len(), captured.parameters.len(), offer.notes.contract.ports.len()
    );
    assert!(port.channel_count > 0);
    let instance = catalog.create_instance(ID, render, Some(state.clone())).unwrap();
    assert_eq!(
        instance.opaque_state.as_deref().map(Vec::as_slice),
        Some(state.as_slice())
    );
    assert_eq!(
        instance.parameters.len(),
        captured.parameters.len(),
        "complete actual census"
    );
    assert!(instance.parameters.values().all(|p| p.automation.is_none()));
    (instance, port.port_key, catalog, captured.parameters.len())
}

#[test]
#[ignore = "requires matching normal Product and unmodified Surge XT 1.3.4 CLAP"]
fn surge_clap_compensated_note_loop_matches_unrolled_score() {
    let render = render_contract(48_000, BLOCK);
    let (instance, port, catalog, parameter_count) = surge_clap_instrument(render);
    verify_surge_note_loop(instance, port, catalog, render, parameter_count);
}

#[test]
#[ignore = "requires matching normal Product and unmodified Surge XT 1.3.4 VST3"]
fn surge_vst3_compensated_note_loop_matches_unrolled_score() {
    let render = render_contract(48_000, BLOCK);
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_VST3_TEST_HELPER").expect("Product"));
    let library = PathBuf::from(std::env::var_os("MONDRIAN_SURGE_XT_VST3_DLL").expect("Surge XT"));
    let catalog = Arc::new(
        DiscoveredVst3AudioProcessorSpecResolver::discover(helper.clone(), [library.clone()])
            .expect("actual isolated instrument discovery"),
    );
    let descriptors = catalog.descriptors();
    let descriptor = descriptors.iter().find(|d| d.name == "Surge XT").unwrap();
    assert_eq!(descriptor.version.as_deref(), Some("1.3.4"));
    let id = &descriptor.class_id;
    let instance = catalog.create_instance(id, render, None).unwrap();
    let state = instance.opaque_state.as_ref().expect("actual native state capture");
    let restored = probe_vst3_plugin_registration(&helper, &library, id, render, Some(state))
        .expect("restored native processing and event bus registration");
    assert_eq!(restored.main_audio_input, Vst3MainAudioInput::Absent);
    let [bus] = restored.event_bus_contract.inputs.as_slice() else {
        panic!("expected one native Surge XT note input");
    };
    assert!(bus.host_active && bus.channel_count > 0);
    let port = format!("vst3.note-input.{}", bus.native_index);
    let parameter_count = restored.parameters.len();
    verify_surge_note_loop(instance, port, catalog, render, parameter_count);
}

fn verify_surge_note_loop(
    instance: AudioProcessorInstance,
    port: String,
    catalog: Arc<dyn IsolatedAudioProcessorSpecResolver>,
    render: AudioRenderContract,
    parameter_count: usize,
) {
    let wraps = std::env::var_os("MONDRIAN_SURGE_LOOP_WRAPS").map_or(2, |value| {
        value
            .to_str()
            .expect("UTF-8 loop count")
            .parse::<i64>()
            .expect("integer loop count")
    });
    assert!((2..=60).contains(&wraps), "bounded lab loop count");
    let loop_start = (4 * BLOCK) as i64;
    // Surge 1.3.4 quantizes inline Note On inside a native block. This gate
    // exercises the loop's block-start Off/On pair and its audible outcome.
    let first_on = BLOCK as i64;
    let period = (i64::from(render.sample_rate) * 2 / BLOCK as i64) * BLOCK as i64;
    let loop_end = loop_start + period;
    let early_end = (32 * BLOCK) as i64;
    let late_start = loop_end - (24 * BLOCK) as i64;
    let early_key = 60;
    let late_key = 78;
    let time = |sample| TimelineTime::new(sample, i64::from(render.sample_rate)).unwrap();
    let range = AudioSampleLoop::from_timeline(
        TimelineTimeRange::new(time(loop_start), time(period)).unwrap(),
        AudioSampleRate::new(render.sample_rate).unwrap(),
    )
    .unwrap();
    let render_frames = (wraps * period + early_end) as usize;
    let score_with = |notes: &[(i64, i64, u8)]| {
        let mut sequence = instrument_sequence_for_notes(
            instance.clone(),
            port.clone(),
            render,
            notes.iter().map(|&(on, off, _)| (on, off)),
        );
        for (note, &(_, _, key)) in sequence.audio_program.note_lanes[0].notes.iter_mut().zip(notes)
        {
            note.key = key;
        }
        sequence
    };
    let mut reference_notes = vec![(first_on, early_end, early_key)];
    for cycle in 0..wraps {
        let offset = cycle * period;
        reference_notes.extend([
            (late_start + offset, loop_end + offset, late_key),
            (loop_end + offset, early_end + offset + period, early_key),
        ]);
    }
    let mut reference_score = score_with(&reference_notes);
    let mut repeated_score = score_with(&[
        (first_on, early_end, early_key),
        (late_start, loop_end + period, late_key),
    ]);
    let mut reference = InstrumentCapture {
        sample_loop: None,
        frames: render_frames,
        pcm: Vec::new(),
    };
    let mut repeated = InstrumentCapture {
        sample_loop: Some(range),
        frames: render_frames,
        pcm: Vec::new(),
    };
    assert_eq!(
        run_project(
            &mut reference_score,
            catalog.clone(),
            render,
            &[0],
            parameter_count,
            &[BLOCK],
            Some(&mut reference)
        ),
        render_frames,
    );
    assert_eq!(
        run_project(
            &mut repeated_score,
            catalog,
            render,
            &[0],
            parameter_count,
            &[BLOCK],
            Some(&mut repeated)
        ),
        render_frames,
    );
    assert_eq!(repeated.pcm.len(), render_frames * render.channel_count());
    assert_eq!(repeated.pcm.len(), reference.pcm.len());
    let window = |pcm: &[f32], start: i64| {
        let start = start as usize * render.channel_count();
        let length = (8 * BLOCK) * render.channel_count();
        pcm[start..start + length].to_vec()
    };
    let mean_power = |pcm: &[f32]| {
        pcm.iter().map(|sample| f64::from(*sample).powi(2)).sum::<f64>() / pcm.len() as f64
    };
    let fundamental_power = |pcm: &[f32], key| {
        let frequency = 440.0 * 2.0_f64.powf((f64::from(key) - 69.0) / 12.0);
        let phase_step = std::f64::consts::TAU * frequency / f64::from(render.sample_rate);
        let (real, imaginary) = pcm.chunks_exact(render.channel_count()).enumerate().fold(
            (0.0, 0.0),
            |(real, imaginary), (frame, channels)| {
                let (sin, cos) = (frame as f64 * phase_step).sin_cos();
                let sample = f64::from(channels[0]);
                (real + sample * cos, imaginary + sample * sin)
            },
        );
        (real * real + imaginary * imaginary) / (pcm.len() / render.channel_count()).pow(2) as f64
    };
    let mut held: f64 = 0.0;
    let active_windows = std::iter::once((first_on + (12 * BLOCK) as i64, early_key)).chain(
        (0..wraps).flat_map(|cycle| {
            let offset = cycle * period;
            [
                (late_start + offset + (8 * BLOCK) as i64, late_key),
                (loop_end + offset + (12 * BLOCK) as i64, early_key),
            ]
        }),
    );
    for (start, key) in active_windows {
        let expected = window(&reference.pcm, start);
        let actual = window(&repeated.pcm, start);
        let expected_level = mean_power(&expected);
        let expected_pitch = fundamental_power(&expected, key);
        let actual_level = mean_power(&actual);
        let actual_pitch = fundamental_power(&actual, key);
        assert!(expected_level > 1e-8 && expected_pitch > expected_level * 0.01,
            "unrolled score must produce key {key} at {start}: {expected_level:e}, {expected_pitch:e}");
        assert!((0.5..=2.0).contains(&(actual_level / expected_level))
            && (0.25..=4.0).contains(&(actual_pitch / expected_pitch)),
            "loop key {key} at {start}: power {actual_level:e}/{expected_level:e}, pitch {actual_pitch:e}/{expected_pitch:e}");
        held = held.max(expected_level);
    }
    for cycle in 0..wraps {
        let start = late_start + cycle * period - (16 * BLOCK) as i64;
        let expected = mean_power(&window(&reference.pcm, start));
        let actual = mean_power(&window(&repeated.pcm, start));
        assert!(expected < held * 1e-4 && actual < held * 1e-4,
            "expired notes must release before sample {start}: {actual:e}/{expected:e}, held {held:e}");
    }
    let before_onset = first_on as usize * render.channel_count();
    for pcm in [&reference.pcm, &repeated.pcm] {
        let idle = mean_power(&pcm[..before_onset]);
        assert!(idle < held * 1e-8, "pre-note floor {idle:e}, held {held:e}");
    }
    println!(
        "verified Surge Note loop: wraps={wraps}, frames_per_owner={render_frames}, sample_rate={}",
        render.sample_rate,
    );
}

#[test]
#[ignore = "requires matching normal Product and the published DISTRHO Nekobi CLAP binary"]
fn nekobi_midi1_only_notes_render_through_project_reload_and_seek() {
    const ID: &str = "studio.kx.distrho.Nekobi";
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_CLAP_TEST_HELPER").expect("Product"));
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_NEKOBI_CLAP").expect("Nekobi"));
    let render = AudioRenderContract {
        channel_layout: AudioChannelLayout::Mono,
        ..render_contract(48_000, BLOCK)
    };
    let catalog = Arc::new(
        DiscoveredClapAudioProcessorSpecResolver::discover(helper.clone(), [binary.clone()])
            .unwrap(),
    );
    assert!(catalog.descriptors().iter().any(|descriptor| descriptor.plugin_id == ID));
    let instance = catalog.create_instance(ID, render, None).unwrap();
    let offer = probe_clap_note_processing_offer(
        &helper,
        &binary,
        ID,
        render,
        instance.opaque_state.as_ref().map(AsRef::as_ref),
    )
    .unwrap();
    assert_eq!(offer.main_audio_input(), ClapMainAudioInput::Absent);
    assert_eq!(
        offer.notes.contract.ports[0].completion,
        audio::AudioNoteCompletionPolicy::SuccessfulKeyOffBlock
    );
    let [port] = offer.notes.contract.ports.as_slice() else {
        panic!("published Nekobi has one negotiated MIDI 1 input");
    };
    let sequence = instrument_sequence(instance, port.port_key.clone(), render);
    let frames = exercise_project(
        sequence,
        catalog,
        render,
        offer.parameters().len(),
        &[127, 113, BLOCK],
    );
    assert_eq!(frames, TOTAL * 4 - SUSTAIN_START);
}

#[test]
#[ignore = "requires normal Product and the unmodified awva Electric Piano CLAP binary"]
fn awva_electric_piano_clap_notes_survive_seek_and_project_reload() {
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_CLAP_TEST_HELPER").expect("Product"));
    let binary =
        PathBuf::from(std::env::var_os("MONDRIAN_AWVA_EP_CLAP").expect("awva Electric Piano"));
    let render = render_contract(48_000, BLOCK);
    let catalog = Arc::new(
        DiscoveredClapAudioProcessorSpecResolver::discover(helper.clone(), [binary.clone()])
            .expect("discover the unmodified awva instrument"),
    );
    let [descriptor]: [_; 1] = catalog.descriptors().try_into().unwrap();
    let id = &descriptor.plugin_id;
    let instance = catalog.create_instance(id, render, None).unwrap();
    let state = instance.opaque_state.as_deref().expect("native awva state");
    assert!(!state.is_empty());
    let offer = probe_clap_note_processing_offer(&helper, &binary, id, render, Some(state))
        .expect("actual restored awva Note and processing offer");
    assert_eq!(offer.main_audio_input(), ClapMainAudioInput::Absent);
    let [port] = offer.notes.contract.ports.as_slice() else {
        panic!("expected one admitted awva Note port");
    };
    assert_eq!(port.completion, audio::AudioNoteCompletionPolicy::NativeEnd);
    let sequence = instrument_sequence(instance, port.port_key.clone(), render);
    let frames = exercise_project(
        sequence,
        catalog.clone(),
        render,
        offer.parameters().len(),
        &[113, 127, BLOCK],
    );
    assert_eq!(frames, TOTAL * 4 - SUSTAIN_START);
    println!(
        "awva native Note: id={id}, version={:?}, frames={frames}",
        descriptor.version
    );
}

fn exercise_mda(render: AudioRenderContract, block_frames: &[usize]) -> (usize, String) {
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_VST3_TEST_HELPER").expect("Product"));
    let library =
        PathBuf::from(std::env::var_os("MONDRIAN_MDA_VST3").expect("official mda module"));
    let catalog = Arc::new(
        DiscoveredVst3AudioProcessorSpecResolver::discover(helper.clone(), [library.clone()])
            .expect("actual isolated instrument discovery"),
    );
    let descriptors = catalog.descriptors();
    let descriptor = descriptors.iter().find(|d| d.name == "mda DX10").expect("actual DX10 class");
    let version = descriptor.version.as_deref().expect("native version metadata").to_owned();
    assert!(!version.is_empty());
    let class_id = descriptor.class_id.clone();
    let initial = catalog.create_instance(&class_id, render, None).expect("native state capture");
    let state = initial.opaque_state.expect("actual native state extension").to_vec();
    assert!(!state.is_empty() && state.len() <= 64 * 1024);
    let restored =
        probe_vst3_plugin_registration(&helper, &library, &class_id, render, Some(&state))
            .expect("actual restored processing and event bus registration");
    assert_eq!(restored.main_audio_input, Vst3MainAudioInput::Absent);
    assert_eq!(restored.execution_contract.algorithmic_latency_frames(), 0);
    let bus = restored
        .event_bus_contract
        .inputs
        .as_slice()
        .iter()
        .find(|b| b.host_active && b.channel_count > 0)
        .expect("successfully activated native Note input");
    let port_key = format!("vst3.note-input.{}", bus.native_index);
    let instance = catalog.create_instance(&class_id, render, Some(state.clone())).unwrap();
    assert_eq!(
        instance.opaque_state.as_deref().map(Vec::as_slice),
        Some(state.as_slice())
    );
    assert_eq!(
        instance.parameters.len(),
        restored.parameters.iter().filter(|p| !p.read_only).count(),
        "complete writable native census"
    );
    assert!(instance.parameters.values().all(|p| p.automation.is_none()));
    println!(
        "native instrument input: format=VST3, name=mda DX10, version={version}, class={class_id}, latency=0, state_bytes={}, parameters={}, event_inputs={}, rate={}, max_block={}",
        state.len(), restored.parameters.len(), restored.event_bus_contract.inputs.len(), render.sample_rate, render.max_block_frames
    );
    let sequence = instrument_sequence(instance, port_key, render);
    let frames = exercise_project(
        sequence,
        catalog,
        render,
        restored.parameters.len(),
        block_frames,
    );
    (frames, version)
}

#[test]
#[ignore = "requires the normal Product and unmodified NIH-plug Sine Test Tone VST3"]
fn sine_test_tone_renders_without_audio_or_note_inputs() {
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_VST3_TEST_HELPER").unwrap());
    let library = PathBuf::from(std::env::var_os("MONDRIAN_VST3_SINE_TEST_TONE").unwrap());
    let catalog = Arc::new(
        DiscoveredVst3AudioProcessorSpecResolver::discover(helper.clone(), [library.clone()])
            .unwrap(),
    );
    let [descriptor]: [_; 1] = catalog.descriptors().try_into().unwrap();
    assert_eq!(descriptor.name, "Sine Test Tone");
    let class_id = &descriptor.class_id;
    let resolver = IsolatedAudioProcessorResolver::new(catalog.clone());
    let media_calls = Arc::new(AtomicUsize::new(0));
    let media = NoMedia(media_calls.clone());
    let census = Arc::new(Census::default());
    let registrar = NativeChildSettlementRegistrar::try_new(census.clone()).unwrap();

    const HZ: u32 = 1000;
    for (channel_layout, processing_mode) in [
        (AudioChannelLayout::Stereo, AudioProcessingMode::Offline),
        (AudioChannelLayout::Mono, AudioProcessingMode::Realtime),
    ] {
        let render = AudioRenderContract {
            channel_layout,
            processing_mode,
            ..render_contract(48_000, 128)
        };
        let mut instance = catalog.create_instance(class_id, render, None).unwrap();
        let state = instance.opaque_state.as_deref().expect("native state");
        let probe =
            probe_vst3_plugin_registration(&helper, &library, class_id, render, Some(state))
                .unwrap();
        assert_eq!(probe.main_audio_input, Vst3MainAudioInput::Absent);
        assert!(probe.auxiliary_inputs.buses.is_empty());
        assert_eq!(probe.audio_output_count(), 1);
        assert!(
            !probe.event_bus_contract.inputs.is_empty(),
            "MIDI is available on this plug-in"
        );

        // Set explicit test inputs in the pinned Sine parameter domains. Its
        // frequency range is 1–20,000 Hz with a 2^-2 normalization exponent.
        let frequency = ((f64::from(HZ) - 1.0) / 19_999.0).sqrt().sqrt();
        for (name, normalized) in [("Gain", 1.0), ("Frequency", frequency), ("Use MIDI", 0.0)] {
            let parameter =
                probe.parameters.iter().find(|parameter| parameter.name == name).unwrap();
            let id = parameter.parameter_id().unwrap();
            let value = parameter.author_scalar_from_normalized(normalized).unwrap();
            instance
                .parameters
                .get_mut(&id)
                .unwrap()
                .set_automation(mondrian_core::ExactAutomationCurve::new(id, value).unwrap())
                .unwrap();
        }

        let mut sequence = Sequence::new("VST3 test tone without sources");
        sequence.settings.audio_sample_rate = render.sample_rate;
        sequence.settings.audio_channel_layout = channel_layout;
        sequence.audio_program.set_constant_musical_time_reference(None);
        let track = sequence.audio_tracks[0].id;
        let strip = &mut sequence.audio_program.track_channels.get_mut(&track).unwrap().strip;
        let instance_id = instance.id;
        strip.pre_fader.processors.push(instance);
        let output = &mut sequence.audio_program.outputs[0];
        output.strip.input_trim_db = 0.0;
        output.strip.fader_db = 0.0;
        output.strip.fader_automation = None;
        let output_id = output.id;
        sequence.audio_program.routes.clear();
        sequence.audio_program.routes.push(AudioRoute::new(
            AudioRouteSource::ProcessorOutput {
                processor_id: instance_id,
                port: AudioProcessorOutputPort::Main,
            },
            AudioRouteDestination::Output(output_id),
        ));
        let reloaded: Sequence =
            serde_json::from_slice(&serde_json::to_vec(&sequence).unwrap()).unwrap();

        let render_project = |sequence: &Sequence, partition: &[usize], reenter: bool| {
            assert!(sequence.audio_program.note_lanes.is_empty());
            assert!(sequence.audio_program.musical_time_reference().is_none());
            let mut runtime = AudioProgramRuntime::build_observing_native_child_settlement(
                sequence,
                &[],
                &media,
                &resolver,
                render,
                AudioCompileRequest::program(output_id),
                AudioRuntimeResourceGrant::new(1, 64 * 1024 * 1024, 32 * 1024 * 1024),
                Some(&registrar),
            )
            .expect("native output-only processor needs no authored Note input");
            let source = AudioOwnerInstallationSource::new();
            let (registration, verifier) = source.register().unwrap();
            runtime.bind_native_owner_installation(verifier).unwrap();
            let claim = source
                .reserve_install(&registration, None)
                .and_then(|reservation| source.begin_commit(reservation))
                .unwrap()
                .commit()
                .unwrap();
            let cancel = ExecutionCancellationToken::new();
            assert_eq!(
                runtime.install_native_owner_bindings(&claim, &cancel).unwrap(),
                1
            );
            runtime
                .enter_state(AudioStateEntry {
                    epoch: AudioContinuityEpoch::new(1),
                    start_sample: 0,
                })
                .unwrap();
            let anchored = runtime.observe_native_owner_object(owner(&runtime)).unwrap();
            assert_ne!(anchored.process_id().get(), std::process::id());
            if reenter {
                runtime
                    .enter_state(AudioStateEntry {
                        epoch: AudioContinuityEpoch::new(2),
                        start_sample: 0,
                    })
                    .expect("seek rebuild negotiates the same layout after restoring state");
            }
            let native = runtime.observe_native_owner_object(owner(&runtime)).unwrap();
            assert_eq!(native.process_id(), anchored.process_id());
            if reenter {
                assert!(native.object_serial() > anchored.object_serial());
            } else {
                assert_eq!(native, anchored);
            }
            let period = (render.sample_rate / HZ) as usize;
            let total = 40 * period;
            let channels = render.channel_count();
            let mut pcm = vec![SENTINEL; total * channels];
            let mut start = 0;
            for frames in partition.iter().copied().cycle() {
                let end = (start + frames).min(total);
                runtime
                    .render_into(
                        AudioRenderRequest {
                            start_sample: start as i64,
                            frames: end - start,
                            transport_activity: None,
                        },
                        &mut pcm[start * channels..end * channels],
                    )
                    .unwrap();
                start = end;
                if start == total {
                    break;
                }
            }
            assert_eq!(
                runtime.observe_native_owner_object(owner(&runtime)).unwrap(),
                native
            );
            runtime.validate_native_author_source_closed(&cancel).unwrap();
            assert_eq!(runtime.resource_footprint().media_window_bytes, 0);
            assert!(pcm.iter().all(|value| value.is_finite()));
            for frame in pcm.chunks_exact(channels) {
                assert!(frame.iter().all(|sample| *sample == frame[0]));
            }
            // Fit phase independently over the last 20 periods, after the
            // plug-in's parameter smoothing. A waveform at another frequency,
            // a silent buffer, or an incorrect amplitude fails.
            let samples = &pcm[(total / 2) * channels..];
            let window = samples.len() / channels;
            let basis = |n| (std::f64::consts::TAU * n as f64 / period as f64).sin_cos();
            let (sin, cos) = samples.chunks_exact(channels).enumerate().fold(
                (0.0, 0.0),
                |(sin, cos), (n, frame)| {
                    let (a, b) = basis(n);
                    let sample = f64::from(frame[0]);
                    (sin + a * sample, cos + b * sample)
                },
            );
            let (sin, cos) = (2.0 * sin / window as f64, 2.0 * cos / window as f64);
            assert!(
                (sin.hypot(cos) - 1.0).abs() < 0.002,
                "test tone must reach full scale"
            );
            for (n, frame) in samples.chunks_exact(channels).enumerate() {
                let (a, b) = basis(n);
                assert!(
                    (f64::from(frame[0]) - sin * a - cos * b).abs() < 0.002,
                    "tone sample {n}"
                );
            }
            pcm
        };
        assert_eq!(
            render_project(&sequence, &[128], false),
            render_project(&reloaded, &[1, 59, 128, 37], true)
        );
    }
    drop(registrar);
    assert_eq!(media_calls.load(Ordering::SeqCst), 0);
    let settled = census.lock();
    assert!(!settled.unavailable);
    assert_eq!((settled.scopes, settled.children), (0, 0));
    assert!(settled.settled >= 4);
}

#[test]
#[ignore = "requires matching normal Product and unmodified SDK3.8.0 mda-vst3 in MONDRIAN_VST3_TEST_HELPER / MONDRIAN_MDA_VST3"]
fn mda_dx10_captured_state_notes_active_seek_project_reload_and_native_settlement() {
    let render = render_contract(48_000, BLOCK);
    let (frames, version) = exercise_mda(render, &[BLOCK]);
    println!(
        "native instrument verified: frames={frames}, epochs=4, project_reload=1; format=VST3, name=mda DX10, version={version}"
    );
}

#[test]
#[ignore = "requires matching normal Product and unmodified SDK3.8.0 mda-vst3 in MONDRIAN_VST3_TEST_HELPER / MONDRIAN_MDA_VST3"]
fn mda_dx10_nonuniform_blocks_preserve_notes_state_seek_and_reload_across_rates() {
    // Explicit inputs, independent of project defaults. Both contracts include
    // maximum, short and single-frame requests, with Note edges inside requests.
    let profiles = [(44_100, 128), (48_000, 256)];
    let modes = [AudioProcessingMode::Offline, AudioProcessingMode::Realtime];
    let mut frames = 0;
    for processing_mode in modes {
        for (sample_rate, maximum) in profiles {
            let partitions = [maximum, 1, maximum - 1, 7, maximum / 2 + 1];
            let render = AudioRenderContract {
                processing_mode,
                ..render_contract(sample_rate, maximum)
            };
            let (count, version) = exercise_mda(render, &partitions);
            println!(
                "native instrument partition case: mode={processing_mode:?}, rate={sample_rate}, max_block={maximum}, partitions={partitions:?}, frames={count}, version={version}"
            );
            frames += count;
        }
        println!("native instrument mode verified: {processing_mode:?};");
    }
    let cases = profiles.len() * modes.len();
    println!(
        "native variable instrument verified: frames={frames}, cases={cases}, epochs={}, project_reload={cases};",
        cases * 4
    );
}
