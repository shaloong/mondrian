//! Owned CLAP ABI controls, not third-party compatibility qualification.
use super::*;
use clack_extensions::audio_ports_config::{
    AudioPortConfigWriter, AudioPortsConfiguration, MainPortInfo, PluginAudioPortsConfig,
    PluginAudioPortsConfigImpl, PluginAudioPortsConfigInfo, PluginAudioPortsConfigInfoImpl,
};
use clack_extensions::configurable_audio_ports::{
    AudioPortRequest, PluginConfigurableAudioPorts, PluginConfigurableAudioPortsImpl,
};
use std::cell::Cell;

const PUSH_ONLY: u8 = 16;
const ASYMMETRIC_PRESET: u8 = 17;
const ASYMMETRIC_DECLINED_PUSH: u8 = 18;
const CUSTOM_PORT_TYPE: u8 = 19;
const GENERATOR_PRESETS: u8 = 20;
const SURROUND_PRESET_WITHOUT_MAIN_INPUT: u8 = 21;
const PRESET_WITHOUT_CURRENT_ID: u8 = 22;
const EXPLICIT_MONO_TO_STEREO: u8 = 23;
const SURROUND_PRESETS_WITHOUT_MAP: u8 = 24;
const STATE_CHANGES_MAIN_INPUT: u8 = 11;

