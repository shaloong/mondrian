//! Tempo-synchronized echoes from the unmodified Surge XT Effects 1.3.4.

use crate as audio;
use audio::{
    AudioContinuityEpoch, AudioDecodedSource, AudioExecutionError, AudioMediaResolver,
    AudioProcessingMode, AudioProgramRuntime, AudioRenderContract, AudioRenderRequest,
    AudioRuntimeResourceGrant, AudioStateEntry, DiscoveredClapAudioProcessorSpecResolver,
    DiscoveredVst3AudioProcessorSpecResolver, IsolatedAudioProcessorResolver,
    IsolatedAudioProcessorSpecResolver, ResolvedAudioSource,
};
use mondrian_core::{
    AssetId, AudioChannelLayout, AudioOwnerInstallationSource, AudioSampleLoop, AudioSampleRate,
    AudioSourceComponentId, ExecutionCancellationToken, MusicalMeterChange, MusicalTempoChange,
    MusicalTimeReference, MusicalTimeSignature, MusicalTimeline, NativeChildSettlementRegistrar,
    TimelineTime, TimelineTimeRange, TimelineTransportActivity,
};
use mondrian_timeline::{
    audio_processor_rack, AudioChannelStripOwner, AudioChannelStripRack, AudioProcessorInstance,
    AudioProcessorRackAddress, Clip, Sequence,
};
use std::{path::PathBuf, sync::Arc};

use super::native_child_census::Census;
use super::native_rescan_author::{accept_actual_rescans, RescanPolicy};
use super::native_runtime_owner::{owner, Cursors};

const RATE: u32 = 48_000;
const BLOCK: usize = 256;
// Fractional authoring time immediately before this sample. The step sits
// halfway inside a 256-frame request, or at the boundary of 128-frame requests.
const CHANGE: usize = 16_512;
const FIRST_IMPULSE: usize = 4_096;
const SECOND_IMPULSE: usize = 98_304;
const FRAMES: usize = SECOND_IMPULSE + 4_096;

#[test]
#[ignore = "requires the normal Product, Surge XT Effects 1.3.4 CLAP and its tempo-sync state"]
fn clap_surge_delay_follows_sequence_step_tempo() {
    let (instance, catalog) = surge_clap_delay();
    verify_echoes(instance, catalog, BLOCK / 2, BLOCK, false);
}

#[test]
#[ignore = "requires the normal Product, Surge XT Effects 1.3.4 CLAP and its tempo-sync state"]
fn clap_surge_clip_tail_matches_explicit_silence() {
    let (instance, catalog) = surge_clap_delay();
    verify_clip_tail(instance, catalog);
}

#[test]
#[ignore = "requires the normal Product, Surge XT Effects 1.3.4 VST3 and its tempo-sync state"]
fn vst3_surge_clip_tail_matches_explicit_silence() {
    let (instance, catalog) = surge_vst3_delay();
    verify_clip_tail(instance, catalog);
}

#[test]
#[ignore = "requires the normal Product, Surge XT Effects 1.3.4 CLAP and its tempo-sync state"]
fn clap_surge_tail_survives_a_project_clock_rewind() {
    let (instance, catalog) = surge_clap_delay();
    verify_project_rewind_tail(instance, catalog);
}

#[test]
#[ignore = "requires the normal Product, Surge XT Effects 1.3.4 VST3 and its tempo-sync state"]
fn vst3_surge_tail_survives_a_project_clock_rewind() {
    let (instance, catalog) = surge_vst3_delay();
    verify_project_rewind_tail(instance, catalog);
}

#[test]
#[ignore = "requires the Product and Surge XT Effects 1.3.4 CLAP with tempo-sync state"]
fn clap_surge_tail_survives_a_compensated_graph_loop() {
    let (instance, catalog) = surge_clap_delay();
    verify_graph_loop_tail(instance.clone(), catalog.clone(), false);
    verify_graph_loop_tail(instance, catalog, true);
}

