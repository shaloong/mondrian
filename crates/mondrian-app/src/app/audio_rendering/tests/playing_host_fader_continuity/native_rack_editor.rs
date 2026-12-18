//! The real Rack actions open and close a foreign editor through App and Media.
use super::*;
use crate::app_ui::test_utils::projected_native_editor_control;
use mondrian_audio::DiscoveredVst3AudioProcessorSpecResolver;
use mondrian_core::NativeAudioEditorControlOutcome as Outcome;
use mondrian_media::AudioPlaybackEvent;
use std::path::PathBuf;

#[derive(Clone, Copy)]
enum RackEditorScenario {
    Idle,
    PendingProjectClose,
    DevicePlayback,
}

fn material(variable: &str) -> PathBuf {
    let path =
        PathBuf::from(std::env::var_os(variable).unwrap_or_else(|| panic!("set {variable}")));
    assert!(path.is_absolute() && path.exists(), "{variable}: {path:?}");
    path
}

#[test]
#[ignore = "requires matching normal Product, third-party CLAP editor and an active desktop session"]
fn clap_rack_actions_attach_and_close_through_idle_app() {
    exercise_clap_rack_editor(RackEditorScenario::Idle);
}

#[test]
#[ignore = "requires a real plugin editor and an active desktop"]
fn clap_project_close_settles_queued_rack_open() {
    exercise_clap_rack_editor(RackEditorScenario::PendingProjectClose);
}

#[test]
#[ignore = "requires a matching Product, real CLAP plug-in, desktop and 48 kHz audio output"]
fn clap_rack_editor_keeps_device_playback_continuous() {
    exercise_clap_rack_editor(RackEditorScenario::DevicePlayback);
}

fn exercise_clap_rack_editor(scenario: RackEditorScenario) {
    let catalog = DiscoveredClapAudioProcessorSpecResolver::discover(
        material("MONDRIAN_CLAP_TEST_HELPER"),
        [material("MONDRIAN_RACK_EDITOR_CLAP")],
    )
    .unwrap();
    let plugin_id = std::env::var("MONDRIAN_RACK_EDITOR_CLAP_ID").unwrap();
    let instance = catalog
        .create_instance(&plugin_id, editor_render_contract(), None)
        .expect("third-party CLAP instance");
    assert_rack_editor(
        instance,
        Arc::new(IsolatedAudioProcessorResolver::new(Arc::new(catalog))),
        scenario,
    );
}

#[test]
#[ignore = "requires matching normal Product, third-party VST3 editor and an active desktop session"]
fn vst3_rack_actions_attach_and_close_through_idle_app() {
    exercise_vst3_rack_editor(RackEditorScenario::Idle);
}

#[test]
#[ignore = "requires a real plugin editor and an active desktop"]
fn vst3_project_close_settles_queued_rack_open() {
    exercise_vst3_rack_editor(RackEditorScenario::PendingProjectClose);
}

#[test]
#[ignore = "requires a matching Product, real VST3 plug-in, desktop and 48 kHz audio output"]
fn vst3_rack_editor_keeps_device_playback_continuous() {
    exercise_vst3_rack_editor(RackEditorScenario::DevicePlayback);
}

mod tack_project;