const ID: &str = "org.mondrian.test.audio-config";
const INITIAL_GAIN: u32 = 3;
const SELECTED_GAIN: u32 = 1;
struct ConfigPlugin<const CASE: u8, const INITIAL: u32>;
struct Shared {
    channels: AtomicU32,
    gain: AtomicU32,
    active: AtomicBool,
}
struct Main<'a, const CASE: u8, const INITIAL: u32> {
    shared: &'a Shared,
    host: HostMainThreadHandle<'a>,
    selected: Cell<Option<ClapId>>,
}
struct Processor<'a>(&'a Shared);
impl<'a> PluginShared<'a> for Shared {}
impl<const C: u8, const I: u32> Plugin for ConfigPlugin<C, I> {
    type Shared<'a> = Shared;
    type MainThread<'a> = Main<'a, C, I>;
    type AudioProcessor<'a> = Processor<'a>;
    fn declare_extensions(builder: &mut PluginExtensions<Self>, _: Option<&Self::Shared<'_>>) {
        builder.register::<PluginAudioPorts>().register::<PluginState>();
        if C == PUSH_ONLY {
            builder.register::<PluginConfigurableAudioPorts>();
            return;
        }
        if C == ASYMMETRIC_DECLINED_PUSH {
            builder.register::<PluginConfigurableAudioPorts>();
        }
        builder.register::<PluginAudioPortsConfig>();
        if C != 10 && C != PRESET_WITHOUT_CURRENT_ID {
            builder.register::<PluginAudioPortsConfigInfo>();
        }
    }
}
impl<const C: u8, const I: u32> DefaultPluginFactory for ConfigPlugin<C, I> {
    fn get_descriptor() -> PluginDescriptor {
        PluginDescriptor::new(ID, "Audio Config Fixture")
    }
    fn new_shared(_: HostSharedHandle<'_>) -> Result<Shared, PluginError> {
        Ok(Shared {
            channels: AtomicU32::new(I),
            gain: AtomicU32::new(INITIAL_GAIN),
            active: AtomicBool::new(false),
        })
    }
    fn new_main_thread<'a>(
        host: HostMainThreadHandle<'a>,
        shared: &'a Shared,
    ) -> Result<Main<'a, C, I>, PluginError> {
        Ok(Main { shared, host, selected: Cell::new(None) })
    }
}
impl<'a, const C: u8, const I: u32> PluginMainThread<'a, Shared> for Main<'a, C, I> {}
impl<const C: u8, const I: u32> Main<'_, C, I> {
    fn inactive(&self) {
        assert!(!self.shared.active.load(Ordering::Relaxed));
        let check = self.host.get_extension::<HostThreadCheck>().expect("actual host thread check");
        assert_eq!(check.is_main_thread(&self.host), Some(true));
        assert_eq!(check.is_audio_thread(&self.host), Some(false));
    }
    fn channels(&self) -> u32 {
        self.shared.channels.load(Ordering::Relaxed)
    }
}
impl<const C: u8, const I: u32> PluginConfigurableAudioPortsImpl for Main<'_, C, I> {
    fn can_apply_configuration(&self, requests: &[AudioPortRequest<'_>]) -> bool {
        self.inactive();
        if C == ASYMMETRIC_DECLINED_PUSH {
            return false;
        }
        let [a, b] = requests else { return false };
        let width = a.details().channel_count();
        matches!(width, 1 | 2)
            && a.is_input() != b.is_input()
            && requests.iter().all(|port| {
                port.port_index() == 0
                    && port.details().channel_count() == width
                    && port.details().port_type() == AudioPortType::from_channel_count(width)
            })
    }

    fn apply_configuration(&self, requests: &[AudioPortRequest<'_>]) -> bool {
        if !self.can_apply_configuration(requests) {
            return false;
        }
        self.shared
            .channels
            .store(requests[0].details().channel_count(), Ordering::Relaxed);
        self.shared.gain.store(SELECTED_GAIN, Ordering::Relaxed);
        true
    }
}

impl<const C: u8, const I: u32> PluginAudioPortsConfigImpl for Main<'_, C, I> {
    fn count(&self) -> u32 {
        self.inactive();
        if C == 8 {
            129
        } else {
            3
        }
    }
    fn get(&self, index: u32, writer: &mut AudioPortConfigWriter) {
        self.inactive();
        if C == 7 && index == 2 {
            return;
        }
        let channels = if index == 0 { 1 } else { 2 };
        // Index2 normally has unsupported width, giving precisely one candidate.
        let explicit_auxiliary = matches!(C, 2 | PRESET_WITHOUT_CURRENT_ID);
        let asymmetric = C == EXPLICIT_MONO_TO_STEREO && index == 2;
        let channels = if index == 2 && !explicit_auxiliary && !asymmetric {
            4
        } else {
            channels
        };
        let surround = (C == SURROUND_PRESET_WITHOUT_MAIN_INPUT && index == 1)
            || (C == SURROUND_PRESETS_WITHOUT_MAP && index != 0);
        let main = MainPortInfo {
            channel_count: if surround { 6 } else { channels },
            port_type: if surround {
                Some(AudioPortType::SURROUND)
            } else if C == 14 {
                None
            } else {
                AudioPortType::from_channel_count(channels)
            },
        };
        writer.write(&AudioPortsConfiguration {
            id: ClapId::new(if C == 1 && index == 2 { 1 } else { index }),
            name: b"layout",
            input_port_count: u32::from(C != GENERATOR_PRESETS),
            output_port_count: if C == 5 || (explicit_auxiliary && index == 2) {
                2
            } else {
                1
            },
            main_input: if matches!(C, 13 | GENERATOR_PRESETS)
                || (surround && C == SURROUND_PRESET_WITHOUT_MAIN_INPUT)
            {
                None
            } else if asymmetric {
                Some(MainPortInfo {
                    channel_count: 1,
                    port_type: Some(AudioPortType::MONO),
                })
            } else {
                Some(main)
            },
            main_output: Some(main),
        });
    }
    fn select(&self, id: ClapId) -> Result<(), PluginError> {
        self.inactive();
        if C == SURROUND_PRESETS_WITHOUT_MAP {
            panic!("unmappable surround preset must not be selected");
        }
        if matches!(C, 3 | SURROUND_PRESET_WITHOUT_MAIN_INPUT) {
            return Err(PluginError::Message("select declined"));
        }
        if C != 4 {
            let channels = if matches!(C, 2 | PRESET_WITHOUT_CURRENT_ID | EXPLICIT_MONO_TO_STEREO)
                && id.get() == 2
            {
                2
            } else {
                id.get() + 1
            };
            self.shared.channels.store(channels, Ordering::Relaxed);
        }
        self.selected.set(Some(id));
        // Deliberately reset gain: native load must happen after select.
        self.shared.gain.store(SELECTED_GAIN, Ordering::Relaxed);
        Ok(())
    }
}
impl<const C: u8, const I: u32> PluginAudioPortsConfigInfoImpl for Main<'_, C, I> {
    fn current_config(&self) -> Option<ClapId> {
        self.inactive();
        if matches!(C, 2 | EXPLICIT_MONO_TO_STEREO) {
            return self.selected.get().or_else(|| Some(ClapId::new(self.channels() - 1)));
        }
        Some(ClapId::new(self.channels() - 1))
    }
    fn get(&self, _: ClapId, _: u32, _: bool, _: &mut AudioPortInfoWriter) {}
}
impl<const C: u8, const I: u32> PluginAudioPortsImpl for Main<'_, C, I> {
    fn count(&self, is_input: bool) -> u32 {
        self.inactive();
        if (C == 11 && !is_input) || (is_input && C == GENERATOR_PRESETS) {
            0
        } else if (C == 6 && self.selected.get().is_some() && is_input)
            || (matches!(C, 2 | PRESET_WITHOUT_CURRENT_ID)
                && !is_input
                && self.selected.get() == Some(ClapId::new(2)))
        {
            2
        } else {
            1
        }
    }
    fn get(&self, index: u32, is_input: bool, writer: &mut AudioPortInfoWriter) {
        self.inactive();
        assert!(
            index < PluginAudioPortsImpl::count(self, is_input),
            "no out-of-range port queries"
        );
        let asymmetric = C == EXPLICIT_MONO_TO_STEREO
            && self.selected.get() == Some(ClapId::new(2))
            && self.shared.gain.load(Ordering::Relaxed) != u32::from(STATE_CHANGES_MAIN_INPUT);
        let channels = if asymmetric && is_input {
            1
        } else if index == 1 {
            if matches!(C, 2 | PRESET_WITHOUT_CURRENT_ID) {
                1
            } else {
                3
            }
        } else if matches!(C, ASYMMETRIC_PRESET | ASYMMETRIC_DECLINED_PUSH)
            && !is_input
            && self.selected.get().is_none()
        {
            // Only the output already matches the requested layout.
            if I == 1 {
                2
            } else {
                1
            }
        } else {
            self.channels()
        };
        writer.set(&AudioPortInfo {
            id: ClapId::new(index),
            name: b"Main",
            channel_count: channels,
            flags: if index == 0
                && C != 9
                && !(C == 12 && is_input && self.selected.get().is_some())
            {
                AudioPortFlags::IS_MAIN
            } else {
                AudioPortFlags::empty()
            },
            port_type: if C == CUSTOM_PORT_TYPE && self.selected.get().is_none() {
                Some(AudioPortType(c"org.mondrian.test.discrete"))
            } else if C == 15 && self.selected.get().is_some() {
                None
            } else {
                AudioPortType::from_channel_count(channels)
            },
            in_place_pair: None,
        });
    }
}
impl<const C: u8, const I: u32> PluginStateImpl for Main<'_, C, I> {
    fn save(&self, out: &mut OutputStream) -> Result<(), PluginError> {
        self.inactive();
        out.write_all(&[
            self.channels() as u8,
            self.shared.gain.load(Ordering::Relaxed) as u8,
        ])?;
        Ok(())
    }
    fn load(&self, input: &mut InputStream) -> Result<(), PluginError> {
        self.inactive();
        let mut state = [0; 2];
        input.read_exact(&mut state)?;
        // Prove pre-load negotiation, not a select which overwrites restored gain.
        assert_eq!(self.shared.gain.load(Ordering::Relaxed), SELECTED_GAIN);
        if matches!(C, 2 | PRESET_WITHOUT_CURRENT_ID) {
            let mut preset = [0];
            if std::io::Read::read(input, &mut preset)? == 1 {
                self.selected.set(Some(ClapId::new(u32::from(preset[0]))));
            }
        }
        self.shared.channels.store(u32::from(state[0]), Ordering::Relaxed);
        self.shared.gain.store(u32::from(state[1]), Ordering::Relaxed);
        Ok(())
    }
}
impl<'a, const C: u8, const I: u32>
    clack_plugin::plugin::PluginAudioProcessor<'a, Shared, Main<'a, C, I>> for Processor<'a>
{
    fn activate(
        _: HostAudioProcessorHandle<'a>,
        main: &Main<'a, C, I>,
        shared: &'a Shared,
        _: PluginConfig,
    ) -> Result<Self, PluginError> {
        main.inactive();
        shared.active.store(true, Ordering::Relaxed);
        Ok(Self(shared))
    }
    fn deactivate(self, _: &Main<'a, C, I>) {
        self.0.active.store(false, Ordering::Relaxed);
    }
    fn process(
        &mut self,
        _: Process,
        mut audio: Audio,
        _: Events,
    ) -> Result<ProcessStatus, PluginError> {
        let mut port = audio.port_pair(0).unwrap();
        let mut channels = port.channels()?.into_f32().unwrap();
        assert_eq!(
            channels.iter_mut().count(),
            self.0.channels.load(Ordering::Relaxed) as usize
        );
        for channel in channels.iter_mut() {
            match channel {
                ChannelPair::InputOutput(input, output) => {
                    for (x, y) in input.iter().zip(output.iter_mut()) {
                        *y = *x * self.0.gain.load(Ordering::Relaxed) as f32;
                    }
                }
                ChannelPair::OutputOnly(output) if C == EXPLICIT_MONO_TO_STEREO => output.fill(0.0),
                _ => return Err(PluginError::Message("separate buffers expected")),
            }
        }
        Ok(ProcessStatus::Continue)
    }
}
fn entry<const C: u8, const I: u32>() -> PluginEntry {
    PluginEntry::load_from_clack::<SinglePluginEntry<ConfigPlugin<C, I>>>(c"/test/audio-config")
        .unwrap()
}
fn render(layout: AudioChannelLayout, mode: AudioProcessingMode) -> AudioRenderContract {
    AudioRenderContract {
        sample_rate: 44_100,
        channel_layout: layout,
        max_block_frames: 7,
        processing_mode: mode,
        processor_session_scratch_budget_bytes: 1024 * 1024,
        public_output_lookahead_budget_frames: 1024,
        compensation_delay_scratch_budget_bytes: 1024 * 1024,
    }
}
fn request(render: AudioRenderContract) -> IsolatedAudioProcessorWorkerPrepareRequest {
    IsolatedAudioProcessorWorkerPrepareRequest {
        generated_note_capacity: 0,
        prepared_musical_timeline: None,
        auxiliary_outputs: Default::default(),
        note_input_contract: Default::default(),
        native_lane: None,
        payload: Vec::new(),
        plugin_execution_contract: AudioProcessorExecutionContract::new(
            0,
            AudioProcessorTail::None,
            true,
            true,
            true,
            0,
        )
        .unwrap(),
        auxiliary_inputs: Default::default(),
        parameter_event_capacity: 0,
        parameter_ids: Vec::new(),
        render_contract: render,
    }
}