#[test]
#[ignore = "requires the Product and Surge XT Effects 1.3.4 VST3 with tempo-sync state"]
fn vst3_surge_tail_survives_a_compensated_graph_loop() {
    let (instance, catalog) = surge_vst3_delay();
    verify_graph_loop_tail(instance.clone(), catalog.clone(), false);
    verify_graph_loop_tail(instance, catalog, true);
}

fn verify_graph_loop_tail(
    instance: AudioProcessorInstance,
    catalog: Arc<dyn IsolatedAudioProcessorSpecResolver>,
    clip_scope: bool,
) {
    let asset = AssetId::new();
    let (mut sequence, track) = surge_delay_sequence();
    let clip_start = if clip_scope { 8 * BLOCK } else { 0 };
    let impulse = clip_start + FIRST_IMPULSE;
    let seam = impulse + BLOCK;
    let render_frames = impulse + 4_096;
    let time = |frame| TimelineTime::new(frame as i64, i64::from(RATE)).unwrap();
    let sample_loop = AudioSampleLoop::from_timeline(
        TimelineTimeRange::new(TimelineTime::ZERO, time(seam)).unwrap(),
        AudioSampleRate::new(RATE).unwrap(),
    )
    .unwrap();
    sequence
        .add_media_audio_clip(
            track,
            Clip::new(
                asset,
                time(clip_start),
                time(if clip_scope {
                    seam - clip_start
                } else {
                    render_frames
                }),
            )
            .unwrap(),
            AudioSourceComponentId::primary(),
        )
        .unwrap();
    let rack = if clip_scope {
        let [scope] = sequence.audio_program.processing_scopes.as_mut_slice() else {
            panic!("expected one clip scope");
        };
        scope.processors.processors.push(instance);
        AudioProcessorRackAddress::ProcessingScope { scope_id: scope.id }
    } else {
        let output = &mut sequence.audio_program.outputs[0];
        output.strip.pre_fader.processors.push(instance);
        AudioProcessorRackAddress::ChannelStrip {
            owner: AudioChannelStripOwner::ProgramOutput { output_id: output.id },
            rack: AudioChannelStripRack::PreFader,
        }
    };
    let resolver = IsolatedAudioProcessorResolver::new(catalog);
    let signal = Impulses(asset);
    let continuous = render(
        sequence.clone(),
        &signal,
        &resolver,
        &rack,
        BLOCK,
        render_frames,
        None,
    );
    let looped = render(
        sequence,
        &signal,
        &resolver,
        &rack,
        BLOCK,
        render_frames,
        Some(sample_loop),
    );
    for channel in 0..2 {
        assert_echo(&continuous, impulse, RATE as usize / 16, channel);
    }
    assert_eq!(looped.len(), continuous.len());
    for (sample, (actual, expected)) in looped.into_iter().zip(continuous).enumerate() {
        assert_eq!(
            actual.to_bits(),
            expected.to_bits(),
            "graph loop sample {sample}"
        );
    }
}

