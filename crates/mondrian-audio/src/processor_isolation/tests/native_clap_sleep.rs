use super::*;
use crate::{
    compile_audio_program, AudioCompileRequest, AudioContinuityEpoch, AudioExecutionError,
    AudioPcmSource, AudioRenderSession, AudioSessionCursorState, AudioStateEntry,
    PreparedAudioPlan,
};
use mondrian_core::{
    AssetId, AudioComponentEditId, AudioProcessorInstanceId, AudioSourceComponentId,
    ExecutionCancellationToken, SequenceId, TimelineTime,
};
use mondrian_timeline::audio::{
    AudioChannelStripOutputPort, AudioProcessorOutputPort, AudioProcessorSidechainRoute,
    AudioRoute, AudioRouteDestination, AudioRouteSource,
};
use mondrian_timeline::{Clip, Sequence};
use std::time::Instant;

struct Source {
    main: AudioComponentEditId,
    sidechain: AudioComponentEditId,
}

impl AudioPcmSource for Source {
    fn read_indexed_interleaved(
        &mut self,
        edit: AudioComponentEditId,
        positions: &[i64],
        layout: AudioChannelLayout,
        pcm: &mut [f32],
    ) -> Result<(), AudioExecutionError> {
        assert!(edit == self.main || edit == self.sidechain);
        for (&sample, pair) in positions.iter().zip(pcm.chunks_exact_mut(layout.channel_count())) {
            pair.fill(
                if (edit == self.main && sample == 15) || (edit == self.sidechain && sample == 22) {
                    0.25
                } else {
                    0.0
                },
            );
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum ProbeMode {
    Sleep = 26,
    ContinueIfNotQuiet = 27,
    Tail = 28,
}

struct EnteredGraph {
    session: AudioRenderSession,
    source: Source,
    sequence: SequenceId,
    processor: AudioProcessorInstanceId,
    census: Arc<native_child_census::Census>,
}

impl EnteredGraph {
    fn assert_settled(self) {
        drop(self.session);
        let settled = self.census.lock();
        assert!(!settled.unavailable);
        assert_eq!(
            (settled.scopes, settled.children, settled.settled),
            (0, 0, 1)
        );
    }
}

fn entered_graph(mode: ProbeMode) -> EnteredGraph {
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_CLAP_TEST_HELPER").unwrap());
    let plugin = PathBuf::from(std::env::var_os("MONDRIAN_CLAP_SIDECHAIN_TEST_PLUGIN").unwrap());
    let catalog =
        Arc::new(DiscoveredClapAudioProcessorSpecResolver::discover(helper, [plugin]).unwrap());
    let resolver = IsolatedAudioProcessorResolver::new(catalog.clone());
    let render = AudioRenderContract {
        processing_mode: AudioProcessingMode::Offline,
        max_block_frames: 4,
        processor_session_scratch_budget_bytes: 16 * 1024 * 1024,
        ..test_render_contract()
    };
    let mut state = vec![mode as u8];
    state.extend_from_slice(&0.5_f32.to_le_bytes());
    let instance = catalog
        .create_instance("org.mondrian.fixture.sidechain", render, Some(state))
        .unwrap();
    let processor = instance.id;
    let mut sequence = Sequence::new("Native CLAP Sleep");
    sequence.settings.audio_sample_rate = render.sample_rate;
    sequence.settings.audio_channel_layout = render.channel_layout;
    let main = sequence.audio_tracks[0].id;
    let sidechain = sequence.add_audio_track();
    for track in [main, sidechain] {
        sequence
            .add_media_audio_clip(
                track,
                Clip::new(AssetId::new(), TimelineTime::ZERO, TimelineTime::ONE).unwrap(),
                AudioSourceComponentId::primary(),
            )
            .unwrap();
        let strip = &mut sequence.audio_program.track_channels.get_mut(&track).unwrap().strip;
        strip.input_trim_db = 0.0;
        strip.fader_db = 0.0;
        strip.fader_automation = None;
    }
    let edit = |track| {
        sequence
            .audio_tracks
            .iter()
            .find(|candidate| candidate.id == track)
            .unwrap()
            .clips[0]
            .audio_components[0]
            .id
    };
    let source = Source { main: edit(main), sidechain: edit(sidechain) };
    sequence.audio_program.routes.retain(|route| {
        matches!(route.source, AudioRouteSource::Track { track_id, .. } if track_id == main)
    });
    sequence.audio_program.sidechain_routes.push(AudioProcessorSidechainRoute::new(
        AudioRouteSource::Track {
            track_id: sidechain,
            port: AudioChannelStripOutputPort::PostMute,
        },
        processor,
        "clap.audio-input.11",
    ));
    let output = &mut sequence.audio_program.outputs[0];
    output.strip.input_trim_db = 0.0;
    output.strip.fader_db = 0.0;
    output.strip.fader_automation = None;
    let output_id = output.id;
    match mode {
        ProbeMode::Sleep => output.strip.pre_fader.processors.push(instance),
        ProbeMode::ContinueIfNotQuiet | ProbeMode::Tail => {
            sequence
                .audio_program
                .track_channels
                .get_mut(&main)
                .unwrap()
                .strip
                .pre_fader
                .processors
                .push(instance);
            sequence.audio_program.routes.push(AudioRoute::new(
                AudioRouteSource::ProcessorOutput {
                    processor_id: processor,
                    port: AudioProcessorOutputPort::Auxiliary {
                        bus_key: "clap.audio-output.11".into(),
                    },
                },
                AudioRouteDestination::Output(output_id),
            ));
        }
    }
    let program = Arc::new(
        compile_audio_program(&sequence, AudioCompileRequest::program(output_id)).unwrap(),
    );
    let plan = Arc::new(
        PreparedAudioPlan::prepare_with_processor_resolver(
            program,
            render,
            AudioKernelBackend::ScalarReference,
            &resolver,
        )
        .unwrap(),
    );
    assert_eq!(plan.public_output_lookahead_frames(), 0);
    let mut session = AudioRenderSession::new(plan).unwrap();
    let census = Arc::new(super::native_child_census::Census::default());
    let registrar = mondrian_core::NativeChildSettlementRegistrar::try_new(census.clone()).unwrap();
    session.bind_native_child_settlement(&registrar).unwrap();
    drop(registrar);
    session
        .enter_state(AudioStateEntry {
            epoch: AudioContinuityEpoch::new(1),
            start_sample: 0,
        })
        .unwrap();
    EnteredGraph {
        session,
        source,
        sequence: sequence.id,
        processor,
        census,
    }
}

#[test]
#[ignore = "requires the normal Product and the owned CLAP sidechain Sleep probe"]
fn clap_sleep_preserves_graph_time_and_wakes_on_native_request_main_and_sidechain() {
    let mut graph = entered_graph(ProbeMode::Sleep);
    let session = &mut graph.session;
    let source = &mut graph.source;

    // The fixture encodes the number of native starts in each output sample.
    // Process #1 and Stop #2 request another window. Starts #4 and #5 are
    // driven by main and sidechain input respectively.
    let start = render_blocks(
        session,
        source,
        0,
        &[
            (1, &[0.0, 0.0, 0.0]),
            (2, &[0.0]),
            (3, &[0.0, 0.0, 0.0, 0.0]),
            (0, &[0.0, 0.0]),
            (0, &[0.0, 0.0, 0.0, 0.0]),
            (4, &[0.0, 0.25, 0.0]),
            (4, &[0.0, 0.0, 0.0, 0.0]),
            (0, &[0.0]),
            (5, &[0.5, 0.0, 0.0, 0.0]),
            (5, &[0.0, 0.0]),
        ],
    );

    // Stop #5 asks the original native Main role to request another block.
    // Establish that request through control-only observations before issuing
    // any further PCM demand, then resume at the exact same graph frontier.
    let mut before = native_runtime_owner::Cursors::default();
    session.visit_continuity_evidence(&mut before).unwrap();
    assert!(matches!(
        before.sessions[0].state,
        AudioSessionCursorState::Active { next_public_sample, next_execution_sample, .. }
        if next_public_sample.sample() == start && next_execution_sample.sample() == start
    ));
    let owner = session.native_owner_identity();
    let cancellation = ExecutionCancellationToken::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let batch = session
            .poll_native_observation_at(0, owner, graph.sequence, None, &cancellation)
            .unwrap();
        if let Some(logs) = batch.and_then(|batch| batch.diagnostics) {
            assert_eq!(logs.source().instance, graph.processor);
            assert_eq!(logs.source().root_session, owner.session_id);
            assert!(!logs.loss().incomplete());
            let [record] = logs.records() else {
                panic!("expected one native Main request, got {logs:?}");
            };
            assert_eq!(record.bytes(), b"sleep:requested-process-on-main");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "native Main did not request processing"
        );
        std::thread::yield_now();
    }
    let mut after = native_runtime_owner::Cursors::default();
    session.visit_continuity_evidence(&mut after).unwrap();
    assert_eq!(after.sessions, before.sessions);
    assert_eq!(after.processors, before.processors);
    render_blocks(
        session,
        source,
        start,
        &[(6, &[0.0, 0.0, 0.0]), (0, &[0.0]), (0, &[0.0, 0.0])],
    );

    graph.assert_settled();
}

#[test]
#[ignore = "requires the normal Product and the owned finite CLAP tail probe"]
fn clap_tail_runs_through_silence_and_wakes_after_the_declared_extent() {
    let mut graph = entered_graph(ProbeMode::Tail);
    let mut start = 0;
    // The probe emits a delayed pulse after four samples of silence. The
    // pulse identifies the actual native Start after each full tail expiry.
    let blocks: &[&[u16]] = &[
        &[0, 0, 0, 0],
        &[0, 0, 0, 0],
        &[0, 0, 0, 0],
        &[0, 0, 0],
        &[0],
        &[0, 0],
        &[0, 2],
        &[0, 0],
        &[0],
        &[0, 0, 0],
        &[3, 0],
        &[0, 0, 0],
    ];
    for &reference in blocks {
        let pcm = render_window(
            &mut graph.session,
            &mut graph.source,
            start,
            reference.len(),
        );
        for (offset, (frame, &amplitude)) in pcm.chunks_exact(2).zip(reference).enumerate() {
            assert_eq!(
                frame,
                [0.0, f32::from(amplitude) / 268_435_456.0],
                "public sample {}",
                start + offset as i64
            );
        }
        start += reference.len() as i64;
    }
    graph.assert_settled();
}

#[test]
#[ignore = "requires the normal Product and the owned CLAP auxiliary tail probe"]
fn clap_continue_if_not_quiet_keeps_auxiliary_signal_and_suspends_when_all_outputs_are_zero() {
    let mut graph = entered_graph(ProbeMode::ContinueIfNotQuiet);
    let mut start = 0;
    // Main is always silent. The right auxiliary channel alone emits four
    // samples after each input impulse. Their amplitude identifies native
    // Start #2 (main wake at 15) and #3 (sidechain wake at 22).
    let blocks: &[&[u16]] = &[
        &[0, 0, 0, 0],
        &[0, 0, 0, 0],
        &[0, 0, 0, 0],
        &[0, 0, 0],
        &[2],
        &[2, 2],
        &[2, 0],
        &[0, 0],
        &[3, 3, 3],
        &[3, 0],
        &[0, 0, 0],
    ];
    for &reference in blocks {
        let pcm = render_window(
            &mut graph.session,
            &mut graph.source,
            start,
            reference.len(),
        );
        for (offset, (frame, &amplitude)) in pcm.chunks_exact(2).zip(reference).enumerate() {
            assert_eq!(
                frame,
                [0.0, f32::from(amplitude) / 268_435_456.0],
                "public sample {}",
                start + offset as i64
            );
        }
        start += reference.len() as i64;
    }
    graph.assert_settled();
}

#[test]
#[ignore = "requires the normal Product and the owned CLAP dynamic tail probe"]
fn clap_dynamic_tail_changes_extend_and_shorten_the_same_scope() {
    struct Impulses {
        values: [f32; 5],
        reads: Vec<i64>,
    }

    impl AudioPcmSource for Impulses {
        fn read_indexed_interleaved(
            &mut self,
            _: AudioComponentEditId,
            positions: &[i64],
            layout: AudioChannelLayout,
            pcm: &mut [f32],
        ) -> Result<(), AudioExecutionError> {
            assert_eq!(positions.len() * layout.channel_count(), pcm.len());
            for (&sample, frame) in
                positions.iter().zip(pcm.chunks_exact_mut(layout.channel_count()))
            {
                if sample < 0 {
                    frame.fill(0.0);
                } else {
                    frame.fill(self.values[usize::try_from(sample).unwrap()]);
                    self.reads.push(sample);
                }
            }
            Ok(())
        }
    }

    let helper = PathBuf::from(std::env::var_os("MONDRIAN_CLAP_TEST_HELPER").unwrap());
    let plugin = PathBuf::from(std::env::var_os("MONDRIAN_CLAP_SIDECHAIN_TEST_PLUGIN").unwrap());
    let catalog =
        Arc::new(DiscoveredClapAudioProcessorSpecResolver::discover(helper, [plugin]).unwrap());
    let resolver = IsolatedAudioProcessorResolver::new(catalog.clone());
    let render = AudioRenderContract {
        processing_mode: AudioProcessingMode::Offline,
        processor_session_scratch_budget_bytes: 16 * 1024 * 1024,
        ..test_render_contract()
    };
    let time = |sample| TimelineTime::new(sample, i64::from(render.sample_rate)).unwrap();
    let clip_start = 5;
    let clip_frames = 5;
    let mut state = vec![29];
    state.extend_from_slice(&0.5_f32.to_le_bytes());
    let instance = catalog
        .create_instance("org.mondrian.fixture.sidechain", render, Some(state))
        .unwrap();
    let mut sequence = Sequence::new("Native CLAP tail on a clip scope");
    sequence.settings.audio_sample_rate = render.sample_rate;
    sequence.settings.audio_channel_layout = render.channel_layout;
    let track = sequence.audio_tracks[0].id;
    sequence
        .add_media_audio_clip(
            track,
            Clip::new(AssetId::new(), time(clip_start), time(clip_frames)).unwrap(),
            AudioSourceComponentId::primary(),
        )
        .unwrap();
    let strip = &mut sequence.audio_program.track_channels.get_mut(&track).unwrap().strip;
    strip.input_trim_db = 0.0;
    strip.fader_db = 0.0;
    strip.fader_automation = None;
    sequence.audio_program.processing_scopes[0].processors.processors.push(instance);
    let output = &mut sequence.audio_program.outputs[0];
    output.strip.input_trim_db = 0.0;
    output.strip.fader_db = 0.0;
    output.strip.fader_automation = None;
    let output_id = output.id;
    let program = Arc::new(
        compile_audio_program(&sequence, AudioCompileRequest::program(output_id)).unwrap(),
    );
    let plan = Arc::new(
        PreparedAudioPlan::prepare_with_processor_resolver(
            program,
            render,
            AudioKernelBackend::ScalarReference,
            &resolver,
        )
        .unwrap(),
    );
    for (partition, first, last, tail) in [
        (&[4_usize][..], 0.0, 1.0, 4),
        (&[1, 3, 2][..], 0.0, 1.0, 4),
        (&[4, 2, 4][..], 1.0, 0.25, 2),
    ] {
        let mut source = Impulses {
            values: [first, 0.0, 0.0, 0.0, last],
            reads: Vec::new(),
        };
        let mut session = AudioRenderSession::new(plan.clone()).unwrap();
        let census = Arc::new(native_child_census::Census::default());
        let registrar =
            mondrian_core::NativeChildSettlementRegistrar::try_new(census.clone()).unwrap();
        session.bind_native_child_settlement(&registrar).unwrap();
        drop(registrar);
        let epoch = AudioContinuityEpoch::new(1);
        session.enter_state(AudioStateEntry { epoch, start_sample: 0 }).unwrap();
        let pulse_sample = clip_start + clip_frames - 1 + tail;
        let render_end = clip_start + clip_frames + 8;
        let mut start = 0;
        for frames in partition.iter().copied().cycle() {
            let frames = frames.min(usize::try_from(render_end - start).unwrap());
            let mut pcm = [f32::NAN; 8];
            session
                .render_into(
                    &mut source,
                    AudioRenderRequest {
                        transport_activity: None,
                        start_sample: start,
                        frames,
                    },
                    &mut pcm[..frames * 2],
                )
                .unwrap();
            for (offset, frame) in pcm[..frames * 2].chunks_exact(2).enumerate() {
                let sample = start + offset as i64;
                assert_eq!(
                    frame,
                    [if sample == pulse_sample { last } else { 0.0 }; 2],
                    "sample {sample}, partition {partition:?}"
                );
            }
            start += frames as i64;
            if start == render_end {
                break;
            }
        }
        assert_eq!(source.reads, (0..clip_frames).collect::<Vec<_>>());
        let mut cursors = native_runtime_owner::Cursors::default();
        session.visit_continuity_evidence(&mut cursors).unwrap();
        assert!(matches!(
            cursors.processors.as_slice(),
            [processor] if matches!(processor.state,
                crate::AudioProcessorCursorState::Active { epoch: observed, next_input_signal_sample }
                if observed == epoch && next_input_signal_sample.sample() == pulse_sample + 1)
        ));
        drop(session);
        let settled = census.lock();
        assert!(!settled.unavailable);
        assert_eq!(
            (settled.scopes, settled.children, settled.settled),
            (0, 0, 1)
        );
    }
}

#[test]
#[ignore = "requires normal Product and released DuskVerb 2 CLAP"]
fn published_duskverb_freeze_reports_dynamic_tail_on_the_same_worker() {
    use mondrian_core::ExactAutomationCurve;

    const FRAMES: usize = 256;
    struct StereoBlock {
        pcm: [f32; FRAMES * 2],
        tail: Option<AudioProcessorTail>,
    }
    impl AudioProcessorAudioIo for StereoBlock {
        fn main_layout(&self) -> AudioChannelLayout {
            AudioChannelLayout::Stereo
        }
        fn frames(&self) -> usize {
            FRAMES
        }
        fn main_interleaved(&mut self) -> &mut [f32] {
            &mut self.pcm
        }
        fn auxiliary_input(&self, _: &str) -> Option<AudioProcessorInputBus<'_>> {
            None
        }
        fn main_and_auxiliary_input(
            &mut self,
            _: &str,
        ) -> Option<AudioProcessorMainAndInputBuses<'_>> {
            None
        }
        fn report_tail(&mut self, tail: AudioProcessorTail) {
            assert!(self.tail.replace(tail).is_none());
        }
    }