#[test]
fn cold_config_selection_precedes_state_and_processes_mono_stereo_pcm() {
    fn run<const CASE: u8, const INITIAL: u32>(layout: AudioChannelLayout) {
        for mode in [AudioProcessingMode::Realtime, AudioProcessingMode::Offline] {
            for gain in [None, Some(9_u8)] {
                let render = render(layout, mode);
                let channels = render.channel_count();
                let supplied = gain.map(|gain| [channels as u8, gain]);
                let entry = entry::<CASE, INITIAL>();
                let probe = crate::processor_isolation::clap_discovery::probe_loaded(
                    &entry,
                    ID,
                    render,
                    supplied.as_ref().map(|s| s.as_slice()),
                    true,
                )
                .unwrap();
                let state = supplied
                    .as_ref()
                    .map(|s| s.as_slice())
                    .or(probe.captured_state.as_deref())
                    .unwrap();
                // Selecting a layout resets the fixture gain to1 before capture.
                let expected_gain = gain.unwrap_or(SELECTED_GAIN as u8);
                assert_eq!(state, &[channels as u8, expected_gain]);
                let mut worker = prepare_loaded(
                    request(render),
                    entry,
                    c"org.mondrian.test.audio-config",
                    Some(state),
                    &[],
                    &[],
                )
                .unwrap();
                worker.enter_state(0).unwrap();
                let auxiliary = AudioProcessorAuxiliaryInputContract::default();
                for block in 0..3 {
                    let frames = render.max_block_frames;
                    let offset = i64::try_from(block * frames).unwrap();
                    let mut pcm: Vec<f32> = (0..frames * channels)
                        .map(|i| (offset as f32 + i as f32 - 5.0) / 32.0)
                        .collect();
                    let expected: Vec<_> =
                        pcm.iter().map(|x| *x * f32::from(expected_gain)).collect();
                    worker
                        .process(IsolatedAudioProcessorWorkerBlock::new(
                            offset,
                            frames,
                            render,
                            &mut pcm,
                            &auxiliary,
                            &[],
                            &[],
                            &[],
                        ))
                        .unwrap();
                    assert_eq!(pcm, expected);
                }
            }
        }
    }
    run::<0, 1>(AudioChannelLayout::Stereo);
    run::<0, 2>(AudioChannelLayout::Mono);
    run::<PUSH_ONLY, 1>(AudioChannelLayout::Stereo);
    run::<PUSH_ONLY, 2>(AudioChannelLayout::Mono);
    run::<ASYMMETRIC_PRESET, 1>(AudioChannelLayout::Stereo);
    run::<ASYMMETRIC_DECLINED_PUSH, 2>(AudioChannelLayout::Mono);
    // Four unnamed lanes describe arbitrary audio, without a speaker map.
    run::<0, 4>(AudioChannelLayout::Mono);
    run::<PUSH_ONLY, 4>(AudioChannelLayout::Mono);
    run::<ASYMMETRIC_PRESET, 4>(AudioChannelLayout::Mono);
    // One custom channel still needs an actual mono configuration.
    run::<CUSTOM_PORT_TYPE, 1>(AudioChannelLayout::Mono);
}