fn verify_project_rewind_tail(
    mut instance: AudioProcessorInstance,
    catalog: Arc<dyn IsolatedAudioProcessorSpecResolver>,
) {
    use super::NativeSidechainAudioIo;
    use audio::{
        AudioKernelBackend, AudioParameterEventBatch, AudioProcessorFactory,
        AudioProcessorInsertionPoint, AudioProcessorOccurrence, AudioProcessorOccurrenceOwner,
        AudioProcessorPrepareRequest, AudioProcessorProcessContext,
    };
    use mondrian_core::{AudioSampleRate, PreparedMusicalTimeline, ProgramOutputId};

    let rate = AudioSampleRate::new(RATE).unwrap();
    let basis =
        MusicalTimeReference::new(TimelineTime::ZERO, TimelineTime::new(1, 2).unwrap()).unwrap();
    let timeline = PreparedMusicalTimeline::constant(rate, basis);
    instance.parameters.clear();
    let request = AudioProcessorPrepareRequest::new(
        AudioProcessorOccurrence {
            instance_id: instance.id,
            owner: AudioProcessorOccurrenceOwner::Output(ProgramOutputId::new()),
            insertion: AudioProcessorInsertionPoint::PreFader,
        },
        &instance.definition,
        &instance.parameters,
        instance.opaque_state.as_ref().map(AsRef::as_ref),
        contract(),
    )
    .with_prepared_musical_timeline(Some(&timeline));
    let spec = catalog.resolve(request).unwrap();
    let ports = spec.auxiliary_inputs.buses.clone();
    let factory = super::IsolatedAudioProcessorFactory::prepare(spec).unwrap();
    let seam = FIRST_IMPULSE + BLOCK;
    let render = |rewind| {
        let mut processor = factory.create(None).unwrap();
        processor.enter_state(0).unwrap();
        let mut pcm = Vec::new();
        let mut object = None;
        for output in (0..FIRST_IMPULSE + 4_096).step_by(BLOCK) {
            let project = if rewind && output >= seam {
                output - seam
            } else {
                output
            };
            let mut io = NativeSidechainAudioIo {
                main: vec![0.0; BLOCK * 2],
                inputs: ports
                    .iter()
                    .map(|bus| {
                        (
                            bus.bus_key.clone(),
                            vec![0.0; BLOCK * bus.channel_layout.channel_count()],
                        )
                    })
                    .collect(),
            };
            if output == FIRST_IMPULSE {
                io.main[..2].copy_from_slice(&[0.5, -0.25]);
            }
            processor
                .process(
                    AudioProcessorProcessContext::new(
                        AudioRenderRequest {
                            start_sample: project as i64,
                            frames: BLOCK,
                            transport_activity: Some(TimelineTransportActivity::Playing),
                        },
                        rate,
                        AudioChannelLayout::Stereo,
                        AudioProcessingMode::Offline,
                        AudioKernelBackend::ScalarReference,
                    )
                    .with_prepared_musical_timeline(Some(&timeline))
                    .with_execution_start_sample(output as i64),
                    &mut io,
                    AudioParameterEventBatch::new(project as i64, BLOCK, &[], &[], &[]),
                )
                .unwrap();
            if output + BLOCK == seam {
                object = processor.native_audio_object_observation().unwrap();
                assert!(object.is_some());
            }
            pcm.extend(io.main);
        }
        assert_eq!(processor.native_audio_object_observation().unwrap(), object);
        pcm
    };
    let continuous = render(false);
    let rewound = render(true);
    for channel in 0..2 {
        assert_echo(&continuous, FIRST_IMPULSE, RATE as usize / 16, channel);
    }
    assert_eq!(
        rewound, continuous,
        "the old delay must ring after the project position rewinds"
    );
}

fn verify_clip_tail(
    instance: AudioProcessorInstance,
    catalog: Arc<dyn IsolatedAudioProcessorSpecResolver>,
) {
    let resolver = IsolatedAudioProcessorResolver::new(catalog);
    let asset = AssetId::new();
    let echo_delay = RATE as usize / (2 * 8);
    let clip_end = FIRST_IMPULSE + BLOCK;
    let render_end = FIRST_IMPULSE + 4_096;
    assert!(clip_end < FIRST_IMPULSE + echo_delay);

    let mut renders = [Vec::new(), Vec::new()];
    for (clip_frames, pcm) in [clip_end, render_end].into_iter().zip(&mut renders) {
        let (mut sequence, track) = surge_delay_sequence();
        sequence
            .add_media_audio_clip(
                track,
                Clip::new(
                    asset,
                    TimelineTime::ZERO,
                    TimelineTime::new(clip_frames as i64, i64::from(RATE)).unwrap(),
                )
                .unwrap(),
                AudioSourceComponentId::primary(),
            )
            .unwrap();
        let [scope] = sequence.audio_program.processing_scopes.as_mut_slice() else {
            panic!("expected the Clip's only processing scope");
        };
        let rack = AudioProcessorRackAddress::ProcessingScope { scope_id: scope.id };
        scope.processors.processors.push(instance.clone());
        *pcm = render(
            sequence,
            &Impulses(asset),
            &resolver,
            &rack,
            BLOCK,
            render_end,
            None,
        );
    }

    let [tail, explicit_silence] = renders;
    for channel in 0..2 {
        assert_echo(&explicit_silence, FIRST_IMPULSE, echo_delay, channel);
    }
    assert!(
        tail.iter().zip(&explicit_silence).all(|(a, b)| a.to_bits() == b.to_bits()),
        "the Clip tail must match feeding the same plug-in explicit silence"
    );
}

