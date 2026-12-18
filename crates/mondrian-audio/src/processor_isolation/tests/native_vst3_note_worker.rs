//! Actual Product/Worker Note qualification, not canonical score/ledger execution.
//! Native IDs are supplied explicitly by this local caller. No Source, Note-slot
//! retirement, zero-input, whole-heap, RT or 100ms graceful-exit claim is made.
use super::super::supervisor::RetainedWorkerExits;
use super::*;
use crate::{
    AudioNoteCompletionPolicy, AudioNoteEndEvent, AudioNoteEvent, AudioNoteInputPayload,
    AudioProcessor, AudioProcessorFactory, AudioProcessorNoteInputContract,
    NativeAudioObjectObservation,
};
use mondrian_core::{AudioProcessorInstanceId, MusicalTimeReference, TimelineTime};
use mondrian_timeline::audio::AudioProcessorDefinitionRef;
use std::collections::BTreeMap;

const CLASS: &str = "6E4F05A12D8B4C639F017B42A4C2E611";
const BLOCK: usize = 4;
const AUDIT_BOUND: usize = 2 * 1024 * 1024;

struct Materials {
    helper: PathBuf,
    binary: PathBuf,
    directory: PathBuf,
}
impl Materials {
    fn load() -> Self {
        let file = |name| {
            let path = PathBuf::from(std::env::var_os(name).expect("explicit native material"));
            assert!(path.is_absolute() && path.is_file(), "{name}");
            path
        };
        let directory = PathBuf::from(
            std::env::var_os("MONDRIAN_VST3_MAIN_NOTE_AUDIT_DIR")
                .expect("external caller supplies a preexisting absolute audit directory"),
        );
        assert!(directory.is_absolute() && directory.is_dir());
        Self {
            helper: file("MONDRIAN_VST3_TEST_HELPER"),
            binary: file("MONDRIAN_VST3_NOTE_ORACLE_PLUGIN"),
            directory,
        }
    }
    fn probe(&self, render: AudioRenderContract, fail: u32) -> Vst3PluginRegistration {
        let registration = probe_vst3_plugin_registration(
            &self.helper,
            &self.binary,
            CLASS,
            render,
            Some(&configuration(fail)),
        )
        .expect("actual public restored-instance probe through normal Product");
        assert!(registration.parameters.is_empty());
        assert!(registration.auxiliary_inputs.buses.is_empty());
        assert_eq!(registration.event_bus_contract.inputs.len(), 2);
        assert!(registration.event_bus_contract.outputs.is_empty());
        let rows = registration.event_bus_contract.inputs.as_slice();
        assert_eq!(
            (
                rows[0].native_index,
                rows[0].channel_count,
                rows[0].host_active
            ),
            (0, 16, true)
        );
        assert!(!rows[1].host_active, "Aux Event stays inactive");
        registration
    }
}
fn render(rate: u32) -> AudioRenderContract {
    AudioRenderContract {
        sample_rate: rate,
        max_block_frames: BLOCK,
        processing_mode: AudioProcessingMode::Offline,
        ..test_render_contract()
    }
}
fn configuration(fail: u32) -> Vec<u8> {
    let mut component = b"MNE4".to_vec();
    component.extend_from_slice(&4_u32.to_le_bytes());
    component.extend_from_slice(&fail.to_le_bytes());
    let mut state = b"VST3HOST_STATE\0\0".to_vec();
    for value in [1_u32, 12, 12] {
        state.extend_from_slice(&value.to_le_bytes());
    }
    state.extend_from_slice(&component);
    state.extend_from_slice(&component);
    state
}
fn reference(rate: u32, near_max: bool) -> MusicalTimeReference {
    let (zero, duration) = if near_max {
        (
            TimelineTime::new(i64::MAX - 17, i64::from(rate)).unwrap(),
            TimelineTime::new(1, 2).unwrap(),
        )
    } else {
        (
            TimelineTime::new(-19, 7).unwrap(),
            TimelineTime::new(3, 4).unwrap(),
        )
    };
    MusicalTimeReference::new(zero, duration).unwrap()
}
fn spec(
    materials: &Materials,
    registration: &Vst3PluginRegistration,
    render: AudioRenderContract,
    fail: u32,
    reference: Option<MusicalTimeReference>,
    notes: bool,
) -> Result<IsolatedAudioProcessorWorkerSpec, AudioProcessorHostError> {
    resolve_spec(
        materials,
        registration,
        render,
        Some(&configuration(fail)),
        reference,
        notes,
    )
}
fn resolve_spec(
    materials: &Materials,
    registration: &Vst3PluginRegistration,
    render: AudioRenderContract,
    state: Option<&[u8]>,
    reference: Option<MusicalTimeReference>,
    notes: bool,
) -> Result<IsolatedAudioProcessorWorkerSpec, AudioProcessorHostError> {
    let resolver =
        Vst3AudioProcessorSpecResolver::new(materials.helper.clone(), [registration.clone()])
            .unwrap();
    let definition = AudioProcessorDefinitionRef::Vst3 {
        class_id: registration.class_id.clone(),
        vendor: registration.vendor.clone(),
        schema_version: 1,
        binary_sha256: Some(registration.binary_sha256),
    };
    resolver.resolve(
        AudioProcessorPrepareRequest::new(
            AudioProcessorOccurrence {
                instance_id: AudioProcessorInstanceId::new(),
                owner: AudioProcessorOccurrenceOwner::Output(ProgramOutputId::new()),
                insertion: AudioProcessorInsertionPoint::PreFader,
            },
            &definition,
            &BTreeMap::new(),
            state,
            render,
        )
        .with_note_input_requested(notes)
        .with_musical_time_reference(reference),
    )
}
fn assert_contract(spec: &IsolatedAudioProcessorWorkerSpec, enabled: bool) {
    let contract = &spec.note_input_contract;
    contract.validate().unwrap();
    let slots = if enabled {
        assert_eq!(
            contract.ports[0].completion,
            AudioNoteCompletionPolicy::SuccessfulOffBlock
        );
        assert_eq!(contract.ports.len(), 1);
        let port = &contract.ports[0];
        assert_eq!(port.port_key, "vst3.note-input.0");
        assert!(port.supports_pressure);
        assert_eq!(
            (port.native_id, port.native_index, port.channel_count),
            (0, 0, 16)
        );
        assert_eq!(
            (contract.limits.output_ends, contract.limits.live_voices),
            (0, 0)
        );
        assert_eq!(contract.limits.input_events, 4096);
        contract.limits.input_events
    } else {
        assert_eq!(*contract, AudioProcessorNoteInputContract::default());
        0
    };
    let layout = std::alloc::Layout::array::<vst3_host::midi::PluginEvent>(slots).unwrap();
    let actual = spec.native_lane.expect("actual native lane").adapter_note_input_storage();
    assert_eq!(
        (actual.bytes, actual.alignment),
        (layout.size(), layout.align()),
        "VST owns a typed Vec even at capacity zero; this is not CLAP's neutral zero layout"
    );
}

struct Io {
    main: Vec<f32>,
    notes: Vec<crate::AudioProcessorEvent>,
    end_attempts: usize,
    generated: Vec<crate::AudioGeneratedEvent>,
}
impl Io {
    fn new(frames: usize, notes: &[AudioNoteEvent]) -> Self {
        Self {
            main: vec![99.0; frames * 2],
            notes: notes.iter().copied().map(Into::into).collect(),
            end_attempts: 0,
            generated: Vec::new(),
        }
    }
}
impl AudioProcessorAudioIo for Io {
    fn try_push_generated_events(
        &mut self,
        notes: &mut dyn ExactSizeIterator<Item = crate::AudioGeneratedEvent>,
    ) -> bool {
        self.generated.extend(notes);
        true
    }
    fn performance_events(&self) -> &[crate::AudioProcessorEvent] {
        &self.notes
    }
    fn try_push_note_end(&mut self, _: AudioNoteEndEvent) -> bool {
        self.end_attempts += 1;
        false
    }
    fn main_layout(&self) -> AudioChannelLayout {
        AudioChannelLayout::Stereo
    }
    fn frames(&self) -> usize {
        self.main.len() / 2
    }
    fn main_interleaved(&mut self) -> &mut [f32] {
        &mut self.main
    }
    fn auxiliary_input(&self, _: &str) -> Option<AudioProcessorInputBus<'_>> {
        None
    }
    fn main_and_auxiliary_input(&mut self, _: &str) -> Option<AudioProcessorMainAndInputBuses<'_>> {
        None
    }
}