#[test]
#[ignore = "requires published DuskVerb 2 CLAP and an isolated test process"]
fn published_duskverb_selects_stereo_from_its_mono_to_stereo_preset() {
    use crate::processor_isolation::clap_audio_config::{
        list_presets, negotiate_initial, requested_id,
    };
    use clack_extensions::audio_ports::AudioPortInfoBuffer;

    let path = std::env::var_os("MONDRIAN_DUSKVERB_CLAP").expect("published DuskVerb library");
    // SAFETY: the test operator supplies the native plugin. Its entry stays
    // loaded until after the inactive instance and all borrowed handles drop.
    let entry = unsafe { PluginEntry::load(path) }.unwrap();
    let shared = ClapHostShared::new();
    let native_shared = shared.clone().with_native_logs().unwrap();
    let info = HostInfo::new(
        "Mondrian",
        "Mondrian",
        "https://github.com/shaloong/mondrian",
        env!("CARGO_PKG_VERSION"),
    )
    .unwrap();
    let mut instance = PluginInstance::<ClapHost>::new(
        |_| native_shared,
        |shared| ClapHostMainThread::new(shared),
        &entry,
        c"com.duskaudio.duskverb2",
        &info,
    )
    .unwrap();
    shared.service_callbacks(&mut instance).unwrap();
    let layout = AudioChannelLayout::Stereo;
    {
        let mut handle = instance.inactive_plugin_handle().unwrap();
        let presets = list_presets(&handle, layout).unwrap();
        let mut asymmetric = presets.iter().filter(|preset| {
            preset.main_input == ClapMainAudioInput::Converted(AudioChannelLayout::Mono)
        });
        let chosen = asymmetric.next().expect("published 1-in / 2-out preset");
        assert!(asymmetric.next().is_none());
        let id = requested_id(Some(chosen.id)).unwrap();
        assert!(negotiate_initial(&mut handle, layout, id).unwrap());
    }
    shared.service_callbacks(&mut instance).unwrap();
    let widths = |instance: &mut PluginInstance<ClapHost>| {
        let handle = instance.plugin_handle();
        let ports = handle.get_extension::<PluginAudioPorts>().unwrap();
        [true, false].map(|input| {
            let mut buffer = AudioPortInfoBuffer::new();
            let port = ports.get(&handle, 0, input, &mut buffer).unwrap();
            assert!(port.flags.contains(AudioPortFlags::IS_MAIN));
            port.channel_count
        })
    };
    assert_eq!(widths(&mut instance), [1, 2]);
    assert!(negotiate_initial(
        &mut instance.inactive_plugin_handle().unwrap(),
        layout,
        None
    )
    .unwrap());
    shared.service_callbacks(&mut instance).unwrap();
    assert_eq!(widths(&mut instance), [2, 2]);
    assert!(!negotiate_initial(
        &mut instance.inactive_plugin_handle().unwrap(),
        layout,
        None
    )
    .unwrap());
}