    let helper = PathBuf::from(std::env::var_os("MONDRIAN_CLAP_TEST_HELPER").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_DUSKVERB_CLAP").unwrap());
    let catalog = DiscoveredClapAudioProcessorSpecResolver::discover(helper, [binary]).unwrap();
    let render = AudioRenderContract {
        sample_rate: 48_000,
        channel_layout: AudioChannelLayout::Stereo,
        max_block_frames: FRAMES,
        processing_mode: AudioProcessingMode::Offline,
        processor_session_scratch_budget_bytes: 16 * 1024 * 1024,
        ..test_render_contract()
    };
    let mut instance = catalog.create_instance("com.duskaudio.duskverb2", render, None).unwrap();
    let parameter = |label| {
        instance
            .parameters
            .values()
            .find(|value| value.ui.display_name.as_deref() == Some(label))
            .unwrap_or_else(|| panic!("published DuskVerb parameter {label:?}"))
            .schema
            .clone()
    };
    let algorithm = parameter("Algorithm").parameter_id;
    let freeze = parameter("Freeze");
    let range = &freeze.numeric.as_ref().unwrap()[0].hard_range;
    let (off, on) = (range.min, range.max);
    let freeze = freeze.parameter_id;
    // Hall is the explicitly authored DuskVerb 2 v1.0.3 algorithm choice.
    let hall = 10.0;
    for (id, initial) in [(&algorithm, hall), (&freeze, off)] {
        instance
            .set_parameter_automation(ExactAutomationCurve::new(id.clone(), initial).unwrap())
            .unwrap();
    }
    let spec = catalog
        .resolve(AudioProcessorPrepareRequest::new(
            AudioProcessorOccurrence {
                instance_id: instance.id,
                owner: AudioProcessorOccurrenceOwner::Output(ProgramOutputId::new()),
                insertion: AudioProcessorInsertionPoint::PreFader,
            },
            &instance.definition,
            &instance.parameters,
            instance.opaque_state.as_ref().map(AsRef::as_ref),
            render,
        ))
        .unwrap();
    let finite = spec.plugin_execution_contract.tail();
    assert!(matches!(finite, AudioProcessorTail::Finite(frames) if frames > 0));
    let parameter_ids = spec.parameter_ids.clone();
    assert!(parameter_ids.contains(&freeze) && parameter_ids.contains(&algorithm));
    let factory = IsolatedAudioProcessorFactory::prepare(spec).unwrap();
    let census = Arc::new(native_child_census::Census::default());
    let registrar = mondrian_core::NativeChildSettlementRegistrar::try_new(census.clone()).unwrap();
    let mut processor = factory.create(Some(&registrar)).unwrap();
    drop(registrar);
    processor.enter_state(0).unwrap();
    let no_events = vec![0..0; parameter_ids.len()];
    let mut start = 0;
    let mut observed = finite;
    for (setting, expected) in [
        (off, finite),
        (on, AudioProcessorTail::Infinite),
        (off, finite),
    ] {
        let mut events = Vec::new();
        let mut lanes = Vec::new();
        for id in &parameter_ids {
            let from = events.len();
            let value = if *id == freeze {
                Some(setting)
            } else if *id == algorithm {
                Some(hall)
            } else {
                None
            };
            if let Some(value) = value {
                events.push(AudioParameterEvent { sample_offset: 0, value });
            }
            lanes.push(from..events.len());
        }
        let mut peak = 0.0_f32;
        for block in 0..(render.sample_rate as usize).div_ceil(FRAMES) {
            let mut audio = StereoBlock { pcm: [0.0; FRAMES * 2], tail: None };
            let (ranges, block_events) = if block == 0 {
                audio.pcm[0] = 0.5;
                (lanes.as_slice(), events.as_slice())
            } else {
                (no_events.as_slice(), &[][..])
            };
            processor
                .process(
                    AudioProcessorProcessContext::new(
                        AudioRenderRequest {
                            transport_activity: None,
                            start_sample: start,
                            frames: FRAMES,
                        },
                        AudioSampleRate::new(render.sample_rate).unwrap(),
                        render.channel_layout,
                        render.processing_mode,
                        AudioKernelBackend::ScalarReference,
                    ),
                    &mut audio,
                    AudioParameterEventBatch::new(
                        start,
                        FRAMES,
                        &parameter_ids,
                        ranges,
                        block_events,
                    ),
                )
                .unwrap_or_else(|err| panic!("DuskVerb Freeze {setting} block {block}: {err:?}"));
            if let Some(tail) = audio.tail {
                observed = tail;
            }
            for sample in audio.pcm {
                assert!(sample.is_finite());
                if block != 0 {
                    peak = peak.max(sample.abs());
                }
            }
            start += FRAMES as i64;
        }
        assert_eq!(observed, expected, "DuskVerb Freeze {setting}");
        assert!(peak > 0.0, "DuskVerb Freeze {setting} has no wet PCM");
    }
    drop(processor);
    let settled = census.lock();
    assert!(!settled.unavailable);
    assert_eq!(
        (settled.scopes, settled.children, settled.settled),
        (0, 0, 1)
    );
}

#[test]
#[ignore = "requires normal Product and released DuskVerb 2 CLAP"]
fn published_duskverb_freeze_extends_the_clip_scope_past_its_finite_tail() {
    use mondrian_core::{
        AutomationSegmentInterpolation, ExactAutomationCurve, ExactAutomationKeyframe,
    };

    struct Impulse {
        clip_frames: i64,
        next_read: i64,
    }

    impl AudioPcmSource for Impulse {
        fn read_indexed_interleaved(
            &mut self,
            _: AudioComponentEditId,
            positions: &[i64],
            layout: AudioChannelLayout,
            pcm: &mut [f32],
        ) -> Result<(), AudioExecutionError> {
            for (&sample, frame) in
                positions.iter().zip(pcm.chunks_exact_mut(layout.channel_count()))
            {
                if sample < 0 {
                    frame.fill(0.0);
                    continue;
                }
                assert_eq!(sample, self.next_read);
                assert!(
                    sample < self.clip_frames,
                    "tail must consume silence, not Clip data"
                );
                frame.fill(if sample == 0 { 0.5 } else { 0.0 });
                self.next_read += 1;
            }
            Ok(())
        }
    }

    let helper = PathBuf::from(std::env::var_os("MONDRIAN_CLAP_TEST_HELPER").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_DUSKVERB_CLAP").unwrap());
    let catalog = Arc::new(
        DiscoveredClapAudioProcessorSpecResolver::discover(helper.clone(), [binary.clone()])
            .unwrap(),
    );
    let render = AudioRenderContract {
        sample_rate: 48_000,
        channel_layout: AudioChannelLayout::Stereo,
        processing_mode: AudioProcessingMode::Offline,
        max_block_frames: 1024,
        processor_session_scratch_budget_bytes: 16 * 1024 * 1024,
        ..test_render_contract()
    };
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
    let AudioProcessorTail::Finite(tail_frames) = definition.execution_contract.tail() else {
        panic!("expected DuskVerb's declared finite tail with Freeze off");
    };
    assert!(tail_frames > 0);
    let parameter = |label| {
        definition
            .parameters
            .iter()
            .find(|descriptor| descriptor.name == label)
            .unwrap()
    };
    let freeze = parameter("Freeze");
    let algorithm = parameter("Algorithm").parameter_id().unwrap();
    let rate = i64::from(render.sample_rate);
    let time = |sample| TimelineTime::new(sample, rate).unwrap();
    let clip_frames = rate / 2;
    let finite_end = clip_frames + i64::try_from(tail_frames).unwrap();
    let look_past_tail = finite_end + rate;
    let render_end = look_past_tail + render.max_block_frames as i64;
    let resolver = IsolatedAudioProcessorResolver::new(catalog);
    for hold_freeze in [false, true] {
        let mut instance = instance.clone();
        // Author the Hall choice explicitly for the published DuskVerb 2 v1.0.3.
        instance
            .set_parameter_automation(ExactAutomationCurve::new(algorithm.clone(), 10.0).unwrap())
            .unwrap();
        let mut automation =
            ExactAutomationCurve::new(freeze.parameter_id().unwrap(), freeze.min_value).unwrap();
        for (at, value) in [
            (0, freeze.min_value),
            (clip_frames / 2, freeze.max_value),
            (
                3 * clip_frames / 4,
                if hold_freeze {
                    freeze.max_value
                } else {
                    freeze.min_value
                },
            ),
        ] {
            let mut key = ExactAutomationKeyframe::linear(time(at), value);
            key.interpolation_to_next = AutomationSegmentInterpolation::Hold;
            automation.set_keyframe(key).unwrap();
        }
        instance.set_parameter_automation(automation).unwrap();

        let mut sequence = Sequence::new("DuskVerb clip freeze");
        sequence.settings.audio_sample_rate = render.sample_rate;
        sequence.settings.audio_channel_layout = render.channel_layout;
        let track = sequence.audio_tracks[0].id;
        sequence
            .add_media_audio_clip(
                track,
                Clip::new(AssetId::new(), TimelineTime::ZERO, time(clip_frames)).unwrap(),
                AudioSourceComponentId::primary(),
            )
            .unwrap();
        let [scope] = sequence.audio_program.processing_scopes.as_mut_slice() else {
            panic!("expected the Clip's only processing scope");
        };
        scope.processors.processors.push(instance);
        let output = sequence.audio_program.outputs[0].id;
        let program = Arc::new(
            compile_audio_program(&sequence, AudioCompileRequest::program(output)).unwrap(),
        );
        let plan = Arc::new(
            PreparedAudioPlan::prepare_with_processor_resolver(
                program,
                render,
                AudioKernelBackend::ScalarReference,
                &resolver,
            )
            .unwrap(),
        );
        let mut session = AudioRenderSession::new(plan).unwrap();
        let census = Arc::new(native_child_census::Census::default());
        let registrar =
            mondrian_core::NativeChildSettlementRegistrar::try_new(census.clone()).unwrap();
        session.bind_native_child_settlement(&registrar).unwrap();
        drop(registrar);
        session
            .enter_state(AudioStateEntry {
                epoch: AudioContinuityEpoch::new(1),
                start_sample: 0,
            })
            .unwrap();
        let mut source = Impulse { clip_frames, next_read: 0 };
        let mut pcm = vec![0.0_f32; render.max_block_frames * 2];
        let mut start = 0;
        let mut early_tail_peak = 0.0_f32;
        let mut late_tail_peak = 0.0_f32;
        while start < render_end {
            let frames = usize::try_from(render_end - start).unwrap().min(render.max_block_frames);
            session
                .render_into(
                    &mut source,
                    AudioRenderRequest {
                        transport_activity: None,
                        start_sample: start,
                        frames,
                    },
                    &mut pcm[..frames * 2],
                )
                .unwrap();
            for (offset, frame) in pcm[..frames * 2].chunks_exact(2).enumerate() {
                assert!(frame.iter().all(|sample| sample.is_finite()));
                let sample = start + offset as i64;
                let peak = frame[0].abs().max(frame[1].abs());
                if (clip_frames..clip_frames + rate / 4).contains(&sample) {
                    early_tail_peak = early_tail_peak.max(peak);
                }
                if sample >= look_past_tail {
                    late_tail_peak = late_tail_peak.max(peak);
                }
            }
            start += frames as i64;
        }
        assert_eq!(source.next_read, clip_frames);
        assert!(
            early_tail_peak > 1e-6,
            "the admitted Clip rack produced no tail"
        );
        if hold_freeze {
            assert!(
                late_tail_peak > 1e-6,
                "frozen tail was truncated at the initial contract"
            );
        } else {
            assert_eq!(
                late_tail_peak, 0.0,
                "unfreezing did not restore the finite scope"
            );
        }
        drop(session);
        let settled = census.lock();
        assert!(!settled.unavailable);
        assert_eq!(
            (settled.scopes, settled.children, settled.settled),
            (0, 0, 1)
        );
    }
}

fn render_blocks(
    session: &mut AudioRenderSession,
    source: &mut Source,
    mut start: i64,
    blocks: &[(u16, &[f32])],
) -> i64 {
    for &(native_starts, reference) in blocks {
        let frames = reference.len();
        let pcm = render_window(session, source, start, frames);
        for (offset, (pair, &signal)) in pcm.chunks_exact(2).zip(reference).enumerate() {
            assert_eq!(
                pair,
                [f32::from(native_starts) / 32.0 + signal; 2],
                "sample {}",
                start + offset as i64
            );
        }
        start += frames as i64;
    }
    start
}

fn render_window(
    session: &mut AudioRenderSession,
    source: &mut Source,
    start_sample: i64,
    frames: usize,
) -> [f32; 8] {
    let mut pcm = [f32::NAN; 8];
    session
        .render_into(
            source,
            AudioRenderRequest { transport_activity: None, start_sample, frames },
            &mut pcm[..frames * 2],
        )
        .unwrap();
    pcm
}