fn tack_instrument() -> (
    mondrian_timeline::Sequence,
    Arc<IsolatedAudioProcessorResolver>,
) {
    use mondrian_core::{
        AudioNoteId, AudioNoteLaneId, AuthoringList, MusicalTimeReference, ProgramOutputId,
        Rational, TimelineTime,
    };
    use mondrian_timeline::audio::{
        AudioChannelStrip, AudioNote, AudioNoteLane, AudioNoteTarget, AudioProcessorOutputPort,
        AudioProgramOutput, AudioRoute, AudioRouteDestination, AudioRouteSource,
        ProgramOutputMainSource,
    };

    let helper = material("MONDRIAN_CLAP_TEST_HELPER");
    let plugin = material("MONDRIAN_TACK_VST3");
    let catalog = Arc::new(
        DiscoveredVst3AudioProcessorSpecResolver::discover(helper.clone(), [plugin.clone()])
            .unwrap(),
    );
    let descriptor =
        catalog.descriptors().into_iter().find(|plugin| plugin.name == "Tack").unwrap();
    assert_eq!(descriptor.version.as_deref(), Some("0.15.0"));
    let render = editor_render_contract();
    let instance = catalog.create_instance(&descriptor.class_id, render, None).unwrap();
    let processor = instance.id;
    let registration = mondrian_audio::probe_vst3_plugin_registration(
        &helper,
        &plugin,
        &descriptor.class_id,
        render,
        instance.opaque_state.as_deref().map(Vec::as_slice),
    )
    .unwrap();
    let [input] = registration.event_bus_contract.inputs.as_slice() else {
        panic!("Tack requires one Note input");
    };
    assert!(input.host_active);
    assert_eq!(registration.auxiliary_outputs.buses.len(), 6);

    let mut sequence = mondrian_timeline::Sequence::new("Tack editor routes");
    sequence.settings.frame_rate = Rational::FPS_24;
    sequence.settings.audio_sample_rate = render.sample_rate;
    sequence.settings.audio_channel_layout = render.channel_layout;
    let track = sequence.audio_tracks[0].id;
    let program = &mut sequence.audio_program;
    program.set_constant_musical_time_reference(Some(
        MusicalTimeReference::new(TimelineTime::ZERO, TimelineTime::new(1, 2).unwrap()).unwrap(),
    ));
    program
        .track_channels
        .get_mut(&track)
        .unwrap()
        .strip
        .pre_fader
        .processors
        .push(instance);
    program.routes.clear();
    program.outputs.clear();
    for (index, port) in std::iter::once(AudioProcessorOutputPort::Main)
        .chain(
            registration
                .auxiliary_outputs
                .buses
                .into_iter()
                .map(|bus| AudioProcessorOutputPort::Auxiliary { bus_key: bus.bus_key }),
        )
        .enumerate()
    {
        let id = ProgramOutputId::new();
        program.outputs.push(AudioProgramOutput {
            id,
            name: format!("Tack {}", index + 1),
            main_source: ProgramOutputMainSource::RoutedInputs,
            strip: AudioChannelStrip::default(),
        });
        program.routes.push(AudioRoute::new(
            AudioRouteSource::ProcessorOutput { processor_id: processor, port },
            AudioRouteDestination::Output(id),
        ));
    }
    program.note_lanes.push(AudioNoteLane {
        schema_version: 1,
        id: AudioNoteLaneId::new(),
        target: AudioNoteTarget {
            track_id: track,
            processor_id: processor,
            input_port_key: format!("vst3.note-input.{}", input.native_index),
        },
        notes: AuthoringList::from(
            (0..6)
                .map(|voice| AudioNote {
                    id: AudioNoteId::new(),
                    start: TimelineTime::new(voice * 8 + 1, 8).unwrap(),
                    end: TimelineTime::new(voice * 8 + 3, 8).unwrap(),
                    channel: 0,
                    key: 60 + voice as u8,
                    on_velocity: 0.8,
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
    (
        sequence,
        Arc::new(IsolatedAudioProcessorResolver::new(catalog)),
    )
}

#[cfg(windows)]
#[test]
#[ignore = "requires published Tack VST3, an active Windows desktop and an external window observer"]
fn vst3_tack_rack_reports_first_and_reopened_window_for_presentation() {
    use mondrian_core::{
        NativeAudioEditorInsertion, NativeAudioEditorLocator, NativeAudioEditorOccurrenceOwner,
    };

    let observation = material("MONDRIAN_TACK_WINDOW_OBSERVATION");
    assert!(std::fs::read_dir(&observation).unwrap().next().is_none());
    let (sequence, resolver) = tack_instrument();
    let sequence_id = sequence.id;
    let track = sequence.audio_tracks[0].id;
    let processor = sequence.audio_program.note_lanes[0].target.processor_id;
    let mut state = AppState::with_audio_processor_resolver(resolver);
    install_software_output(&mut state, AudioPlaybackConfig::product_default(), DELAY);
    state.test_set_sequence(Some(sequence));
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        state.synchronize_playback_authoring_binding().unwrap();
        let mut original = None;
        for index in 1..=2 {
            let locator = NativeAudioEditorLocator {
                sequence: sequence_id,
                instance: processor,
                owner: NativeAudioEditorOccurrenceOwner::Track(track),
                insertion: NativeAudioEditorInsertion::PreFader,
            };
            let action = settled_rack_action(&mut state, processor, "native-editor-open");
            state.dispatch_action(action).unwrap();
            let (source, outcome) =
                poll_editor_operation(&mut state, |source, outcome| (source, outcome));
            let renderer =
                state.native_audio_renderer.as_ref().and_then(|renderer| renderer.upgrade());
            let lease = renderer.as_ref().map(|renderer| {
                renderer.with_delivery_observation_for_test(|delivery| {
                    delivery.native_owner_lease_for_locator(locator)
                })
            });
            let Outcome::Opened { target, width, height } = outcome else {
                panic!(
                    "Tack Open {outcome:?}; demand={:?}, lease={lease:?}, matching source={}",
                    renderer.as_ref().map(|renderer| renderer.execution_demand()),
                    state.audio_playback.native_editor_source_available()
                );
            };
            assert!(locator.matches_target(target) && width > 0 && height > 0);
            let renderer = renderer.expect("the installed Tack renderer");
            let lease =
                lease.expect("Tack renderer").unwrap().expect("the exact Tack processor lease");
            let object = renderer.observe_native_object_for_test(lease).unwrap();
            if let Some(previous) = original {
                assert_eq!(object, previous, "reopen must retain the native instrument");
            }
            original = Some(object);
            drop(renderer);

            // The observer waits for this exact native PID and captures the view
            // before any resize, keyboard event, or Rack close is issued.
            std::fs::write(
                observation.join(format!("editor-{index}-ready")),
                object.process_id().to_string(),
            )
            .unwrap();
            let observed = observation.join(format!("editor-{index}-observed"));
            let deadline = Instant::now() + Duration::from_secs(12);
            while !observed.exists() {
                assert!(Instant::now() < deadline, "window observer did not finish");
                state
                    .pump_audio_output_clocked_for_test(&mut Instant::now, &mut |_, _| {})
                    .unwrap();
                std::thread::sleep(Duration::from_millis(3));
            }

            let action = settled_rack_action(&mut state, processor, "native-editor-close");
            state.dispatch_action(action).unwrap();
            poll_editor_operation(&mut state, |renderer, outcome| {
                assert_eq!(renderer, source);
                assert_eq!(outcome, Outcome::Closed { target });
            });
        }
    }));
    let shutdown = state.shutdown_for_endurance(Instant::now() + Duration::from_secs(2));
    assert!(shutdown.all_resources_released(), "{shutdown:?}");
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}
fn exercise_vst3_rack_editor(scenario: RackEditorScenario) {
    let catalog = DiscoveredVst3AudioProcessorSpecResolver::discover(
        material("MONDRIAN_CLAP_TEST_HELPER"),
        [material("MONDRIAN_RACK_EDITOR_VST3")],
    )
    .unwrap();
    let class_id = std::env::var("MONDRIAN_RACK_EDITOR_VST3_CLASS_ID").unwrap();
    let instance = catalog
        .create_instance(&class_id, editor_render_contract(), None)
        .expect("third-party VST3 instance");
    assert_rack_editor(
        instance,
        Arc::new(IsolatedAudioProcessorResolver::new(Arc::new(catalog))),
        scenario,
    );
}

fn editor_render_contract() -> mondrian_audio::AudioRenderContract {
    mondrian_audio::AudioRenderContract {
        max_block_frames: DELAY.chunk,
        ..reference_render_contract()
    }
}

fn assert_rack_editor(
    instance: mondrian_timeline::audio::AudioProcessorInstance,
    resolver: Arc<dyn mondrian_audio::AudioProcessorResolver>,
    scenario: RackEditorScenario,
) {
    let processor_id = instance.id;
    let (_directory, mut state, output, _) =
        native_fader_fixture_with_processor(DELAY, instance, resolver);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        state.synchronize_playback_authoring_binding().unwrap();
        if matches!(scenario, RackEditorScenario::DevicePlayback) {
            assert_rack_editor_during_device_playback(&mut state, processor_id);
            return;
        }
        if matches!(scenario, RackEditorScenario::PendingProjectClose) {
            let open = settled_rack_action(&mut state, processor_id, "native-editor-open");
            state.dispatch_action(open).unwrap();
            let pending = projected_native_editor_control(&state, processor_id);
            assert_eq!(pending.label_key, "native-editor-control-pending");
            assert!(state.begin_project_close().unwrap());
            assert!(state.project_lifecycle_blocks_actions());
            return;
        }

        let (source, target) = open_rack_editor(&mut state, processor_id);
        let close = settled_rack_action(&mut state, processor_id, "native-editor-close");
        state.dispatch_action(close).unwrap();
        poll_editor_operation(&mut state, |renderer, outcome| {
            assert_eq!(renderer, source);
            assert_eq!(outcome, Outcome::Closed { target });
        });
        // A view can detach while a genuine plugin-origin author handoff is
        // still settling. The Rack may expose Open again only after both finish.
        settled_rack_action(&mut state, processor_id, "native-editor-open");
        // Media can acknowledge the author prefix before its serial control
        // hold is released. Observe the real Project handoff admission.
        let deadline = Instant::now() + Duration::from_secs(5);
        while let Err(error) =
            state.validate_audio_source_replacement_admission("rack_editor_test", "Project handoff")
        {
            assert!(
                Instant::now() < deadline,
                "Project handoff still blocked after editor detachment: {error}; author_work={}, media_hold={:?}, engine_hold={:?}, status={:?}",
                state.native_audio_author_work.as_ref().is_some_and(|work| work.blocks_source_replacement()),
                state.audio_playback.native_control_hold_generation(),
                state.playback_engine.native_audio_control_hold_ticket(),
                state.status_hint().map(|(message, _)| message.id),
            );
            state
                .pump_audio_output_clocked_for_test(&mut Instant::now, &mut |_, _| {})
                .unwrap();
            std::thread::sleep(Duration::from_millis(1));
        }
        // A plugin-origin author handoff can replace the plan and binding
        // while retaining the audio renderer and session.
        let (reopened_source, reopened_target) = open_rack_editor(&mut state, processor_id);
        assert_eq!(reopened_source, source);
        assert_eq!(reopened_target.root_session, target.root_session);
        assert_eq!(reopened_target.instance, target.instance);
        assert_eq!(reopened_target.owner, target.owner);
        assert_eq!(reopened_target.insertion, target.insertion);
        // Shut down the App while this actual foreign view remains attached.
        settled_rack_action(&mut state, processor_id, "native-editor-close");
        assert!(
            output.lock().windows.is_empty(),
            "Idle editor actions do not schedule PCM"
        );
    }));
    // The full App pump also services idle warmup. Settle that owner together
    // with the installed audio renderer before the parent process can exit.
    let shutdown = state.shutdown_for_endurance(Instant::now() + Duration::from_secs(2));
    assert!(shutdown.all_resources_released(), "{shutdown:?}");
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