#[test]
fn explicit_asymmetric_preset_downmixes_before_native_process() {
    use crate::processor_isolation::clap_discovery::{
        create_probe_instance, probe_loaded_with_names,
    };
    use crate::processor_isolation::clap_worker::parameter_allocation_tests::assert_no_host_allocations;

    let layout = AudioChannelLayout::Stereo;
    let selected = ClapId::new(2);
    let expected_input = ClapMainAudioInput::Converted(AudioChannelLayout::Mono);
    const BLOCK_FRAMES: usize = 64;
    for mode in [AudioProcessingMode::Realtime, AudioProcessingMode::Offline] {
        let render = AudioRenderContract {
            max_block_frames: BLOCK_FRAMES,
            ..render(layout, mode)
        };
        let entry = entry::<EXPLICIT_MONO_TO_STEREO, 2>();
        let (mut instance, _) = create_probe_instance(&entry, ID).unwrap();
        let presets = crate::processor_isolation::clap_audio_config::list_presets(
            &instance.inactive_plugin_handle().unwrap(),
            layout,
        )
        .unwrap();
        assert_eq!(
            presets.iter().find(|row| row.id == selected.get()).unwrap().main_input,
            expected_input
        );
        drop(instance);

        let state = [layout.channel_count() as u8, SELECTED_GAIN as u8];
        let probe =
            probe_loaded_with_names(&entry, ID, render, Some(&state), false, Some(selected))
                .unwrap();
        assert_eq!(probe.processing.main_audio_input, expected_input);
        let changed = [state[0], STATE_CHANGES_MAIN_INPUT];
        let refusal =
            probe_loaded_with_names(&entry, ID, render, Some(&changed), false, Some(selected));
        assert!(refusal.is_err_and(|error| error.to_string().contains("geometry changed")));

        let mut worker = prepare_loaded_on_main(
            initialize_native_main().unwrap(),
            request(render),
            entry,
            c"org.mondrian.test.audio-config",
            Some(&state),
            Some(selected),
            expected_input,
            Some(0),
            &[],
            &[],
            &[],
        )
        .unwrap();
        worker.enter_state(0).unwrap();
        let mut pcm = [0.0; BLOCK_FRAMES * 2];
        for pair in pcm.chunks_exact_mut(4) {
            pair.copy_from_slice(&[0.25, 0.75, 0.5, -0.5]);
        }
        assert_no_host_allocations(|| {
            worker.process(IsolatedAudioProcessorWorkerBlock::new(
                0,
                BLOCK_FRAMES,
                render,
                &mut pcm,
                &AudioProcessorAuxiliaryInputContract::default(),
                &[],
                &[],
                &[],
            ))
        })
        .unwrap();
        for pair in pcm.chunks_exact(4) {
            assert_eq!(pair, &[0.5 * SELECTED_GAIN as f32, 0.0, 0.0, 0.0]);
        }
    }
}