fn surge_clap_delay() -> (
    AudioProcessorInstance,
    Arc<DiscoveredClapAudioProcessorSpecResolver>,
) {
    let product = path("MONDRIAN_CLAP_TEST_HELPER");
    let plugin = path("MONDRIAN_SURGE_TEMPO_CLAP");
    let catalog =
        Arc::new(DiscoveredClapAudioProcessorSpecResolver::discover(product, [plugin]).unwrap());
    let [descriptor]: [_; 1] = catalog.descriptors().try_into().unwrap();
    assert_eq!(descriptor.plugin_id, "org.surge-synth-team.surge-xt-fx");
    assert!(descriptor.version.as_deref().unwrap().starts_with("1.3.4"));
    let instance = catalog
        .create_instance(&descriptor.plugin_id, contract(), Some(state("CLAP")))
        .expect("restore the real tempo-synchronized Delay configuration");
    (instance, catalog)
}

#[test]
#[ignore = "requires the normal Product, Surge XT Effects 1.3.4 VST3 and its tempo-sync state"]
fn vst3_surge_delay_follows_sequence_step_tempo() {
    let (instance, catalog) = surge_vst3_delay();
    verify_echoes(instance, catalog, BLOCK, BLOCK, false);
}

#[test]
#[ignore = "requires the normal Product and published Surge XT Effects 1.3.4 CLAP"]
fn clap_surge_delay_follows_tempo_with_sequence_meter_changes() {
    let (instance, catalog) = surge_clap_delay();
    verify_echoes(instance, catalog, BLOCK / 2, BLOCK, true);
}

#[test]
#[ignore = "requires the normal Product and published Surge XT Effects 1.3.4 VST3"]
fn vst3_surge_delay_follows_tempo_with_sequence_meter_changes() {
    let (instance, catalog) = surge_vst3_delay();
    verify_echoes(instance, catalog, BLOCK, BLOCK, true);
}

fn surge_vst3_delay() -> (
    AudioProcessorInstance,
    Arc<DiscoveredVst3AudioProcessorSpecResolver>,
) {
    let product = path("MONDRIAN_VST3_TEST_HELPER");
    let plugin = path("MONDRIAN_SURGE_TEMPO_VST3");
    let catalog =
        Arc::new(DiscoveredVst3AudioProcessorSpecResolver::discover(product, [plugin]).unwrap());
    let [descriptor]: [_; 1] = catalog.descriptors().try_into().unwrap();
    assert_eq!(descriptor.name, "Surge XT Effects");
    assert!(descriptor.version.as_deref().unwrap().starts_with("1.3.4"));
    let instance = catalog
        .create_instance(&descriptor.class_id, contract(), Some(state("VST3")))
        .expect("restore the real tempo-synchronized Delay configuration");
    (instance, catalog)
}

fn path(key: &str) -> PathBuf {
    std::env::var_os(key)
        .map(PathBuf::from)
        .unwrap_or_else(|| panic!("{key} must identify the native test material"))
}

fn state(format: &str) -> Vec<u8> {
    std::fs::read(path(&format!("MONDRIAN_SURGE_TEMPO_{format}_STATE"))).unwrap()
}

fn contract() -> AudioRenderContract {
    AudioRenderContract {
        sample_rate: RATE,
        channel_layout: AudioChannelLayout::Stereo,
        max_block_frames: BLOCK,
        processing_mode: AudioProcessingMode::Offline,
        processor_session_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
        public_output_lookahead_budget_frames: 4096,
        compensation_delay_scratch_budget_bytes: 1024 * 1024,
    }
}