fn assert_rack_editor_during_device_playback(
    state: &mut AppState,
    processor: mondrian_core::AudioProcessorInstanceId,
) {
    let chunk_frames = 768;
    let high_watermark_frames = chunk_frames * 4;
    assert!(state.shutdown_audio_playback_and_wait().all_workers_terminated());
    state.audio_playback = AppAudioPlayback::Available(Box::new(
        AudioPlayback::new(AudioPlaybackConfig {
            sample_rate: RATE,
            chunk_frames,
            preroll_frames: chunk_frames * 2,
            high_watermark_frames,
            max_in_flight: 4,
            ..AudioPlaybackConfig::product_default()
        })
        .expect("physical audio output with 64 ms render queue target"),
    ));
    state.play().expect("prepare and start the real Rack audio Source");
    let before = wait_for_steady_device_playback(state, (high_watermark_frames * 2) as u64);
    let device_before = before.output.expect("active physical audio output");
    let action = projected_native_editor_control(state, processor).action.expect("Rack Open");
    let before_dispatch = state.audio_playback_snapshot().output.expect("output before Rack Open");
    state.dispatch_action(action).unwrap();
    let after_dispatch = state.audio_playback_snapshot().output.expect("output after Rack Open");

    // Keep the producer fed while the native editor runs. Project the full
    // Mixer only at the action and after its exact completion.
    poll_editor_operation(state, |_, outcome| {
        let Outcome::Opened { target, width, height } = outcome else {
            panic!("Rack Open did not attach during playback: {outcome:?}");
        };
        assert_eq!(target.instance, processor);
        assert!(width > 0 && height > 0);
    });
    let callback_deadline = Instant::now() + Duration::from_secs(1);
    let (after, device_after) = loop {
        let after = state.audio_playback_snapshot();
        let device = after.output.expect("same physical audio output");
        assert!(device.active);
        if device.active_callback_consumed_frames > device_before.active_callback_consumed_frames {
            break (after, device);
        }
        assert!(
            Instant::now() < callback_deadline,
            "physical callback stopped after opening"
        );
        state.pump_audio_output().unwrap();
        std::thread::sleep(Duration::from_millis(1));
    };
    assert_eq!(after.generation, before.generation);
    assert_eq!(
        device_after.stream_generation,
        device_before.stream_generation
    );
    assert_eq!(
        device_after.underrun_frames(),
        device_before.underrun_frames(),
        "physical underrun counts before dispatch: {}, after dispatch: {}",
        before_dispatch.underrun_frames(),
        after_dispatch.underrun_frames(),
    );
    assert_eq!(
        after.underrun_recovery_count,
        before.underrun_recovery_count
    );
    assert_eq!(
        after.render_substitution_count,
        before.render_substitution_count
    );
    assert_eq!(
        projected_native_editor_control(state, processor).label_key,
        "native-editor-close"
    );

    assert!(state.begin_project_close().unwrap());
    assert!(
        !state.is_playing(),
        "Project Close must quiesce transport before editor detachment"
    );
    assert!(state.audio_playback_snapshot().output.is_none_or(|output| !output.active));
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        match state.poll_project_close() {
            crate::app::ProjectClosePoll::Closed => break,
            crate::app::ProjectClosePoll::Pending => {
                assert!(Instant::now() < deadline, "project close did not settle");
                std::thread::sleep(Duration::from_millis(1));
            }
            result => panic!("project close during physical playback failed: {result:?}"),
        }
    }
    assert!(!state.has_open_project());
    assert!(state.audio_playback_snapshot().output.is_none_or(|output| !output.active));
}