fn stochas_midi_thru_state(
    binary: &std::path::Path,
    render: AudioRenderContract,
) -> (String, Vec<u8>) {
    let details = vst3_host::get_detailed_plugin_info(binary).unwrap();
    let class = details
        .classes
        .iter()
        .find(|class| class.name == "Stochas" && class.category == "Audio Module Class")
        .unwrap();
    assert_eq!(class.version, "1.4.0");
    let state = {
        let mut host = vst3_host::Vst3Host::builder()
            .sample_rate(f64::from(render.sample_rate))
            .block_size(render.max_block_frames)
            .build()
            .unwrap();
        let plugin = host.load_plugin_class(binary, &class.class_id).unwrap();
        let mut state = plugin.save_state().unwrap();
        let field = br#"midipass val="1""#;
        let position = state.windows(field.len()).position(|value| value == field).unwrap();
        state[position + field.len() - 2] = b'3';
        state
    };
    (class.class_id.clone(), state)
}

#[test]
#[ignore = "requires a matching Product helper and the Stochas 1.4.0 native binary"]
fn stochas_generated_notes_leave_the_native_worker_with_pcm() {
    const FRAMES: usize = 137;
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_VST3_TEST_HELPER").expect("Product"));
    let binary =
        PathBuf::from(std::env::var_os("MONDRIAN_STOCHAS_VST3_BINARY").expect("Stochas binary"));
    let render = AudioRenderContract { max_block_frames: FRAMES, ..render(48_000) };
    let (class_id, state) = stochas_midi_thru_state(&binary, render);
    let registration =
        probe_vst3_plugin_registration(&helper, &binary, &class_id, render, Some(&state)).unwrap();
    assert!(registration
        .event_bus_contract
        .outputs
        .as_slice()
        .iter()
        .any(|bus| bus.host_active && bus.native_index == 0));
    let reference =
        MusicalTimeReference::new(TimelineTime::ZERO, TimelineTime::new(1, 2).unwrap()).unwrap();
    let resolver = Vst3AudioProcessorSpecResolver::new(helper, [registration.clone()]).unwrap();
    let definition = AudioProcessorDefinitionRef::Vst3 {
        class_id: registration.class_id.clone(),
        vendor: registration.vendor.clone(),
        schema_version: 1,
        binary_sha256: Some(registration.binary_sha256),
    };
    let spec = resolver
        .resolve(
            AudioProcessorPrepareRequest::new(
                AudioProcessorOccurrence {
                    instance_id: AudioProcessorInstanceId::new(),
                    owner: AudioProcessorOccurrenceOwner::Output(ProgramOutputId::new()),
                    insertion: AudioProcessorInsertionPoint::PreFader,
                },
                &definition,
                &BTreeMap::new(),
                Some(&state),
                render,
            )
            .with_musical_time_reference(Some(reference))
            .with_note_input_requested(true)
            .with_generated_note_capacity(2),
        )
        .unwrap();
    let factory = IsolatedAudioProcessorFactory::prepare(spec).unwrap();
    let output = factory.generated_note_output_contract().unwrap();
    assert_eq!(output.capacity, 2);
    let port = output.ports.iter().find(|port| port.port_key == "vst3.note-output.0").unwrap();
    let expected_port = port.native_index;
    let timeline = mondrian_core::PreparedMusicalTimeline::constant(
        AudioSampleRate::new(render.sample_rate).unwrap(),
        reference,
    );
    let mut worker = factory.create(None).unwrap();
    worker.enter_state(0).unwrap();
    let notes = [note(true, 65, 9, 0.625), note(false, 136, 9, 0.0)];
    for (start_sample, events) in [(0, notes.as_slice()), (FRAMES as i64, &[][..])] {
        let mut io = Io::new(FRAMES, events);
        let context = AudioProcessorProcessContext::new(
            AudioRenderRequest {
                transport_activity: Some(mondrian_core::TimelineTransportActivity::Playing),
                start_sample,
                frames: FRAMES,
            },
            AudioSampleRate::new(render.sample_rate).unwrap(),
            render.channel_layout,
            render.processing_mode,
            AudioKernelBackend::ScalarReference,
        )
        .with_prepared_musical_timeline(Some(&timeline));
        worker
            .process(
                context,
                &mut io,
                AudioParameterEventBatch::new(start_sample, FRAMES, &[], &[], &[]),
            )
            .unwrap();
        assert!(io.main.iter().all(|sample| *sample == 0.0));
        assert_eq!(io.generated.len(), events.len());
        for (actual, input) in io.generated.iter().zip(events) {
            let actual = actual.note().unwrap();
            let payload = actual.payload.into_input();
            assert_eq!(
                (
                    actual.port_index,
                    actual.sample_offset,
                    payload.edge_kind().unwrap(),
                    actual.channel,
                    actual.key,
                    actual.native_note_id
                ),
                (
                    expected_port,
                    input.sample_offset,
                    input.payload.edge_kind().unwrap(),
                    input.channel,
                    input.key,
                    -1
                )
            );
            assert!((payload.value() - input.payload.value()).abs() <= 1.0 / 127.0);
        }
    }
    drop(worker);
}
#[test]
#[ignore = "requires matching worker and the owned VST3 event echo oracle"]
fn installed_vst3_generated_pressure_preserves_signed_source_ids() {
    qualify_generated_vst3_events(false);
}

#[test]
#[ignore = "requires matching worker and the VST3 oracle with channel output enabled"]
fn installed_vst3_generated_channel_controls_preserve_sample_offsets_and_precision() {
    qualify_generated_vst3_events(true);
}