#[derive(Clone)]
struct Impulses(AssetId);

impl AudioMediaResolver for Impulses {
    fn resolve(
        &self,
        asset: AssetId,
        component: AudioSourceComponentId,
        rate: u32,
    ) -> Result<ResolvedAudioSource, String> {
        assert_eq!(
            (asset, component, rate),
            (self.0, AudioSourceComponentId::primary(), RATE)
        );
        Ok(ResolvedAudioSource::new(
            AudioChannelLayout::Stereo,
            Arc::new(self.clone()),
        ))
    }
}

impl AudioDecodedSource for Impulses {
    fn read_interleaved(
        &self,
        start: i64,
        frames: usize,
        pcm: &mut [f32],
        cancel: &ExecutionCancellationToken,
    ) -> Result<(), String> {
        assert!(!cancel.is_canceled());
        assert_eq!(pcm.len(), frames * 2);
        for (offset, pair) in pcm.chunks_exact_mut(2).enumerate() {
            let sample = start + offset as i64;
            pair.copy_from_slice(
                if [FIRST_IMPULSE as i64, SECOND_IMPULSE as i64].contains(&sample) {
                    &[0.5, -0.25]
                } else {
                    &[0.0, 0.0]
                },
            );
        }
        Ok(())
    }
}

fn verify_echoes(
    instance: AudioProcessorInstance,
    catalog: Arc<dyn IsolatedAudioProcessorSpecResolver>,
    aligned_request_frames: usize,
    interior_request_frames: usize,
    meter_changes: bool,
) {
    assert!(!instance.bypassed);
    assert!(instance.opaque_state.as_ref().is_some_and(|state| !state.is_empty()));
    assert!(instance.parameters.values().all(|parameter| parameter.automation.is_none()));
    let asset = AssetId::new();
    let (mut sequence, track) = surge_delay_sequence();
    let output = &mut sequence.audio_program.outputs[0];
    output.strip.pre_fader.processors.push(instance);
    let rack = AudioProcessorRackAddress::ChannelStrip {
        owner: AudioChannelStripOwner::ProgramOutput { output_id: output.id },
        rack: AudioChannelStripRack::PreFader,
    };
    sequence
        .add_media_audio_clip(
            track,
            Clip::new(asset, TimelineTime::ZERO, TimelineTime::new(3, 1).unwrap()).unwrap(),
            AudioSourceComponentId::primary(),
        )
        .unwrap();
    let basis = sequence
        .audio_program
        .musical_time_reference()
        .unwrap()
        .with_time_signature(meter_changes.then(|| MusicalTimeSignature::new(4, 4).unwrap()));
    sequence.audio_program.set_constant_musical_time_reference(Some(basis));
    let resolver = IsolatedAudioProcessorResolver::new(catalog);
    let signal = Impulses(asset);
    let control = render(
        sequence.clone(),
        &signal,
        &resolver,
        &rack,
        aligned_request_frames,
        FRAMES,
        None,
    );

    // Both sides are multiples of the plugin's fixed internal DSP block. This
    // keeps its native latency contract stable during the comparison.
    let step = MusicalTempoChange::new(
        TimelineTime::new(2 * CHANGE as i64 - 1, 2 * i64::from(RATE)).unwrap(),
        TimelineTime::new(1, 4).unwrap(),
    )
    .unwrap();
    let mut timeline = MusicalTimeline::with_tempo_changes(basis, vec![step].into()).unwrap();
    if meter_changes {
        timeline = timeline
            .with_meter_changes(
                vec![
                    MusicalMeterChange {
                        time: step.time(),
                        signature: MusicalTimeSignature::new(7, 8).unwrap(),
                    },
                    // A meter-only step at a prepared request boundary leaves the tempo constant.
                    MusicalMeterChange {
                        time: TimelineTime::new(
                            (CHANGE + 8 * BLOCK + BLOCK / 2) as i64,
                            i64::from(RATE),
                        )
                        .unwrap(),
                        signature: MusicalTimeSignature::new(5, 4).unwrap(),
                    },
                ]
                .into(),
            )
            .unwrap();
    }
    sequence.audio_program.musical_timeline = Some(timeline);
    let stepped = render(
        sequence.clone(),
        &signal,
        &resolver,
        &rack,
        aligned_request_frames,
        FRAMES,
        None,
    );
    // Surge XT Effects 1.3.4 CLAP uses its call-start playhead. For an interior
    // change, the plugin first sees the new tempo at the next call. The second
    // pulse follows both boundaries and the plugin's smoothing interval.
    let interior = (interior_request_frames != aligned_request_frames).then(|| {
        render(
            sequence,
            &signal,
            &resolver,
            &rack,
            interior_request_frames,
            FRAMES,
            None,
        )
    });

    // The wet-only, zero-feedback configuration is 1/8 of a quarter note.
    // Compare the audible impulse peaks on either side of the authored step
    // after the effect's own delay-time smoothing has had time to settle.
    let long = RATE as usize / (2 * 8);
    let short = RATE as usize / (4 * 8);
    for channel in 0..2 {
        assert_echo(&control, FIRST_IMPULSE, long, channel);
        assert_echo(&control, SECOND_IMPULSE, long, channel);
        for pcm in std::iter::once(&stepped).chain(interior.as_ref()) {
            assert_echo(pcm, FIRST_IMPULSE, long, channel);
            assert_echo(pcm, SECOND_IMPULSE, short, channel);
        }
    }
}