fn wait_for_steady_device_playback(state: &mut AppState, frames: u64) -> AudioPlaybackSnapshot {
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut steady = None;
    loop {
        state.pump_audio_output().expect("pump the actual physical output");
        let snapshot = state.audio_playback_snapshot();
        let engine = state.playback_engine.snapshot();
        if state.is_playback_priming()
            && snapshot.activation_preroll_satisfied
            && state.audio_playback.native_control_hold_generation().is_none()
        {
            // Audio-device gate uses the existing headless Viewer readiness seam.
            if state.pending_playback_frame_demand_identity().is_some() {
                state.observe_viewer_frame_delivery(mondrian_playback::FrameDeliveryKind::Ready);
            }
            if let Some(demand) =
                state.playback_engine.frame_demand().map(|demand| demand.identity())
            {
                state.observe_video_preroll_at_wall(
                    demand,
                    0,
                    0,
                    true,
                    mondrian_playback::VideoPrerollSuccessor::Ready,
                    Instant::now(),
                );
            }
        }
        if let Some(output) = snapshot.output.filter(|output| {
            output.active
                && output.buffered_frames > 0
                && snapshot.state == AudioPlaybackState::Active
                && engine.clock_master == Some(mondrian_playback::ClockMaster::AudioDevice)
        }) {
            let identity = (
                snapshot.generation,
                output.stream_generation,
                output.underrun_frames(),
            );
            let (start, consumed) =
                steady.get_or_insert((identity, output.active_callback_consumed_frames));
            if *start != identity {
                steady = Some((identity, output.active_callback_consumed_frames));
            } else if output.active_callback_consumed_frames.saturating_sub(*consumed) >= frames {
                return snapshot;
            }
        } else {
            steady = None;
        }
        assert!(
            Instant::now() < deadline,
            "device playback never stabilized: {snapshot:?}"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn open_rack_editor(
    state: &mut AppState,
    processor_id: mondrian_core::AudioProcessorInstanceId,
) -> (
    mondrian_core::AudioPcmRendererMaterializationId,
    mondrian_core::NativeAudioEditorTarget,
) {
    let action = settled_rack_action(state, processor_id, "native-editor-open");
    state.dispatch_action(action).unwrap();
    poll_editor_operation(state, |renderer, outcome| {
        let Outcome::Opened { target, width, height } = outcome else {
            panic!("Rack Open did not attach: {outcome:?}");
        };
        assert_eq!(target.instance, processor_id);
        assert!(width > 0 && height > 0);
        (renderer, target)
    })
}

fn settled_rack_action(
    state: &mut AppState,
    processor: mondrian_core::AudioProcessorInstanceId,
    label: &str,
) -> mondrian_editor_state::Action {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let control = projected_native_editor_control(state, processor);
        if control.label_key != "native-editor-control-pending" {
            assert_eq!(control.label_key, label);
            return control.action.expect("Rack action is ready after the native handoff");
        }
        assert!(control.action.is_none());
        assert!(
            Instant::now() < deadline,
            "Rack author handoff did not settle for {label}"
        );
        state
            .pump_audio_output_clocked_for_test(&mut Instant::now, &mut |_, _| {})
            .unwrap();
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn poll_editor_operation<T>(
    state: &mut AppState,
    observe: impl FnOnce(mondrian_core::AudioPcmRendererMaterializationId, Outcome) -> T,
) -> T {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let mut receipt = None;
        state
            .pump_audio_output_clocked_for_test(&mut Instant::now, &mut |_, event| {
                if let AudioPlaybackEvent::NativeEditorObserved { renderer_id, outcome, .. } = event
                {
                    assert!(receipt.replace((*renderer_id, *outcome)).is_none());
                }
            })
            .unwrap();
        if let Some((renderer, outcome)) = receipt {
            return observe(renderer, outcome);
        }
        assert!(
            Instant::now() < deadline,
            "Rack editor operation never settled"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}