fn qualify_generated_vst3_events(channel_output: bool) {
    let materials = Materials::load();
    let render = render(48_000);
    let state = configuration(0);
    let registration = probe_vst3_plugin_registration(
        &materials.helper,
        &materials.binary,
        CLASS,
        render,
        Some(&state),
    )
    .unwrap();
    assert_eq!(registration.event_bus_contract.outputs.len(), 1);
    let reference =
        MusicalTimeReference::new(TimelineTime::ZERO, TimelineTime::new(1, 2).unwrap()).unwrap();
    let resolver =
        Vst3AudioProcessorSpecResolver::new(materials.helper, [registration.clone()]).unwrap();
    let definition = AudioProcessorDefinitionRef::Vst3 {
        class_id: registration.class_id.clone(),
        vendor: registration.vendor.clone(),
        schema_version: 1,
        binary_sha256: Some(registration.binary_sha256),
    };
    let notes = [
        note(true, 0, 9, 0.5),
        AudioNoteEvent {
            payload: AudioNoteInputPayload::Pressure(0.75),
            ..note(true, 1, 9, 0.0)
        },
        note(false, 3, 9, 0.0),
    ];
    let spec = resolver
        .resolve(
            AudioProcessorPrepareRequest::new(
                AudioProcessorOccurrence {
                    instance_id: AudioProcessorInstanceId::new(),
                    owner: AudioProcessorOccurrenceOwner::Output(ProgramOutputId::new()),
                    insertion: AudioProcessorInsertionPoint::PreFader,
                },
                &definition,
                &BTreeMap::new(),
                Some(&state),
                render,
            )
            .with_musical_time_reference(Some(reference))
            .with_note_input_requested(true)
            .with_generated_note_capacity(notes.len() + if channel_output { 5 } else { 0 }),
        )
        .unwrap();
    let factory = IsolatedAudioProcessorFactory::prepare(spec).unwrap();
    let port = &factory.generated_note_output_contract().unwrap().ports[0];
    assert!(port.pressure && port.channel_controls);
    let mut worker = factory.create(None).unwrap();
    worker.enter_state(0).unwrap();
    let mut io = Io::new(BLOCK, &notes);
    let timeline = mondrian_core::PreparedMusicalTimeline::constant(
        AudioSampleRate::new(render.sample_rate).unwrap(),
        reference,
    );
    let context = AudioProcessorProcessContext::new(
        AudioRenderRequest {
            transport_activity: Some(mondrian_core::TimelineTransportActivity::Playing),
            start_sample: 0,
            frames: BLOCK,
        },
        AudioSampleRate::new(render.sample_rate).unwrap(),
        render.channel_layout,
        render.processing_mode,
        AudioKernelBackend::ScalarReference,
    )
    .with_prepared_musical_timeline(Some(&timeline));
    worker
        .process(
            context,
            &mut io,
            AudioParameterEventBatch::new(0, BLOCK, &[], &[], &[]),
        )
        .unwrap();
    assert_pcm(&io, &[0.25, 0.375, 0.375, 0.0]);
    assert_eq!(
        io.generated.len(),
        notes.len() + if channel_output { 5 } else { 0 }
    );
    if channel_output {
        use crate::{
            AudioChannelEvent, AudioChannelPayload as Payload, AudioGeneratedEvent,
            AudioMidiValue as Value,
        };
        for (actual, payload) in io.generated[1..5].iter().zip([
            Payload::ControlChange { controller: 1, value: Value::Bits7(64) },
            Payload::ChannelPressure(Value::Bits7(81)),
            Payload::PitchBend(Value::Bits14(8201)),
            Payload::ProgramChangeMidi1(41),
        ]) {
            assert_eq!(
                *actual,
                AudioGeneratedEvent::Channel(AudioChannelEvent {
                    sample_offset: notes[0].sample_offset,
                    port_index: 0,
                    ump_group: 0,
                    channel: notes[0].channel,
                    payload,
                })
            );
        }
        let pressure = io.generated[5].note().unwrap();
        assert_eq!(
            pressure,
            crate::AudioGeneratedNote {
                sample_offset: notes[0].sample_offset,
                port_index: 0,
                ump_group: 0,
                key: notes[0].key,
                channel: notes[0].channel,
                native_note_id: -1,
                payload: crate::AudioGeneratedNotePayload::Pressure(91.0 / 127.0),
            }
        );
    }
    let native_notes = io.generated[..1]
        .iter()
        .chain(&io.generated[if channel_output { 6 } else { 1 }..]);
    for (actual, expected) in native_notes.zip(notes) {
        let actual = actual.note().unwrap();
        assert_eq!(actual.port_index, 0);
        assert_eq!(actual.ump_group, 0);
        assert_eq!(actual.native_note_id, -1000 - expected.native_note_id);
        assert_eq!(
            (actual.sample_offset, actual.channel, actual.key),
            (expected.sample_offset, expected.channel, expected.key)
        );
        assert_eq!(actual.payload.into_input(), expected.payload);
    }
}

#[test]
#[ignore = "requires matching product worker and official SDK mda-vst3"]
fn installed_vst3_program_change_matches_the_exact_dx10_preset_parameter() {
    use crate::{AudioChannelEvent, AudioChannelPayload, AudioParameterEvent};
    use mondrian_timeline::audio::AudioProcessorParameter;
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_VST3_TEST_HELPER").unwrap());
    let library = PathBuf::from(std::env::var_os("MONDRIAN_MDA_VST3_PLUGIN").unwrap());
    let reference =
        MusicalTimeReference::new(TimelineTime::ZERO, TimelineTime::new(1, 2).unwrap()).unwrap();
    let rate = 48_000;
    let frames = 256;
    let timeline = mondrian_core::PreparedMusicalTimeline::constant(
        AudioSampleRate::new(rate).unwrap(),
        reference,
    );
    for processing_mode in [AudioProcessingMode::Offline, AudioProcessingMode::Realtime] {
        let render = AudioRenderContract {
            sample_rate: rate,
            max_block_frames: frames,
            processing_mode,
            processor_session_scratch_budget_bytes: 64 * 1024 * 1024,
            ..test_render_contract()
        };
        let captured = super::super::vst3_discovery::probe_vst3_plugin_registration_with_state(
            &helper,
            &library,
            "5653544D4441786D6461206478313000",
            render,
            None,
            true,
        )
        .unwrap();
        let state = captured.captured_state.as_ref().unwrap();
        let admitted_channels =
            captured.registration.event_bus_contract.inputs.as_slice()[0].channel_count;
        let preset = captured
            .registration
            .parameters
            .iter()
            .find(|descriptor| descriptor.name == "Factory Presets")
            .unwrap();
        let id = preset.parameter_id().unwrap();
        let current = captured
            .current_values
            .iter()
            .find(|(native_id, _)| *native_id == preset.id)
            .unwrap()
            .1;
        let current_index = preset.author_scalar_from_normalized(current).unwrap() as u32;
        let count = u32::try_from(preset.step_count).unwrap() + 1;
        assert!((2..=128).contains(&count));
        let program = ((current_index + count / 2) % count) as u8;
        let mut parameter =
            AudioProcessorParameter::from_schema(preset.authoring_schema().unwrap()).unwrap();
        parameter.automation = None; // the state owns this lane unless this block supplies an event
        let parameters = BTreeMap::from([(id.clone(), parameter)]);
        let definition = AudioProcessorDefinitionRef::Vst3 {
            class_id: captured.registration.class_id.clone(),
            vendor: captured.registration.vendor.clone(),
            schema_version: 1,
            binary_sha256: Some(captured.registration.binary_sha256),
        };
        let resolver =
            Vst3AudioProcessorSpecResolver::new(helper.clone(), [captured.registration]).unwrap();
        let spec = resolver
            .resolve(
                AudioProcessorPrepareRequest::new(
                    AudioProcessorOccurrence {
                        instance_id: AudioProcessorInstanceId::new(),
                        owner: AudioProcessorOccurrenceOwner::Output(ProgramOutputId::new()),
                        insertion: AudioProcessorInsertionPoint::PreFader,
                    },
                    &definition,
                    &parameters,
                    Some(state),
                    render,
                )
                .with_musical_time_reference(Some(reference))
                .with_note_input_requested(true),
            )
            .unwrap();
        let factory = IsolatedAudioProcessorFactory::prepare(spec).unwrap();
        let render_preset = |mode: Option<AudioChannelPayload>, channel: u8, explicit: bool| {
            let mut worker = factory.create(None).unwrap();
            worker.enter_state(0).unwrap();
            let note = AudioNoteEvent { channel: 0, ..note(true, 17, 9, 0.625) };
            let mut io = Io::new(frames, &[note]);
            if let Some(payload) = mode {
                io.notes.insert(
                    0,
                    crate::AudioProcessorEvent::Channel(AudioChannelEvent {
                        sample_offset: 5,
                        port_index: 0,
                        ump_group: 0,
                        channel,
                        payload,
                    }),
                );
            }
            let ids = [id.clone()];
            let values = [AudioParameterEvent { sample_offset: 5, value: f64::from(program) }];
            let events = if explicit { &values[..] } else { &[] };
            let range = 0..events.len();
            let context = AudioProcessorProcessContext::new(
                AudioRenderRequest {
                    transport_activity: Some(mondrian_core::TimelineTransportActivity::Playing),
                    start_sample: 0,
                    frames,
                },
                AudioSampleRate::new(rate).unwrap(),
                render.channel_layout,
                processing_mode,
                AudioKernelBackend::ScalarReference,
            )
            .with_prepared_musical_timeline(Some(&timeline));
            worker.process(
                context,
                &mut io,
                AudioParameterEventBatch::new(
                    0,
                    frames,
                    &ids,
                    std::slice::from_ref(&range),
                    events,
                ),
            )?;
            assert!(io.main.iter().all(|sample| sample.is_finite()));
            Ok::<_, AudioProcessorHostError>(io.main)
        };
        let baseline = render_preset(None, 0, false).unwrap();
        let expected = render_preset(None, 0, true).unwrap();
        let difference = |a: &[f32], b: &[f32]| {
            a.iter().zip(b).map(|(x, y)| (x - y).abs()).fold(0.0_f32, f32::max)
        };
        assert!(
            difference(&baseline, &expected) > 1e-4,
            "distinct factory preset must change actual PCM"
        );
        for payload in [
            AudioChannelPayload::ProgramChangeMidi1(program),
            AudioChannelPayload::ProgramChangeMidi2 { program, bank: None },
        ] {
            let actual = render_preset(Some(payload), 0, false).unwrap();
            assert!(
                difference(&actual, &expected) < 1e-6,
                "{processing_mode:?} {payload:?}"
            );
            let invalid_channel = u8::try_from(admitted_channels).unwrap();
            assert!(
                matches!(
                    render_preset(Some(payload), invalid_channel, false),
                    Err(AudioProcessorHostError::InvalidContract(_))
                ),
                "reject channels beyond the native bus"
            );
        }
    }
}