fn surge_delay_sequence() -> (Sequence, mondrian_core::TrackId) {
    let mut sequence = Sequence::new("Surge XT Effects tempo-synced Delay");
    sequence.settings.audio_sample_rate = RATE;
    sequence.settings.audio_channel_layout = AudioChannelLayout::Stereo;
    let track = sequence.audio_tracks[0].id;
    let strip = &mut sequence.audio_program.track_channels.get_mut(&track).unwrap().strip;
    strip.input_trim_db = 0.0;
    strip.fader_db = 0.0;
    strip.fader_automation = None;
    let strip = &mut sequence.audio_program.outputs[0].strip;
    strip.input_trim_db = 0.0;
    strip.fader_db = 0.0;
    strip.fader_automation = None;
    let basis =
        MusicalTimeReference::new(TimelineTime::ZERO, TimelineTime::new(1, 2).unwrap()).unwrap();
    sequence.audio_program.set_constant_musical_time_reference(Some(basis));
    (sequence, track)
}

fn render(
    mut sequence: Sequence,
    signal: &Impulses,
    resolver: &IsolatedAudioProcessorResolver,
    rack: &AudioProcessorRackAddress,
    request_frames: usize,
    render_frames: usize,
    sample_loop: Option<AudioSampleLoop>,
) -> Vec<f32> {
    let mut runtime = AudioProgramRuntime::build_with_processor_resolver_and_resource_grant(
        &sequence,
        &[],
        signal,
        resolver,
        contract(),
        None,
        AudioRuntimeResourceGrant::new(1, 64 * 1024 * 1024, 32 * 1024 * 1024),
    )
    .expect("build the canonical media-to-Program Output Runtime with the real plugin");
    let census = Arc::new(Census::default());
    let registrar = NativeChildSettlementRegistrar::try_new(census.clone()).unwrap();
    runtime.bind_native_child_settlement(&registrar).unwrap();
    drop(registrar);
    assert!(census.lock().children > 0);
    let installation = AudioOwnerInstallationSource::new();
    let (registration, verifier) = installation.register().unwrap();
    runtime.bind_native_owner_installation(verifier).unwrap();
    let claim = installation
        .reserve_install(&registration, None)
        .and_then(|reservation| installation.begin_commit(reservation))
        .unwrap()
        .commit()
        .unwrap();
    let cancel = ExecutionCancellationToken::new();
    assert_eq!(
        runtime.install_native_owner_bindings(&claim, &cancel).unwrap(),
        1
    );
    let object = runtime.observe_native_owner_object(owner(&runtime)).unwrap();
    assert_ne!(object.process_id().get(), std::process::id());
    let expected_timeline = sequence.audio_program.musical_timeline.clone();
    let policy = RescanPolicy {
        max_values: mondrian_core::NATIVE_AUDIO_AUTHOR_RESCAN_VALUES,
        max_state_bytes: 64 * 1024,
        allow_nonterminal: true,
        max_handoffs: super::super::clap_parameter_source::CLAP_PARAMETER_CONTROLS,
    };
    let (handoffs, _) =
        accept_actual_rescans(&mut runtime, &mut sequence, &installation, object, policy);
    println!("startup author handoffs={handoffs}");
    runtime
        .enter_state(AudioStateEntry {
            epoch: AudioContinuityEpoch::new(1),
            start_sample: 0,
        })
        .unwrap();
    let mut pcm = vec![f32::NAN; render_frames * 2];
    for (block, window) in pcm.chunks_mut(request_frames * 2).enumerate() {
        let request = AudioRenderRequest {
            transport_activity: Some(TimelineTransportActivity::Playing),
            start_sample: (block * request_frames) as i64,
            frames: window.len() / 2,
        };
        let mut before = Cursors::default();
        runtime.visit_continuity_evidence(&mut before).unwrap();
        let render = |runtime: &mut AudioProgramRuntime, window: &mut [f32]| {
            runtime.preflight_render_cancellable(request, &cancel, sample_loop)?;
            runtime.render_into_admitted_cancellable(request, window, &cancel, sample_loop)
        };
        match render(&mut runtime, window) {
            Ok(()) => {}
            Err(AudioExecutionError::NativeAuthorPending(held)) => {
                assert_eq!(held.target, owner(&runtime).editor_target());
                assert!(window.iter().all(|sample| sample.is_nan()));
                let mut after = Cursors::default();
                runtime.visit_continuity_evidence(&mut after).unwrap();
                assert_eq!(before.sessions, after.sessions);
                assert_eq!(before.processors, after.processors);
                accept_actual_rescans(&mut runtime, &mut sequence, &installation, object, policy);
                render(&mut runtime, window).expect("original unconsumed request");
            }
            Err(error) => panic!(
                "native processing at frame {}: {error:?}",
                request.start_sample
            ),
        }
    }
    assert!(pcm.iter().all(|sample| sample.is_finite()));
    if sample_loop.is_some() {
        assert_eq!(
            runtime.observe_native_owner_object(owner(&runtime)).unwrap(),
            object
        );
    }
    accept_actual_rescans(&mut runtime, &mut sequence, &installation, object, policy);
    assert_eq!(sequence.audio_program.musical_timeline, expected_timeline);
    assert!(
        audio_processor_rack(&sequence, rack).unwrap().processors[0]
            .parameters
            .values()
            .all(|parameter| parameter.automation.is_none()),
        "startup rescan must not create host automation"
    );
    drop(runtime);
    let ended = census.lock();
    assert!(!ended.unavailable);
    assert_eq!((ended.scopes, ended.children), (0, 0));
    assert!(ended.settled > 0);
    pcm
}

fn assert_echo(pcm: &[f32], impulse: usize, delay: usize, channel: usize) {
    let window = &pcm[impulse * 2..(impulse + 4_096) * 2];
    let (peak, magnitude) = window
        .iter()
        .skip(channel)
        .step_by(2)
        .map(|sample| sample.abs())
        .enumerate()
        .max_by(|(_, a), (_, b)| a.total_cmp(b))
        .unwrap();
    println!("impulse={impulse} channel={channel} expected_delay={delay} peak={peak} amplitude={magnitude}");
    assert!(
        magnitude >= 0.1,
        "audible echo at impulse {impulse}, channel {channel}"
    );
    assert!(
        peak.abs_diff(delay) <= 24,
        "impulse {impulse} channel {channel}: echo peak {peak} is outside the expected window around {delay}"
    );
    assert!(
        window[channel].abs() <= 1e-5,
        "wet-only response cannot contain a dry impulse"
    );
}