#[test]
fn cold_config_selection_refuses_ambiguous_malformed_declined_and_false_summaries() {
    fn reject<const CASE: u8>(reason: &str) {
        // The zero-output case needs a valid matching input to reach that
        // refusal, rather than failing first on an unrelated Mono input.
        let entry = if CASE == 11 {
            entry::<CASE, 2>()
        } else {
            entry::<CASE, 1>()
        };
        let result = crate::processor_isolation::clap_discovery::probe_loaded(
            &entry,
            ID,
            render(AudioChannelLayout::Stereo, AudioProcessingMode::Offline),
            None,
            true,
        );
        let refusal = result.err().map(|error| error.to_string());
        assert!(
            refusal.as_ref().is_some_and(|error| error.contains(reason)),
            "case {CASE}: expected {reason}, got {refusal:?}"
        );
    }
    reject::<1>("duplicated");
    reject::<2>("explicit choice");
    reject::<3>("select failed");
    reject::<4>("ID was not applied");
    reject::<5>("port counts disagree");
    reject::<6>("channel_count");
    reject::<7>("metadata is unavailable");
    reject::<8>("capacity");
    reject::<9>("main_role");
    reject::<11>("bounded inputs");
    reject::<12>("Main roles or types disagree");
    reject::<14>("Main roles or types disagree");
    reject::<15>("Main roles or types disagree");
}