#[test]
#[ignore = "requires matching product worker and official SDK AGain Simple"]
fn installed_vst3_meter_output_preserves_pcm_across_the_real_worker() {
    use crate::AudioParameterEvent;
    use mondrian_timeline::audio::AudioProcessorParameter;
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_VST3_TEST_HELPER").unwrap());
    let library = PathBuf::from(std::env::var_os("MONDRIAN_VST3_METER_TEST_PLUGIN").unwrap());
    let descriptors = scan_vst3_binary_descriptors(&helper, &library).unwrap();
    let descriptor =
        descriptors.iter().find(|descriptor| descriptor.name.contains("AGain")).unwrap();
    let rate = 48_000;
    let frames = 64;
    for processing_mode in [AudioProcessingMode::Offline, AudioProcessingMode::Realtime] {
        let render = AudioRenderContract {
            sample_rate: rate,
            max_block_frames: frames,
            processing_mode,
            processor_session_scratch_budget_bytes: 32 * 1024 * 1024,
            ..test_render_contract()
        };
        let captured = super::super::vst3_discovery::probe_vst3_plugin_registration_with_state(
            &helper,
            &library,
            &descriptor.class_id,
            render,
            None,
            true,
        )
        .unwrap();
        let state = captured.captured_state.as_ref().unwrap();
        assert!(captured
            .registration
            .parameters
            .iter()
            .any(|parameter| parameter.read_only && parameter.name == "VuPPM"));
        let mut parameters = BTreeMap::new();
        let mut values = BTreeMap::new();
        for (name, normalized) in [("Gain", 1.0), ("Bypass", 0.0)] {
            let descriptor = captured
                .registration
                .parameters
                .iter()
                .find(|parameter| parameter.name == name)
                .unwrap();
            let id = descriptor.parameter_id().unwrap();
            values.insert(
                id.clone(),
                descriptor.author_scalar_from_normalized(normalized).unwrap(),
            );
            let mut parameter =
                AudioProcessorParameter::from_schema(descriptor.authoring_schema().unwrap())
                    .unwrap();
            parameter.automation = None;
            parameters.insert(id, parameter);
        }
        let definition = AudioProcessorDefinitionRef::Vst3 {
            class_id: captured.registration.class_id.clone(),
            vendor: captured.registration.vendor.clone(),
            schema_version: 1,
            binary_sha256: Some(captured.registration.binary_sha256),
        };
        let resolver =
            Vst3AudioProcessorSpecResolver::new(helper.clone(), [captured.registration]).unwrap();
        let spec = resolver
            .resolve(AudioProcessorPrepareRequest::new(
                AudioProcessorOccurrence {
                    instance_id: AudioProcessorInstanceId::new(),
                    owner: AudioProcessorOccurrenceOwner::Output(ProgramOutputId::new()),
                    insertion: AudioProcessorInsertionPoint::PreFader,
                },
                &definition,
                &parameters,
                Some(state),
                render,
            ))
            .unwrap();
        let factory = IsolatedAudioProcessorFactory::prepare(spec).unwrap();
        let mut worker = factory.create(None).unwrap();
        worker.enter_state(0).unwrap();
        let ids: Vec<_> = values.keys().cloned().collect();
        let events: Vec<_> = values
            .values()
            .map(|&value| AudioParameterEvent { sample_offset: 0, value })
            .collect();
        let ranges: Vec<_> = (0..events.len()).map(|index| index..index + 1).collect();
        for (index, amplitude) in [0.25_f32, 0.75, 0.0, 0.5, 0.5].into_iter().enumerate() {
            let start = (index * frames) as i64;
            let mut io = Io::new(frames, &[]);
            io.main.fill(amplitude);
            let context = AudioProcessorProcessContext::new(
                AudioRenderRequest {
                    transport_activity: Some(mondrian_core::TimelineTransportActivity::Playing),
                    start_sample: start,
                    frames,
                },
                AudioSampleRate::new(rate).unwrap(),
                render.channel_layout,
                processing_mode,
                AudioKernelBackend::ScalarReference,
            );
            worker
                .process(
                    context,
                    &mut io,
                    AudioParameterEventBatch::new(start, frames, &ids, &ranges, &events),
                )
                .unwrap();
            assert!(
                io.main.iter().all(|sample| (*sample - amplitude).abs() < 1e-6),
                "{processing_mode:?} meter block {index}"
            );
        }
    }
}

fn note(on: bool, offset: u32, id: i32, velocity: f64) -> AudioNoteEvent {
    AudioNoteEvent {
        ump_group: 0,
        sample_offset: offset,
        payload: if on {
            AudioNoteInputPayload::On(velocity)
        } else {
            AudioNoteInputPayload::Off(velocity)
        },
        port_index: 0,
        channel: 3,
        key: 61,
        native_note_id: id,
    }
}
fn context(
    start: i64,
    frames: usize,
    rate: u32,
    timeline: Option<&mondrian_core::PreparedMusicalTimeline>,
) -> AudioProcessorProcessContext<'_> {
    AudioProcessorProcessContext::new(
        AudioRenderRequest {
            transport_activity: None,
            start_sample: start,
            frames,
        },
        AudioSampleRate::new(rate).unwrap(),
        AudioChannelLayout::Stereo,
        AudioProcessingMode::Offline,
        AudioKernelBackend::ScalarReference,
    )
    .with_prepared_musical_timeline(timeline)
}
fn process(
    processor: &mut dyn AudioProcessor,
    start: i64,
    frames: usize,
    rate: u32,
    reference: Option<MusicalTimeReference>,
    io: &mut Io,
) -> Result<(), AudioProcessorHostError> {
    let timeline = reference.map(|reference| {
        mondrian_core::PreparedMusicalTimeline::constant(
            AudioSampleRate::new(rate).unwrap(),
            reference,
        )
    });
    processor.process(
        context(start, frames, rate, timeline.as_ref()),
        io,
        AudioParameterEventBatch::new(start, frames, &[], &[], &[]),
    )
}
fn assert_pcm(io: &Io, left: &[f32]) {
    assert_eq!(
        io.end_attempts, 0,
        "SuccessfulOffBlock emits no invented native End"
    );
    assert_eq!(io.main.len(), left.len() * 2);
    for (pair, &left) in io.main.chunks_exact(2).zip(left) {
        let right = if left == 0.0 { 0.0 } else { -left * 0.5 };
        assert_eq!(
            [pair[0].to_bits(), pair[1].to_bits()],
            [left.to_bits(), right.to_bits()]
        );
    }
}