#[test]
fn automatic_preset_preserves_the_input_role_and_explicit_presets_validate_reported_roles() {
    use crate::processor_isolation::clap_audio_config::negotiate_initial;
    use crate::processor_isolation::clap_discovery::create_probe_instance;
    use clack_extensions::audio_ports::AudioPortInfoBuffer;

    // This instance has a Mono effect input. The only Stereo preset claims
    // there is no Main input but still exposes one if explicitly selected.
    let entry = entry::<13, 1>();
    let (mut instance, _) = create_probe_instance(&entry, ID).unwrap();
    let mut handle = instance.inactive_plugin_handle().unwrap();
    let ports = handle.get_extension::<PluginAudioPorts>().unwrap();
    let info = handle.get_extension::<PluginAudioPortsConfigInfo>().unwrap();
    let mut buffer = AudioPortInfoBuffer::new();
    let before = info.current_config(&handle);
    assert!(!negotiate_initial(&mut handle, AudioChannelLayout::Stereo, None).unwrap());
    assert_eq!(info.current_config(&handle), before);
    assert_eq!(
        ports.get(&handle, 0, true, &mut buffer).unwrap().channel_count,
        1
    );
    let result = negotiate_initial(
        &mut handle,
        AudioChannelLayout::Stereo,
        Some(ClapId::new(1)),
    );
    assert!(result.is_err_and(|error| error.to_string().contains("Main roles or types disagree")));
}

#[test]
fn unmappable_surround_is_rejected_before_offering_or_selecting_presets() {
    use crate::processor_isolation::clap_audio_config::{list_presets, negotiate_initial};
    use crate::processor_isolation::clap_discovery::create_probe_instance;

    let entry = entry::<SURROUND_PRESETS_WITHOUT_MAP, 2>();
    let (mut instance, _) = create_probe_instance(&entry, ID).unwrap();
    let mut handle = instance.inactive_plugin_handle().unwrap();
    let info = handle.get_extension::<PluginAudioPortsConfigInfo>().unwrap();
    let initial = info.current_config(&handle);
    for layout in [
        AudioChannelLayout::Surround51Side,
        AudioChannelLayout::Surround51Back,
    ] {
        let missing_map = |error: AudioProcessorHostError| {
            error.to_string().contains("require the Surround extension")
        };
        assert!(list_presets(&handle, layout).is_err_and(missing_map));
        assert!(negotiate_initial(&mut handle, layout, None).is_err_and(missing_map));
        assert!(
            negotiate_initial(&mut handle, layout, Some(ClapId::new(1))).is_err_and(missing_map)
        );
        assert_eq!(info.current_config(&handle), initial);
    }
    assert!(!negotiate_initial(&mut handle, AudioChannelLayout::Stereo, None).unwrap());
}

#[test]
fn cold_surround_preset_preserves_main_input_and_generator_presets_keep_zero_inputs() {
    use crate::processor_isolation::clap_discovery::probe_loaded;

    let surround = render(
        AudioChannelLayout::Surround51Side,
        AudioProcessingMode::Offline,
    );
    let refusal = probe_loaded(
        &entry::<SURROUND_PRESET_WITHOUT_MAIN_INPUT, 2>(),
        ID,
        surround,
        None,
        true,
    )
    .err()
    .expect("automatic selection must preserve the existing Main input");
    assert!(
        refusal.to_string().contains("reason=port_type direction=input"),
        "{refusal}"
    );

    let stereo = render(AudioChannelLayout::Stereo, AudioProcessingMode::Offline);
    let generator = probe_loaded(&entry::<GENERATOR_PRESETS, 1>(), ID, stereo, None, true).unwrap();
    assert_eq!(generator.main_audio_input, ClapMainAudioInput::Absent);
    assert_eq!(
        generator.captured_state.as_deref(),
        Some([stereo.channel_count() as u8, SELECTED_GAIN as u8].as_slice())
    );
}

#[test]
fn cold_config_preserves_compatible_default_and_never_reselects_restored_state() {
    let render = render(AudioChannelLayout::Stereo, AudioProcessingMode::Offline);
    // Same-layout defaults are preserved even if the offered list is ambiguous.
    let probe = crate::processor_isolation::clap_discovery::probe_loaded(
        &entry::<2, 2>(),
        ID,
        render,
        None,
        true,
    )
    .unwrap();
    assert_eq!(
        probe.captured_state.as_deref(),
        Some([2, INITIAL_GAIN as u8].as_slice())
    );
    // An incompatible restored topology is refused; load is never followed by select.
    let result = crate::processor_isolation::clap_discovery::probe_loaded(
        &entry::<0, 1>(),
        ID,
        render,
        Some(&[1, 9]),
        false,
    );
    assert!(result.is_err_and(|error| error.to_string().contains("reason=port_type")));
    let worker_result = prepare_loaded(
        request(render),
        entry::<0, 1>(),
        c"org.mondrian.test.audio-config",
        Some(&[1, 9]),
        &[],
        &[],
    );
    assert!(worker_result.is_err_and(|error| error.to_string().contains("reason=port_type")));
    // Config-info is optional; full actual ports still have to pass.
    let probe = crate::processor_isolation::clap_discovery::probe_loaded(
        &entry::<10, 1>(),
        ID,
        render,
        None,
        true,
    )
    .unwrap();
    assert_eq!(
        probe.captured_state.as_deref(),
        Some([2, SELECTED_GAIN as u8].as_slice())
    );
}