// The sole processor remains the real Factory-created object. This helper only
// retains its exit observation and an audit byte-prefix boundary.
struct Subject {
    processor: Box<dyn AudioProcessor>,
    object: NativeAudioObjectObservation,
    exits: RetainedWorkerExits,
    path: PathBuf,
    prefix: usize,
}
impl Subject {
    fn create(materials: &Materials, spec: IsolatedAudioProcessorWorkerSpec, start: i64) -> Self {
        assert_contract(&spec, true);
        let expected = spec.note_input_contract.clone();
        let exits = RetainedWorkerExits::default();
        let mut factory = IsolatedAudioProcessorFactory::prepare(spec)
            .expect("real validation launch and original strict shutdown");
        Arc::get_mut(&mut factory).unwrap().retained_create_test_hook = Some(exits.hook());
        assert_eq!(factory.note_input_contract(), expected);
        let mut processor = factory.create(None).expect("actual Product Note Worker Ready");
        let object = processor.native_audio_object_observation().unwrap().unwrap();
        assert_ne!(object.process_id().get(), std::process::id());
        let path = materials.directory.join(format!("mne4-{}.audit", object.process_id().get()));
        let prefix = match std::fs::metadata(&path) {
            Ok(metadata) => usize::try_from(metadata.len()).unwrap(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
            Err(error) => panic!("audit metadata: {error}"),
        };
        assert!(prefix <= AUDIT_BOUND);
        processor
            .enter_state(start)
            .expect("first local signal entry, not a canonical epoch");
        assert_eq!(
            processor.native_audio_object_observation().unwrap(),
            Some(object),
            "the first Note entry preserves its actual Ready object"
        );
        Self { processor, object, exits, path, prefix }
    }
    fn same_object(&mut self) {
        assert_eq!(
            self.processor.native_audio_object_observation().unwrap(),
            Some(self.object)
        );
    }
    fn finish(self, calls: &[(i32, i32, u32, u32)], tuples: &[[u8; 48]], rate: u32) {
        let Self { processor, object, exits, path, prefix } = self;
        drop(processor);
        exits.take(object.process_id().get()).assert_exit_zero();
        let length = std::fs::metadata(&path)
            .expect("actual component termination published audit")
            .len();
        assert!(length <= AUDIT_BOUND as u64 && length >= prefix as u64);
        let bytes = std::fs::read(path).unwrap();
        assert!(bytes.len() <= AUDIT_BOUND && bytes.len() >= prefix);
        let actual = audit(&bytes[prefix..], object.process_id().get());
        assert_eq!(actual.0, f64::from(rate).to_bits());
        assert_eq!(
            actual.1, calls,
            "full exact native calls; pure refusal performed none"
        );
        assert_eq!(
            actual.2, tuples,
            "literal raw tuples from this same Product child"
        );
    }
}
fn u32_at(bytes: &[u8], index: usize) -> u32 {
    u32::from_le_bytes(bytes[index..index + 4].try_into().unwrap())
}
pub(super) type NativeCall = (i32, i32, u32, u32);
pub(super) fn audit(bytes: &[u8], pid: u32) -> (u64, Vec<NativeCall>, Vec<[u8; 48]>) {
    audit_with_mode(bytes, pid, 4)
}
pub(super) fn audit_with_mode(
    bytes: &[u8],
    pid: u32,
    expected_mode: u32,
) -> (u64, Vec<NativeCall>, Vec<[u8; 48]>) {
    assert!(bytes.len() >= 80 && bytes.len() <= AUDIT_BOUND);
    assert_eq!(&bytes[..4], b"MNA4");
    assert_eq!(u32_at(bytes, 4), 4);
    assert_eq!(
        u32_at(bytes, 8) as usize,
        bytes.len(),
        "exactly one complete physical component lifetime"
    );
    match expected_mode {
        4 => assert_eq!(u32_at(bytes, 12), 4),
        6 => assert_eq!(u32_at(bytes, 12), 6),
        _ => panic!("unsupported owned audit mode"),
    }
    assert_eq!(u32_at(bytes, 16), pid);
    assert_eq!(u32_at(bytes, 20), 1);
    assert_ne!(u64::from_le_bytes(bytes[24..32].try_into().unwrap()), 0);
    assert_eq!(u32_at(bytes, 32), 1);
    match expected_mode {
        4 => assert_eq!(u32_at(bytes, 36), 7),
        6 => assert_eq!(u32_at(bytes, 36), 6),
        _ => unreachable!(),
    }
    assert_eq!(u32_at(bytes, 48), BLOCK as u32);
    let (calls, events) = (u32_at(bytes, 52) as usize, u32_at(bytes, 56) as usize);
    assert_eq!((u32_at(bytes, 60), u32_at(bytes, 64)), (1024, 8192));
    assert!(u32_at(bytes, 68) >= 16 && u32_at(bytes, 72) >= 48);
    assert_eq!(u32_at(bytes, 76), 0);
    assert!(calls <= 1024 && events <= 8192);
    assert_eq!(bytes.len(), 80 + calls * 16 + events * 48);
    let history = bytes[80..80 + calls * 16]
        .chunks_exact(16)
        .map(|row| {
            (
                i32::from_le_bytes(row[..4].try_into().unwrap()),
                i32::from_le_bytes(row[4..8].try_into().unwrap()),
                u32_at(row, 8),
                u32_at(row, 12),
            )
        })
        .collect();
    let tuples = bytes[80 + calls * 16..]
        .chunks_exact(48)
        .map(|row| row.try_into().unwrap())
        .collect();
    (
        u64::from_le_bytes(bytes[40..48].try_into().unwrap()),
        history,
        tuples,
    )
}
fn tuple(call: u32, note: AudioNoteEvent, ppq_bits: u64) -> [u8; 48] {
    // Independent literal raw Event layout, not either production conversion.
    let mut row = [0_u8; 48];
    row[..4].copy_from_slice(&call.to_le_bytes()); // bus index0 at4..8
    row[8..12].copy_from_slice(&(note.sample_offset as i32).to_le_bytes());
    row[12..20].copy_from_slice(&ppq_bits.to_le_bytes()); // flags0 at20..22
    let kind = match note.payload {
        AudioNoteInputPayload::On(_) | AudioNoteInputPayload::OnTuned { .. } => 0_u16,
        AudioNoteInputPayload::Off(_) => 1,
        other => panic!("unexpected edge payload {other:?}"),
    };
    row[22..24].copy_from_slice(&kind.to_le_bytes());
    row[24..26].copy_from_slice(&i16::from(note.channel).to_le_bytes());
    row[26..28].copy_from_slice(&i16::from(note.key).to_le_bytes());
    row[32..36].copy_from_slice(&(note.payload.value() as f32).to_bits().to_le_bytes()); // length0 at36..40
    row[40..44].copy_from_slice(&note.native_note_id.to_le_bytes());
    row
}

#[test]
#[ignore = "requires matching Product worker, owned MNE4 and an absolute temporary audit directory"]
fn installed_vst3_note_worker_delivers_literal_ppq_pcm_and_complete_same_pid_audit() {
    let materials = Materials::load();
    // Independent exact-Fraction binary64 results for offsets0,3,4,8.
    const Q: [[[u64; 4]; 2]; 2] = [
        [
            [
                0x400cf2c1c345a6f2,
                0x400cf2f151373595,
                0x400cf3012b326521,
                0x400cf340931f2351,
            ],
            [
                0x3f07c6f8c751f177,
                0x3f27c6f8c751f177,
                0x3f2db8b6f9266dd5,
                0x3f3abfd7e03c2fa6,
            ],
        ],
        [
            [
                0x400cf2d7a85bcd6b,
                0x400cf303592b5545,
                0x400cf311e970828d,
                0x400cf34c2a8537b0,
            ],
            [
                0x3f05d867c3ece2a5,
                0x3f25d867c3ece2a5,
                0x3f2b4e81b4e81b4f,
                0x3f389374bc6a7efa,
            ],
        ],
    ];
    for (r, rate) in [44_100, 48_000].into_iter().enumerate() {
        let render = render(rate);
        let registration = materials.probe(render, 0);
        for near_max in [false, true] {
            let reference = reference(rate, near_max);
            let start = if near_max { i64::MAX - 16 } else { -17 };
            let spec = spec(&materials, &registration, render, 0, Some(reference), true)
                .expect("local VST3 Note worker must admit explicit anchored Main bus zero");
            let mut subject = Subject::create(&materials, spec, start);
            let events = [
                note(true, 0, 10, 0.5),
                note(false, 3, 10, 0.125),
                AudioNoteEvent {
                    payload: AudioNoteInputPayload::OnTuned {
                        velocity: 0.25,
                        semitones: -323.0 / 512.0,
                    },
                    ..note(true, 0, 11, 0.25)
                },
                note(false, 0, 11, 0.125),
            ];
            let mut first = Io::new(4, &events[..2]);
            process(
                subject.processor.as_mut(),
                start,
                4,
                rate,
                Some(reference),
                &mut first,
            )
            .unwrap();
            assert_pcm(&first, &[0.25, 0.25, 0.25, 0.0]);
            subject.same_object();
            let mut second = Io::new(4, &events[2..3]);
            process(
                subject.processor.as_mut(),
                start + 4,
                4,
                rate,
                Some(reference),
                &mut second,
            )
            .unwrap();
            assert_pcm(&second, &[0.125; 4]);
            subject.same_object();
            let mut third = Io::new(1, &events[3..]);
            process(
                subject.processor.as_mut(),
                start + 8,
                1,
                rate,
                Some(reference),
                &mut third,
            )
            .unwrap();
            assert_pcm(&third, &[0.0]);
            subject.same_object();
            let mut empty = Io::new(1, &[]);
            process(
                subject.processor.as_mut(),
                start + 9,
                1,
                rate,
                Some(reference),
                &mut empty,
            )
            .unwrap();
            assert_pcm(&empty, &[0.0]);
            subject.same_object();
            let q = Q[r][usize::from(near_max)];
            let mut pitched_on = tuple(2, events[2], q[2]);
            pitched_on[28..32].copy_from_slice(&(-63.0_f32 - 11.0 / 128.0).to_le_bytes());
            subject.finish(
                &[(4, 0, 0, 2), (4, 0, 2, 1), (1, 0, 3, 1), (1, 0, 4, 0)],
                &[
                    tuple(1, events[0], q[0]),
                    tuple(1, events[1], q[1]),
                    pitched_on,
                    tuple(3, events[3], q[3]),
                ],
                rate,
            );
        }
    }
}

#[test]
#[ignore = "requires normal Product and the owned Note oracle with default auxiliary event activation"]
fn installed_vst3_note_worker_routes_two_activated_event_buses() {
    let materials = Materials::load();
    let render = render(48_000);
    let reference = reference(render.sample_rate, false);
    let registration =
        probe_vst3_plugin_registration(&materials.helper, &materials.binary, CLASS, render, None)
            .expect("probe both independently activated native event buses");
    let spec = resolve_spec(
        &materials,
        &registration,
        render,
        None,
        Some(reference),
        true,
    )
    .expect("resolve both active inputs through the original Note contract");
    let contract = spec.note_input_contract.clone();
    assert_eq!(contract.ports.len(), 2);
    assert_eq!(contract.ports[0].port_key, "vst3.note-input.0");
    assert_eq!(contract.ports[1].port_key, "vst3.note-input.1");
    assert!(registration
        .event_bus_contract
        .inputs
        .as_slice()
        .iter()
        .all(|row| row.host_active));

    let exits = RetainedWorkerExits::default();
    let mut factory = IsolatedAudioProcessorFactory::prepare(spec).unwrap();
    Arc::get_mut(&mut factory).unwrap().retained_create_test_hook = Some(exits.hook());
    assert_eq!(factory.note_input_contract(), contract);
    let mut processor = factory.create(None).unwrap();
    let object = processor.native_audio_object_observation().unwrap().unwrap();
    processor.enter_state(0).unwrap();
    let events = [
        note(true, 0, 10, 0.5),
        AudioNoteEvent { port_index: 1, ..note(true, 1, 11, 0.5) },
        AudioNoteEvent {
            payload: AudioNoteInputPayload::Pressure(0.25),
            ..note(true, 2, 10, 0.0)
        },
        AudioNoteEvent {
            port_index: 1,
            payload: AudioNoteInputPayload::Pressure(0.75),
            ..note(true, 3, 11, 0.0)
        },
        note(false, 4, 10, 0.0),
        AudioNoteEvent { port_index: 1, ..note(false, 5, 11, 0.0) },
    ];
    let mut io = Io::new(4, &events[..4]);
    process(
        processor.as_mut(),
        0,
        4,
        render.sample_rate,
        Some(reference),
        &mut io,
    )
    .unwrap();
    // The native oracle weights each voice by its physical bus index.
    assert_pcm(&io, &[0.25, 0.75, 0.625, 0.875]);
    let releases = events[4..]
        .iter()
        .map(|event| AudioNoteEvent { sample_offset: event.sample_offset - 4, ..*event })
        .collect::<Vec<_>>();
    let mut io = Io::new(2, &releases);
    process(
        processor.as_mut(),
        4,
        2,
        render.sample_rate,
        Some(reference),
        &mut io,
    )
    .unwrap();
    assert_pcm(&io, &[0.75, 0.0]);
    assert_eq!(
        processor.native_audio_object_observation().unwrap(),
        Some(object)
    );
    drop(processor);
    exits.take(object.process_id().get()).assert_exit_zero();
}

#[test]
#[ignore = "requires current normal Product IPC17 and owned MNE4 library; cold contracts and pure parent refusals only"]
fn installed_vst3_note_worker_refuses_incompatible_contracts_before_consumption() {
    let materials = Materials::load();
    let render = render(48_000);
    let registration = materials.probe(render, 0);
    let reference = reference(48_000, false);
    assert!(
        matches!(spec(&materials, &registration, render, 0, None, true),
        Err(AudioProcessorHostError::Unavailable(detail)) if detail == "VST3 Note input requires a musical time reference")
    );
    for reference in [None, Some(reference)] {
        let ordinary = spec(&materials, &registration, render, 0, reference, false).unwrap();
        assert_contract(&ordinary, false); // NoNote is explicit prepare state, not empty block.
    }
    for output in [false, true] {
        let mut invalid = registration.clone();
        if output {
            invalid.event_bus_contract.outputs =
                Vst3EventBusContractRows::try_from_slice(&[Vst3EventBusContractRow {
                    native_index: 0,
                    role: Vst3EventBusRole::Main,
                    channel_count: 16,
                    default_active: false,
                    host_active: false,
                }])
                .unwrap();
        } else {
            invalid.event_bus_contract.inputs.as_mut_slice()[0].host_active = false;
        }
        let expected = if output {
            "VST3 Note input with event outputs requires output routing"
        } else {
            "VST3 Note input requires an active event input bus"
        };
        assert!(matches!(
            spec(&materials, &invalid, render, 0, Some(reference), true),
            Err(AudioProcessorHostError::Unavailable(detail)) if detail == expected
        ));
    }
    let admitted = spec(&materials, &registration, render, 0, Some(reference), true).unwrap();
    let mut subject = Subject::create(&materials, admitted, -17);
    let valid = note(true, 0, 10, 0.5);
    let wrong = MusicalTimeReference::new(
        TimelineTime::new(-20, 7).unwrap(),
        TimelineTime::new(3, 4).unwrap(),
    )
    .unwrap();
    for reference in [None, Some(wrong)] {
        let mut io = Io::new(4, &[valid]);
        let before = io.main.clone();
        assert!(
            matches!(process(subject.processor.as_mut(), -17, 4, 48_000, reference, &mut io),
            Err(AudioProcessorHostError::InvalidContract(detail)) if detail == "isolated processor musical reference changed")
        );
        assert_eq!(io.main, before);
        subject.same_object();
    }
    let mut bad_batches = Vec::new();
    for field in 0..5 {
        let mut last = note(false, 3, 10, 0.125);
        match field {
            0 => last.port_index = 1,
            1 => last.channel = 16,
            2 => last.sample_offset = 4,
            3 => last.payload = AudioNoteInputPayload::Off(f64::NAN),
            _ => last.native_note_id = -1,
        }
        bad_batches.push(vec![valid, last]);
    }
    bad_batches.push(vec![note(true, 1, 10, 0.5), note(false, 0, 10, 0.125)]);
    bad_batches.push(vec![valid; 4097]);
    for notes in bad_batches {
        let mut io = Io::new(4, &notes);
        let before = io.main.clone();
        assert!(matches!(
            process(
                subject.processor.as_mut(),
                -17,
                4,
                48_000,
                Some(reference),
                &mut io
            ),
            Err(AudioProcessorHostError::InvalidContract(_))
        ));
        assert_eq!(io.main, before);
        assert_eq!(io.end_attempts, 0);
        subject.same_object();
    }
    let events = [valid, note(false, 3, 10, 0.125)];
    let mut io = Io::new(4, &events);
    process(
        subject.processor.as_mut(),
        -17,
        4,
        48_000,
        Some(reference),
        &mut io,
    )
    .unwrap();
    assert_pcm(&io, &[0.25, 0.25, 0.25, 0.0]);
    subject.same_object();
    subject.finish(
        &[(4, 0, 0, 2)],
        &[
            tuple(1, events[0], 0x400cf2d7a85bcd6b),
            tuple(1, events[1], 0x400cf303592b5545),
        ],
        48_000,
    );
}

#[test]
#[ignore = "requires current normal Product IPC17 and owned MNE4 library; parent fail-closed, no failed-tail audit guarantee"]
fn installed_vst3_note_worker_failures_do_not_replay_or_rebuild() {
    let materials = Materials::load();
    let render = render(48_000);
    let reference = reference(48_000, false);
    for native_failure in [true, false] {
        let fail = if native_failure { 2 } else { 0 };
        let registration = materials.probe(render, fail);
        let admitted = spec(
            &materials,
            &registration,
            render,
            fail,
            Some(reference),
            true,
        )
        .unwrap();
        let mut subject = Subject::create(&materials, admitted, -17);
        let mut prefix = Io::new(4, &[note(true, 0, 10, 0.5), note(false, 3, 10, 0.125)]);
        process(
            subject.processor.as_mut(),
            -17,
            4,
            48_000,
            Some(reference),
            &mut prefix,
        )
        .unwrap();
        assert_pcm(&prefix, &[0.25, 0.25, 0.25, 0.0]);
        subject.same_object();
        let mut failed = Io::new(4, &[note(true, 0, 11, 0.25)]);
        let original = failed.main.clone();
        if native_failure {
            let error = process(
                subject.processor.as_mut(),
                -13,
                4,
                48_000,
                Some(reference),
                &mut failed,
            )
            .unwrap_err();
            assert!(matches!(
                error,
                AudioProcessorHostError::WorkerFailed { operation: "block processing", detail }
                    if detail == "audio processor block execution failed: VST3 processing failed: Plugin process() failed: 0x1"
            ));
        } else {
            // This direct factory owner never performed Bind. Repeated entry
            // cannot replace an unauthorised producer; -17 is a legal signal
            // coordinate, not a canonical public-origin refusal.
            let error = subject.processor.enter_state(-17).unwrap_err();
            assert!(
                matches!(error, AudioProcessorHostError::WorkerFailed { operation: "state entry", detail }
                if detail == "audio processor state entry failed: VST3 Note reentry requires its current bound producer")
            );
        }
        assert_eq!(failed.main, original);
        for _ in 0..2 {
            assert!(matches!(
                process(
                    subject.processor.as_mut(),
                    -13,
                    4,
                    48_000,
                    Some(reference),
                    &mut failed
                ),
                Err(AudioProcessorHostError::PoisonedInstance)
            ));
            assert!(matches!(
                subject.processor.native_audio_object_observation(),
                Err(AudioProcessorHostError::PoisonedInstance)
            ));
            assert!(matches!(
                subject.processor.enter_state(-17),
                Err(AudioProcessorHostError::PoisonedInstance)
            ));
            assert_eq!(failed.main, original);
        }
        // Failed is transmitted before scope join/termination. The parent can
        // kill first, so no mandatory MNA4/failed-tail tuple claim is possible.
        // We prove parent terminal non-reuse, not child teardown completion.
        let Subject { processor, object, exits, .. } = subject;
        drop(processor);
        let _ = exits.take(object.process_id().get()).settled_status();
    }
}

#[test]
#[ignore = "requires Product worker, Stochas 1.4.0 and SDK 3.8.0 mda DX10"]
fn stochas_routes_note_events_to_mda_dx10_through_the_product_session() {
    for mode in [
        crate::AudioProcessingMode::Offline,
        crate::AudioProcessingMode::Realtime,
    ] {
        qualify_dx10_note_route(mode, Vst3NoteProducer::Stochas, false);
    }
}

#[test]
#[ignore = "requires Product worker, Stochas 1.4.0 and SDK 3.8.0 mda DX10"]
fn stochas_routes_generated_notes_inside_nested_sequence() {
    for mode in [
        crate::AudioProcessingMode::Offline,
        crate::AudioProcessingMode::Realtime,
    ] {
        qualify_dx10_note_route(mode, Vst3NoteProducer::Stochas, true);
    }
}

#[test]
#[ignore = "requires released MidiFlux VST3, Product worker and SDK mda DX10"]
fn midiflux_routes_authored_notes_through_mixed_vst3_ports() {
    for mode in [
        crate::AudioProcessingMode::Offline,
        crate::AudioProcessingMode::Realtime,
    ] {
        qualify_dx10_note_route(mode, Vst3NoteProducer::MidiFlux, false);
    }
}

enum Vst3NoteProducer {
    Stochas,
    MidiFlux,
}

fn qualify_dx10_note_route(
    mode: crate::AudioProcessingMode,
    producer: Vst3NoteProducer,
    nested: bool,
) {
    use crate::{
        AudioContinuityEpoch, AudioMediaResolver, AudioProgramRuntime, AudioRuntimeResourceGrant,
        AudioStateEntry, ResolvedAudioSource,
    };
    use mondrian_core::{
        AssetId, AudioNoteId, AudioNoteLaneId, AudioOwnerInstallationSource, AudioRouteId,
        AudioSourceComponentId, AuthoringList, ExecutionCancellationToken,
        TimelineTransportActivity,
    };
    use mondrian_timeline::audio::{
        AudioNote, AudioNoteLane, AudioNoteTarget, AudioProcessorInstance, AudioProcessorNoteRoute,
        AudioRouteSource,
    };
    use mondrian_timeline::{Clip, Sequence};

    struct NoMedia;
    impl AudioMediaResolver for NoMedia {
        fn resolve(
            &self,
            _: AssetId,
            _: AudioSourceComponentId,
            _: u32,
        ) -> Result<ResolvedAudioSource, String> {
            panic!("the native Note chain contains no media")
        }
    }
    const FRAMES: usize = 256;
    const BLOCKS: usize = 16;
    const ON: usize = 65;
    const OFF: usize = FRAMES + 126;
    const DX10: &str = "5653544D4441786D6461206478313000";
    let file = |name| {
        let path = PathBuf::from(std::env::var_os(name).expect("explicit native fixture material"));
        assert!(path.is_absolute() && path.is_file(), "{name}");
        path
    };
    let helper = file("MONDRIAN_VST3_TEST_HELPER");
    let mda = file("MONDRIAN_MDA_VST3_PLUGIN");
    let render = AudioRenderContract {
        max_block_frames: FRAMES,
        processing_mode: mode,
        processor_session_scratch_budget_bytes: 64 * 1024 * 1024,
        ..render(48_000)
    };
    let transpose = matches!(producer, Vst3NoteProducer::MidiFlux);
    let (binary, class_id, state) = match producer {
        Vst3NoteProducer::Stochas => {
            let binary = file("MONDRIAN_STOCHAS_VST3_BINARY");
            let (class, state) = stochas_midi_thru_state(&binary, render);
            (binary, class, Some(state))
        }
        Vst3NoteProducer::MidiFlux => {
            let binary = file("MONDRIAN_MIDIFLUX_VST3");
            let class = "ABCDEF019182FAEB4D5459414D466C78";
            let captured = super::super::vst3_discovery::probe_vst3_plugin_registration_with_state(
                &helper, &binary, class, render, None, true,
            )
            .unwrap()
            .captured_state
            .expect("MidiFlux default state");
            (
                binary,
                class.into(),
                Some(super::midiflux_transpose_state(captured)),
            )
        }
    };
    let source =
        probe_vst3_plugin_registration(&helper, &binary, &class_id, render, state.as_deref())
            .unwrap();
    let target = probe_vst3_plugin_registration(&helper, &mda, DX10, render, None).unwrap();
    let instance =
        |registration: &Vst3PluginRegistration, state: Option<Vec<u8>>| AudioProcessorInstance {
            id: AudioProcessorInstanceId::new(),
            bypassed: false,
            definition: AudioProcessorDefinitionRef::Vst3 {
                class_id: registration.class_id.clone(),
                vendor: registration.vendor.clone(),
                schema_version: 1,
                binary_sha256: Some(registration.binary_sha256),
            },
            parameters: Default::default(),
            opaque_state: state.map(AuthoringList::from),
        };
    let processors = IsolatedAudioProcessorResolver::new(Arc::new(
        Vst3AudioProcessorSpecResolver::new(helper, [source.clone(), target.clone()]).unwrap(),
    ));

    let run = |routed: bool, nested: bool| {
        let mut sequence = Sequence::new("actual generated VST3 Note chain");
        sequence.settings.audio_channel_layout = render.channel_layout;
        sequence.audio_program.set_constant_musical_time_reference(Some(
            MusicalTimeReference::new(TimelineTime::ZERO, TimelineTime::new(1, 2).unwrap())
                .unwrap(),
        ));
        let instrument_track = sequence.audio_tracks[0].id;
        let upstream_track = sequence.audio_tracks[1].id;
        let instrument = instance(&target, None);
        let instrument_id = instrument.id;
        sequence
            .audio_program
            .track_channels
            .get_mut(&instrument_track)
            .unwrap()
            .strip
            .pre_fader
            .processors
            .push(instrument);
        sequence.audio_program.routes.retain(|route| {
            matches!(route.source, AudioRouteSource::Track { track_id, .. } if track_id == instrument_track)
        });
        let (track_id, processor_id) = if routed {
            let producer = instance(&source, state.clone());
            let source_id = producer.id;
            sequence
                .audio_program
                .track_channels
                .get_mut(&upstream_track)
                .unwrap()
                .strip
                .pre_fader
                .processors
                .push(producer);
            sequence.audio_program.note_routes.push(AudioProcessorNoteRoute {
                id: AudioRouteId::new(),
                source_id,
                output_port_key: "vst3.note-output.0".into(),
                target_id: instrument_id,
                input_port_key: "vst3.note-input.0".into(),
                enabled: true,
            });
            (upstream_track, source_id)
        } else {
            (instrument_track, instrument_id)
        };
        let time =
            |sample| TimelineTime::new(sample as i64, i64::from(render.sample_rate)).unwrap();
        sequence.audio_program.note_lanes.push(AudioNoteLane {
            schema_version: 1,
            id: AudioNoteLaneId::new(),
            target: AudioNoteTarget {
                track_id,
                processor_id,
                input_port_key: "vst3.note-input.0".into(),
            },
            notes: AuthoringList::from([AudioNote {
                id: AudioNoteId::new(),
                start: time(ON),
                end: time(OFF),
                channel: 0,
                key: if transpose && !routed {
                    60 + super::MIDIFLUX_TRANSPOSE
                } else {
                    60
                },
                on_velocity: 1.0,
                off_velocity: 0.0,
                initial_pressure: None,
                pressure_points: None,
                initial_tuning: None,
                parameter_modulations: None,
                tuning_points: None,
            }]),
        });
        // Shift by a partial block so the parent cannot reuse its own sample
        // offsets as the child's execution clock.
        let placement = if nested { FRAMES / 2 } else { 0 };
        let mut root = Sequence::new("Parent of generated VST3 Note graph");
        root.settings.audio_channel_layout = render.channel_layout;
        let (program, children) = if nested {
            let placed = Clip::new_nested_sequence(
                sequence.id,
                time(placement),
                time(BLOCKS * FRAMES),
                None,
            )
            .unwrap();
            root.add_nested_audio_clip(
                root.audio_tracks[0].id,
                placed,
                sequence.audio_program.outputs[0].id,
            )
            .unwrap();
            (&root, std::slice::from_ref(&sequence))
        } else {
            (&sequence, &[][..])
        };
        let mut runtime = AudioProgramRuntime::build_with_processor_resolver_and_resource_grant(
            program,
            children,
            &NoMedia,
            &processors,
            render,
            None,
            AudioRuntimeResourceGrant::new(usize::MAX, usize::MAX, usize::MAX),
        )
        .unwrap();
        if nested {
            assert!(
                runtime.requires_state_entry(),
                "root covers the child's continuity"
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
        let cancel = ExecutionCancellationToken::new();
        runtime.install_native_owner_bindings(&claim, &cancel).unwrap();

        let channels = render.channel_count();
        let total_frames = (BLOCKS * FRAMES + placement).div_ceil(FRAMES) * FRAMES;
        let mut pcm = vec![f32::NAN; total_frames * channels];
        let mut first_epoch = None;
        for epoch in [1, 2] {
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
                Some(placement + ON)
            );
            if let Some(first) = first_epoch.as_ref() {
                assert!(pcm == *first, "origin re-entry changed rendered samples");
            } else {
                first_epoch = Some(pcm.clone());
            }
        }
        let seek = placement + 2 * FRAMES;
        runtime
            .enter_state(AudioStateEntry {
                epoch: AudioContinuityEpoch::new(3),
                start_sample: seek as i64,
            })
            .unwrap();
        let mut quiet = vec![f32::NAN; FRAMES * render.channel_count()];
        runtime
            .render_into(
                AudioRenderRequest {
                    transport_activity: Some(TimelineTransportActivity::Playing),
                    start_sample: seek as i64,
                    frames: FRAMES,
                },
                &mut quiet,
            )
            .unwrap();
        assert!(
            quiet.iter().all(|sample| *sample == 0.0),
            "seek after Off kept an old voice"
        );
        let first = placement * channels;
        let end = first + BLOCKS * FRAMES * channels;
        assert!(pcm[..first].iter().all(|sample| *sample == 0.0));
        assert!(pcm[end..].iter().all(|sample| *sample == 0.0));
        pcm[first..end].to_vec()
    };
    let direct = run(false, false);
    let routed = run(true, nested);
    if let Some(index) = direct.iter().zip(&routed).position(|(a, b)| a != b) {
        panic!(
            "routed PCM differs at sample {index}: direct={}, routed={}",
            direct[index], routed[index]
        );
    }
}