#[test]
fn cold_explicit_config_selects_exact_auxiliary_topology() {
    use crate::processor_isolation::clap_audio_config::negotiate_initial;

    let entry = entry::<2, 2>();
    let shared = ClapHostShared::new().with_native_logs().unwrap();
    let info = HostInfo::new("Test", "Mondrian", "https://example.com", "1").unwrap();
    let mut instance = PluginInstance::<ClapHost>::new(
        |_| shared,
        |shared| ClapHostMainThread::new(shared),
        &entry,
        c"org.mondrian.test.audio-config",
        &info,
    )
    .unwrap();
    let mut handle = instance.inactive_plugin_handle().unwrap();
    let ports = handle.get_extension::<PluginAudioPorts>().unwrap();
    let config_info = handle.get_extension::<PluginAudioPortsConfigInfo>().unwrap();
    let layout = AudioChannelLayout::Stereo;
    assert!(!negotiate_initial(&mut handle, layout, None).unwrap());
    assert_eq!(ports.count(&handle, false), 1);
    let chosen = ClapId::new(2);
    assert!(negotiate_initial(&mut handle, layout, Some(chosen)).unwrap());
    assert_eq!(config_info.current_config(&handle), Some(chosen));
    assert_eq!(ports.count(&handle, false), 2);
    let error = negotiate_initial(&mut handle, layout, Some(ClapId::new(0))).unwrap_err();
    assert!(error.to_string().contains("requested Main layout"));
    assert_eq!(config_info.current_config(&handle), Some(chosen));
    assert_eq!(ports.count(&handle, false), 2);
}

#[test]
fn cold_preset_listing_preserves_snapshot_and_keeps_same_main_choices() {
    use crate::processor_isolation::clap_audio_config::list_presets;

    let entry = entry::<2, 2>();
    let (mut instance, _) =
        crate::processor_isolation::clap_discovery::create_probe_instance(&entry, ID).unwrap();
    let handle = instance.inactive_plugin_handle().unwrap();
    let info = handle.get_extension::<PluginAudioPortsConfigInfo>().unwrap();
    let prior = info.current_config(&handle);
    let presets = list_presets(&handle, AudioChannelLayout::Stereo).unwrap();
    let pairs: Vec<_> = presets.iter().map(|preset| (preset.id, preset.output_ports)).collect();
    assert_eq!(pairs, [(1, 1), (2, 2)]);
    assert_eq!(info.current_config(&handle), prior);
}

#[test]
fn cold_explicit_config_is_checked_after_state_restore() {
    use crate::processor_isolation::clap_discovery::probe_loaded_with_names;

    for (entry, refusal) in [
        (entry::<2, 2>(), "ID was not applied"),
        (
            entry::<PRESET_WITHOUT_CURRENT_ID, 2>(),
            "geometry changed during cold setup",
        ),
    ] {
        let render = render(AudioChannelLayout::Stereo, AudioProcessingMode::Offline);
        let selected = Some(ClapId::new(2));
        let state = [render.channel_count() as u8, 9];
        let probe = probe_loaded_with_names(&entry, ID, render, Some(&state), false, selected)
            .expect("restored state leaves the explicit preset installed");
        assert_eq!(probe.processing.auxiliary_outputs.len(), 1);
        let replaced = [state[0], state[1], 1];
        let Err(error) =
            probe_loaded_with_names(&entry, ID, render, Some(&replaced), false, selected)
        else {
            panic!("state replaced the preset without the expected refusal: {refusal}");
        };
        assert!(
            error.to_string().contains(refusal),
            "expected {refusal}, got {error}"
        );
    }
}
