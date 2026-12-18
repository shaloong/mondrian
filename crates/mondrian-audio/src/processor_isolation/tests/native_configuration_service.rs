//! Real persistent-worker control oracle; candidate installation is a separate gate.
use super::*;
use std::num::NonZeroU64;

#[test]
#[ignore = "requires current Product and the large-state build of the CLAP gain fixture"]
fn installed_clap_large_author_state_survives_discovery_and_worker_entry() {
    let catalog = DiscoveredClapAudioProcessorSpecResolver::discover(
        native_path("MONDRIAN_CLAP_TEST_HELPER"),
        [native_path("MONDRIAN_CLAP_LARGE_STATE_TEST_PLUGIN")],
    )
    .unwrap();
    let [descriptor] = catalog.descriptors().try_into().expect("one gain fixture");
    for processing_mode in [AudioProcessingMode::Realtime, AudioProcessingMode::Offline] {
        let render = AudioRenderContract { processing_mode, ..test_render_contract() };
        let fresh = catalog.create_instance(&descriptor.plugin_id, render, None).unwrap();
        let mut state = fresh.opaque_state.as_ref().expect("actual captured state").to_vec();
        assert!(state.len() > 64 * 1024);
        assert!(state.len() <= crate::NATIVE_AUDIO_AUTHOR_CONFIGURATION_BYTES);
        assert!(state[4..].iter().all(|&byte| byte == 0xa5));
        let gain = 0.375_f32;
        state[..4].copy_from_slice(&gain.to_le_bytes());
        let mut invalid = state.clone();
        *invalid.last_mut().unwrap() ^= 1;
        assert!(catalog.create_instance(&descriptor.plugin_id, render, Some(invalid)).is_err());
        let authored = catalog
            .create_instance(&descriptor.plugin_id, render, Some(state.clone()))
            .unwrap();
        assert_eq!(
            authored.opaque_state.as_ref().map(AsRef::as_ref),
            Some(state.as_slice())
        );
        let parameter_ids: Vec<_> = authored.parameters.keys().cloned().collect();
        assert_eq!(parameter_ids.len(), 1);
        let factory =
            IsolatedAudioProcessorFactory::prepare(configuration_spec(&catalog, &authored, render))
                .unwrap();
        let mut processor = factory.create(None).unwrap();
        processor.enter_state(0).unwrap();
        let mut audio = configuration_audio(&[]);
        let empty = 0..0;
        processor
            .process(
                configuration_context(0, processing_mode),
                &mut audio,
                AudioParameterEventBatch::new(
                    0,
                    4,
                    &parameter_ids,
                    std::slice::from_ref(&empty),
                    &[],
                ),
            )
            .unwrap();
        assert_eq!(audio.main, [gain, -0.5 * gain].repeat(4));
    }
}

#[test]
#[ignore = "normal Product and native VST3 Sidechain mode13; active titles and continuous PCM"]
fn installed_vst3_bus_title_notice_updates_the_bound_owner_without_reprepare() {
    let helper = native_path("MONDRIAN_VST3_TEST_HELPER");
    let binary = native_path("MONDRIAN_VST3_SIDECHAIN_TEST_PLUGIN");
    let catalog = DiscoveredVst3AudioProcessorSpecResolver::discover(helper, [binary]).unwrap();
    let class = &catalog.descriptors()[0].class_id;
    let render = test_render_contract();
    let authored = catalog
        .create_instance(class, render, Some(vst3_sidechain_snapshot(0.5, 13)))
        .unwrap();
    let parameter_ids: Vec<_> = authored.parameters.keys().cloned().collect();
    let spec = configuration_spec(&catalog, &authored, render);
    let keys = auxiliary_keys(&spec);
    let factory = IsolatedAudioProcessorFactory::prepare(spec).unwrap();
    let mut processor = factory.create(None).unwrap();
    processor.enter_state(0).unwrap();
    let object = processor.native_audio_object_observation().unwrap().unwrap();
    let binding = crate::NativeAudioObjectBindRequest {
        binding: mondrian_core::AudioProcessorBindingId::new(),
        expected_object: object,
    };
    assert!(matches!(
        processor.bind_native_audio_object(binding).unwrap(),
        crate::NativeAudioObjectBindOutcome::Bound(_)
    ));
    let initial = processor.query_native_port_names(binding, 0).unwrap().unwrap();
    assert_eq!(initial.main_output.as_deref(), Some("Audio"));
    assert_eq!(initial.auxiliary_inputs, factory.auxiliary_input_names());

    let render_pcm = |processor: &mut dyn AudioProcessor, start| {
        let mut audio = configuration_audio(&keys);
        let ranges = [Range { start: 0, end: 0 }];
        processor
            .process(
                configuration_context(start, render.processing_mode),
                &mut audio,
                AudioParameterEventBatch::new(start, 4, &parameter_ids, &ranges, &[]),
            )
            .unwrap();
        assert_constant_delay(&audio.main, usize::try_from(start).unwrap(), 3);
    };

    render_pcm(&mut *processor, 0);
    // A controller read after actual DSP asks the connected component to rename.
    assert!(processor.query_native_parameter(binding, 0).unwrap().is_ok());
    assert_eq!(processor.native_configuration_cohort().unwrap(), None);
    let wrong = crate::NativeAudioObjectBindRequest {
        binding: mondrian_core::AudioProcessorBindingId::new(),
        ..binding
    };
    assert_eq!(processor.query_native_port_names(wrong, 0).unwrap(), None);
    let updated = processor
        .query_native_port_names(binding, initial.revision.get())
        .unwrap()
        .expect("new titles from the same active VST3 object");
    assert!(updated.revision > initial.revision);
    assert_eq!(updated.main_output.as_deref(), Some("主输出更新 🔊"));
    assert_eq!(updated.auxiliary_inputs[0].name, "侧链更新 🎚");
    assert_eq!(
        updated.auxiliary_inputs.iter().map(|name| &name.bus_key).collect::<Vec<_>>(),
        initial.auxiliary_inputs.iter().map(|name| &name.bus_key).collect::<Vec<_>>()
    );
    assert_eq!(
        processor.query_native_port_names(binding, updated.revision.get()).unwrap(),
        None
    );
    render_pcm(&mut *processor, 4);
    assert_eq!(
        processor.native_audio_object_observation().unwrap(),
        Some(object)
    );
}

#[test]
#[ignore = "requires normal Product and the native VST3 Sidechain startup-stop audit"]
fn installed_vst3_rejected_startup_retains_native_owner_when_stop_refuses() {
    let helper = native_path("MONDRIAN_VST3_TEST_HELPER");
    let binary = native_path("MONDRIAN_VST3_SIDECHAIN_TEST_PLUGIN");
    let audit = native_path("MONDRIAN_VST3_RETIREMENT_AUDIT");
    assert_eq!(
        std::env::var("MONDRIAN_VST3_RETIREMENT_REFUSAL").as_deref(),
        Ok("startup-stop")
    );
    assert!(
        audit.read_dir().unwrap().next().is_none(),
        "exclusive native audit directory"
    );
    let catalog = DiscoveredVst3AudioProcessorSpecResolver::discover(helper, [binary]).unwrap();
    let class = &catalog.descriptors()[0].class_id;
    let render = test_render_contract();
    let authored = catalog
        .create_instance(class, render, Some(vst3_sidechain_snapshot(0.5, 5)))
        .expect("stopped probe sees the original execution contract");
    let spec = configuration_spec(&catalog, &authored, render);
    let factory = IsolatedAudioProcessorFactory::prepare(spec).unwrap();
    let Err(error) = factory.create(None) else {
        panic!("changed latency after native start must prevent Ready");
    };
    let AudioProcessorHostError::WorkerFailed { operation: "startup", detail } = error else {
        panic!("expected an isolated Worker startup rejection: {error}");
    };
    assert!(
        detail.contains("VST3 latency or tail changed since contract probe"),
        "{detail}"
    );
    let receipts: Vec<_> = audit.read_dir().unwrap().map(|entry| entry.unwrap().path()).collect();
    let [receipt] = receipts.as_slice() else {
        panic!("expected one rejected native Worker: {receipts:?}");
    };
    assert_eq!(std::fs::read_to_string(receipt).unwrap(), "start\nstop\n");
}

#[test]
#[ignore = "requires normal Product and the native VST3 Sidechain retirement audit"]
fn installed_vst3_reconfigure_refusal_prevents_more_native_lifecycle_calls() {
    let helper = native_path("MONDRIAN_VST3_TEST_HELPER");
    let binary = native_path("MONDRIAN_VST3_SIDECHAIN_TEST_PLUGIN");
    let audit = native_path("MONDRIAN_VST3_RETIREMENT_AUDIT");
    assert!(audit.is_dir());
    let (phase, prefix) = match std::env::var("MONDRIAN_VST3_RETIREMENT_REFUSAL").as_deref() {
        Ok("stop") => ("StopProcessing", "stop\n"),
        Ok("deactivate") => ("Deactivate", "stop\ndeactivate\n"),
        _ => panic!("expected a native stop or deactivate refusal"),
    };
    let catalog = DiscoveredVst3AudioProcessorSpecResolver::discover(helper, [binary]).unwrap();
    let class = &catalog.descriptors()[0].class_id;
    let mode = AudioProcessingMode::Offline;
    let render = AudioRenderContract { processing_mode: mode, ..test_render_contract() };
    let authored = catalog
        .create_instance(class, render, Some(vst3_sidechain_snapshot(0.5, 5)))
        .unwrap();
    let ids: Vec<_> = authored.parameters.keys().cloned().collect();
    let spec = configuration_spec(&catalog, &authored, render);
    let keys = auxiliary_keys(&spec);
    let exits = super::super::supervisor::RetainedWorkerExits::default();
    let mut factory = IsolatedAudioProcessorFactory::prepare(spec).unwrap();
    Arc::get_mut(&mut factory).unwrap().retained_create_test_hook =
        Some(exits.observe_natural_exit_hook());
    let mut processor = factory.create(None).unwrap();
    let pid = processor.native_audio_object_observation().unwrap().unwrap().process_id().get();
    let receipt = audit.join(format!("{pid}.audit"));
    assert!(!receipt.exists(), "exclusive native retirement witness");
    let cohort = trigger_vst3_configuration(&mut *processor, &keys, &ids, mode, Some(0.5));
    let error = processor
        .service_native_configuration(NativeConfigurationControlRequest {
            expected_cohort: cohort,
            control_token: NonZeroU64::new(17).unwrap(),
            canonical_constant_values: &[Some(0.5)],
            configuration_limit_bytes: 128 * 1024,
            control_buffer_grant_bytes: 1024 * 1024,
        })
        .expect_err("a refused lifecycle cannot publish a replacement configuration");
    assert!(error.to_string().contains(phase), "{error}");
    assert!(matches!(
        processor.native_configuration_cohort(),
        Err(AudioProcessorHostError::PoisonedInstance)
    ));
    drop(processor);
    let status = exits.take(pid).settled_status();
    assert_eq!(std::fs::read_to_string(receipt).unwrap(), prefix);
    assert_eq!(
        status.code(),
        Some(1),
        "observe the original child's own failure exit"
    );
}

#[test]
#[ignore = "fresh production helper and owned VST3 modes5/6; typed control must produce a real retained candidate"]
fn installed_vst3_retained_configuration_candidate_uses_actual_component_profile() {
    let helper = native_path("MONDRIAN_VST3_TEST_HELPER");
    let binary = native_path("MONDRIAN_VST3_SIDECHAIN_TEST_PLUGIN");
    let catalog = DiscoveredVst3AudioProcessorSpecResolver::discover(helper, [binary])
        .expect("profile catalog");
    let class = &catalog.descriptors()[0].class_id;
    for mode in [AudioProcessingMode::Realtime, AudioProcessingMode::Offline] {
        let render = AudioRenderContract { processing_mode: mode, ..test_render_contract() };
        let authored = catalog
            .create_instance(class, render, Some(vst3_sidechain_snapshot(0.5, 5)))
            .expect("native configuration profile");
        let ids: Vec<_> = authored.parameters.keys().cloned().collect();
        let spec = configuration_spec(&catalog, &authored, render);
        let keys = auxiliary_keys(&spec);
        assert_eq!(
            spec.plugin_execution_contract.algorithmic_latency_frames(),
            3
        );
        let mut processor = IsolatedAudioProcessorFactory::prepare(spec)
            .expect("profile factory")
            .create(None)
            .expect("retained profile child");
        let cohort = trigger_vst3_configuration(&mut *processor, &keys, &ids, mode, Some(0.5));
        let token = NonZeroU64::new(17).expect("service token");
        // A controller mirror value cannot substitute for the actual successful
        // component DSP configuration. Wrong scalar profile leaves requests live.
        let refused = processor
            .service_native_configuration(NativeConfigurationControlRequest {
                expected_cohort: cohort,
                control_token: token,
                canonical_constant_values: &[Some(0.25)],
                configuration_limit_bytes: 128 * 1024,
                control_buffer_grant_bytes: 1024 * 1024,
            })
            .expect("typed profile refusal");
        assert_eq!(
            refused,
            NativeConfigurationControlOutcome::CapabilityRefused(
                NativeConfigurationRefusal::UnsupportedConstantProfile
            )
        );
        assert_eq!(
            processor.native_configuration_cohort().expect("retained child"),
            Some(cohort)
        );
        let below_grant = processor
            .service_native_configuration(NativeConfigurationControlRequest {
                expected_cohort: cohort,
                control_token: token,
                canonical_constant_values: &[Some(0.5)],
                configuration_limit_bytes: 128 * 1024,
                control_buffer_grant_bytes: 128 * 1024,
            })
            .expect("typed incremental byte-grant refusal");
        assert_eq!(
            below_grant,
            NativeConfigurationControlOutcome::CapabilityRefused(
                NativeConfigurationRefusal::BufferGrantExceeded
            )
        );
        assert_eq!(
            processor
                .native_configuration_cohort()
                .expect("retained pending after insufficient grant"),
            Some(cohort)
        );
        let ready = processor
            .service_native_configuration(NativeConfigurationControlRequest {
                expected_cohort: cohort,
                control_token: token,
                canonical_constant_values: &[Some(0.5)],
                configuration_limit_bytes: 128 * 1024,
                control_buffer_grant_bytes: 1024 * 1024,
            })
            .expect("bounded actual retained service");
        let NativeConfigurationControlOutcome::ReadyForInstall(candidate) = ready else {
            panic!("actual component candidate expected: {ready:?}");
        };
        assert_candidate(
            &candidate,
            cohort,
            token,
            NativeConfigurationFormat::Vst3ComponentAndController,
        );
        assert_blocked_retained(&mut *processor, &keys, 8, mode);
        // Independently instantiate the published configuration twice. Neither
        // controller-only writes nor reused old DSP history can satisfy this PCM.
        for _ in 0..2 {
            let fresh = catalog
                .create_instance(class, render, Some(candidate.configuration.clone()))
                .expect("real restored seed probe");
            assert_fresh_candidate(&catalog, &fresh, render, candidate.observed_contract);
        }
    }
}

#[test]
#[ignore = "normal Product and actual VST3 controller notifications during state restore and activation"]
fn installed_vst3_cold_configuration_preserves_newer_same_bit_notice() {
    let catalog = DiscoveredVst3AudioProcessorSpecResolver::discover(
        native_path("MONDRIAN_VST3_TEST_HELPER"),
        [native_path("MONDRIAN_VST3_SIDECHAIN_TEST_PLUGIN")],
    )
    .expect("cold configuration catalog");
    let render = test_render_contract();
    let instance = catalog
        .create_instance(
            &catalog.descriptors()[0].class_id,
            render,
            Some(vst3_sidechain_snapshot(0.5, 20)),
        )
        .expect("restored mono detector");
    let spec = configuration_spec(&catalog, &instance, render);
    assert_eq!(
        spec.auxiliary_inputs.buses[0].channel_layout,
        AudioChannelLayout::Mono
    );
    let mut processor = IsolatedAudioProcessorFactory::prepare(spec).unwrap().create(None).unwrap();
    let cohort = processor
        .native_configuration_cohort()
        .expect("same native object")
        .expect("callback emitted during activation must still be pending");
    assert_eq!(
        cohort.request,
        mondrian_core::NativeAudioReprepareRequest::Vst3Restart { flags: 2 | 8 }
    );
    assert_eq!(
        cohort.serial, 2,
        "one callback at restore, one at activation"
    );
    assert_eq!(
        processor.enter_state(0),
        Err(AudioProcessorHostError::ReprepareRequired(
            crate::NativeObservedRequest::Cohort(cohort)
        ))
    );
}

#[test]
#[ignore = "normal Product and native VST3 Sidechain activation-latency fixture"]
fn installed_vst3_activation_latency_is_observed_before_first_signal() {
    qualify_unchanged_vst3_latency(30);
}

#[test]
#[ignore = "normal Product and VST3 sidechain fixture with a first-process latency request"]
fn installed_vst3_first_process_latency_reuses_activation_once_then_reloads_on_seek() {
    qualify_unchanged_vst3_latency(31);
}

fn qualify_unchanged_vst3_latency(profile: u32) {
    let catalog = DiscoveredVst3AudioProcessorSpecResolver::discover(
        native_path("MONDRIAN_VST3_TEST_HELPER"),
        [native_path("MONDRIAN_VST3_SIDECHAIN_TEST_PLUGIN")],
    )
    .unwrap();
    for processing_mode in [AudioProcessingMode::Realtime, AudioProcessingMode::Offline] {
        let render = AudioRenderContract { processing_mode, ..test_render_contract() };
        let authored = catalog
            .create_instance(
                &catalog.descriptors()[0].class_id,
                render,
                Some(vst3_sidechain_snapshot(0.5, profile)),
            )
            .unwrap();
        let spec = configuration_spec(&catalog, &authored, render);
        let latency = spec.plugin_execution_contract.algorithmic_latency_frames();
        assert!(latency > 0);
        let keys = auxiliary_keys(&spec);
        let ids: Vec<_> = authored.parameters.keys().cloned().collect();
        let mut processor =
            IsolatedAudioProcessorFactory::prepare(spec).unwrap().create(None).unwrap();
        let original = processor.native_audio_object_observation().unwrap().unwrap();
        let cohort = match profile {
            30 => processor.native_configuration_cohort().unwrap().expect("activation notice"),
            31 => trigger_vst3_configuration(&mut *processor, &keys, &ids, processing_mode, None),
            _ => unreachable!(),
        };
        assert_eq!(
            cohort.request,
            mondrian_core::NativeAudioReprepareRequest::Vst3Restart { flags: 8 }
        );
        let outcome = processor
            .service_native_configuration(NativeConfigurationControlRequest {
                expected_cohort: cohort,
                control_token: NonZeroU64::new(1).unwrap(),
                canonical_constant_values: &vec![None; ids.len()],
                configuration_limit_bytes: 128 * 1024,
                control_buffer_grant_bytes: 1024 * 1024,
            })
            .unwrap();
        let NativeConfigurationControlOutcome::ReadyForInstall(candidate) = outcome else {
            panic!("unchanged latency capture: {outcome:?}");
        };
        assert_eq!(
            candidate.observed_contract.algorithmic_latency_frames(),
            latency
        );
        let ticket = NativeConfigurationSeedTicket::from_candidate(&candidate);
        let staged = processor
            .stage_native_configuration_seed(NativeConfigurationSeedRequest {
                ticket,
                configuration: &candidate.configuration,
                seed_capacity_grant_bytes: 128 * 1024,
            })
            .unwrap();
        assert!(matches!(
            staged,
            NativeConfigurationSeedOutcome::Accepted(_)
        ));
        assert_eq!(
            processor.commit_native_configuration_seed(ticket).unwrap(),
            staged
        );
        processor.enter_state(0).unwrap();
        assert_eq!(
            processor.native_audio_object_observation().unwrap(),
            Some(original)
        );
        assert_eq!(processor.native_configuration_cohort().unwrap(), None);
        for start in [0, 4, 8] {
            let mut audio = configuration_audio(&keys);
            processor
                .process(
                    configuration_context(start, processing_mode),
                    &mut audio,
                    AudioParameterEventBatch::new(
                        start,
                        4,
                        &ids,
                        std::slice::from_ref(&(0..0)),
                        &[],
                    ),
                )
                .unwrap();
            assert_constant_delay(&audio.main, start as usize, latency);
        }
        assert_eq!(processor.preflight_reprepare().unwrap(), None);
        if profile == 31 {
            processor.enter_state(0).expect("ordinary seek after consuming the restart");
            let next = processor.native_audio_object_observation().unwrap().unwrap();
            assert_eq!(next.process_id(), original.process_id());
            assert!(next.object_serial() > original.object_serial());
        }
    }
}

#[test]
#[ignore = "current Product and native VST3 sidechain with controller-issued I/O restart"]
fn installed_vst3_io_restart_negotiates_before_activation_or_refuses() {
    let catalog = DiscoveredVst3AudioProcessorSpecResolver::discover(
        native_path("MONDRIAN_VST3_TEST_HELPER"),
        [native_path("MONDRIAN_VST3_SIDECHAIN_TEST_PLUGIN")],
    )
    .expect("I/O restart catalog");
    let class = &catalog.descriptors()[0].class_id;
    for mode in [AudioProcessingMode::Realtime, AudioProcessingMode::Offline] {
        let render = AudioRenderContract { processing_mode: mode, ..test_render_contract() };
        for (fixture, flags, succeeds) in [(14, 2 | 8, true), (15, 2, false), (21, 2 | 8, true)] {
            let authored = catalog
                .create_instance(class, render, Some(vst3_sidechain_snapshot(0.5, fixture)))
                .expect("old stereo sidechain");
            let ids: Vec<_> = authored.parameters.keys().cloned().collect();
            let spec = configuration_spec(&catalog, &authored, render);
            let keys = auxiliary_keys(&spec);
            let factory =
                IsolatedAudioProcessorFactory::prepare(spec).expect("I/O restart factory");
            let mut processor = factory.create(None).expect("old stereo owner");
            let object = processor.native_audio_object_observation().unwrap();
            let cohort =
                trigger_vst3_configuration_flags(&mut *processor, &keys, &ids, mode, None, flags);
            let token = NonZeroU64::MIN;
            let request = || NativeConfigurationControlRequest {
                expected_cohort: cohort,
                control_token: token,
                canonical_constant_values: &[None],
                configuration_limit_bytes: 128 * 1024,
                control_buffer_grant_bytes: 1024 * 1024,
            };
            let result = processor
                .service_native_configuration(request())
                .expect("I/O configuration outcome");
            assert_blocked_retained(&mut *processor, &keys, 8, mode);
            if fixture == 21 {
                let NativeConfigurationControlOutcome::AudioPortsChanged(proposal) = result else {
                    panic!("inactive VST3 Aux width observation was refused: {result:?}");
                };
                let observed: Vec<_> = proposal
                    .auxiliary_inputs()
                    .map(|port| (port.native_id, port.channel_layout))
                    .collect();
                assert_eq!(
                    observed,
                    [
                        (1, AudioChannelLayout::Mono),
                        (2, AudioChannelLayout::Stereo)
                    ]
                );
                let bound =
                    native_audio_port_buffer_reservation(&proposal, render.max_block_frames)
                        .unwrap();
                let mut buffers = NativeAudioPortBufferRequest {
                    proposal,
                    max_block_frames: render.max_block_frames,
                    buffer_grant_bytes: bound - 1,
                };
                assert_eq!(
                    processor.stage_native_audio_port_buffers(buffers).unwrap(),
                    NativeAudioPortBufferOutcome::Refused(
                        NativeConfigurationRefusal::BufferGrantExceeded
                    ),
                );
                buffers.buffer_grant_bytes = bound;
                let NativeAudioPortBufferOutcome::Staged(buffers) =
                    processor.stage_native_audio_port_buffers(buffers).unwrap()
                else {
                    panic!("VST3 replacement buffers were refused");
                };
                assert!(buffers.allocated_bytes > 0 && buffers.allocated_bytes <= bound);
                let mut mapping = NativeAudioPortMappingRequest {
                    basis: crate::NativeAudioPortMappingBasis::Pcm(buffers),
                    channel_layout: render.channel_layout,
                    parameter_lane_count: ids.len(),
                    parameter_event_capacity: factory.spec.parameter_event_capacity,
                    note_event_capacity: factory.spec.note_input_contract.limits.input_events,
                    note_end_capacity: factory.spec.note_input_contract.limits.output_ends,
                    auxiliary_output_channels: factory.spec.auxiliary_outputs.channel_count(),
                    mapping_grant_bytes: 0,
                };
                mapping.mapping_grant_bytes =
                    native_audio_port_mapping_reservation(mapping).unwrap();
                assert!(matches!(
                    processor.stage_native_audio_port_mapping(mapping).unwrap(),
                    NativeAudioPortMappingOutcome::Staged(_)
                ));
                let NativeConfigurationControlOutcome::ReadyForInstall(candidate) =
                    processor.service_native_configuration(request()).unwrap()
                else {
                    panic!("VST3 updated audio contract was refused");
                };
                assert_eq!(processor.native_audio_object_observation().unwrap(), object);
                assert_candidate(
                    &candidate,
                    cohort,
                    token,
                    NativeConfigurationFormat::Vst3ComponentAndController,
                );
                let identity = NativeConfigurationSeedTicket::from_candidate(&candidate);
                let rebound = factory
                    .with_native_reprepare_configuration(
                        identity,
                        &candidate.configuration,
                        Some(&proposal),
                        None,
                        None,
                        &mut |_| {},
                    )
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    rebound.auxiliary_input_contract().buses[0].channel_layout,
                    AudioChannelLayout::Mono
                );
                drop(processor);
                rebound.create(None).unwrap().enter_state(0).unwrap();
                continue;
            }
            if succeeds {
                let NativeConfigurationControlOutcome::ReadyForInstall(candidate) = result else {
                    panic!("negotiable stereo graph must produce a candidate: {result:?}");
                };
                assert_candidate(
                    &candidate,
                    cohort,
                    token,
                    NativeConfigurationFormat::Vst3ComponentAndController,
                );
                let fresh = catalog
                    .create_instance(class, render, Some(candidate.configuration.clone()))
                    .expect("restore the negotiated seed");
                assert_fresh_candidate(&catalog, &fresh, render, candidate.observed_contract);
            } else {
                assert_eq!(
                    result,
                    NativeConfigurationControlOutcome::CapabilityRefused(
                        NativeConfigurationRefusal::MetadataChanged
                    )
                );
                assert_eq!(
                    processor.native_configuration_cohort().unwrap(),
                    Some(cohort)
                );
            }
        }
    }
}

#[test]
#[ignore = "current Product and owned VST3 mode5; native-owned lane retained without canonical parameter replay"]
fn installed_vst3_retained_configuration_captures_native_owned_lane_without_parameter_replay() {
    let catalog = DiscoveredVst3AudioProcessorSpecResolver::discover(
        native_path("MONDRIAN_VST3_TEST_HELPER"),
        [native_path("MONDRIAN_VST3_SIDECHAIN_TEST_PLUGIN")],
    )
    .unwrap();
    let class = &catalog.descriptors()[0].class_id;
    for mode in [AudioProcessingMode::Realtime, AudioProcessingMode::Offline] {
        let render = AudioRenderContract { processing_mode: mode, ..test_render_contract() };
        let authored = catalog
            .create_instance(class, render, Some(vst3_sidechain_snapshot(0.5, 5)))
            .unwrap();
        let ids = authored.parameters.keys().cloned().collect::<Vec<_>>();
        let spec = configuration_spec(&catalog, &authored, render);
        let keys = auxiliary_keys(&spec);
        let mut processor =
            IsolatedAudioProcessorFactory::prepare(spec).unwrap().create(None).unwrap();
        let cohort = trigger_vst3_configuration(&mut *processor, &keys, &ids, mode, None);
        let before = processor.native_audio_object_observation().unwrap().unwrap();
        let outcome = processor
            .service_native_configuration(NativeConfigurationControlRequest {
                expected_cohort: cohort,
                control_token: NonZeroU64::new(83).unwrap(),
                canonical_constant_values: &[None],
                configuration_limit_bytes: 128 * 1024,
                control_buffer_grant_bytes: 1024 * 1024,
            })
            .unwrap();
        let NativeConfigurationControlOutcome::ReadyForInstall(candidate) = outcome else {
            panic!("actual native-owned candidate: {outcome:?}");
        };
        assert_eq!(
            processor.native_audio_object_observation().unwrap(),
            Some(before)
        );
        assert_candidate(
            &candidate,
            cohort,
            NonZeroU64::new(83).unwrap(),
            NativeConfigurationFormat::Vst3ComponentAndController,
        );
        assert_blocked_retained(&mut *processor, &keys, 8, mode);
        let fresh = catalog
            .create_instance(class, render, Some(candidate.configuration.clone()))
            .unwrap();
        assert_fresh_candidate(&catalog, &fresh, render, candidate.observed_contract);
    }
}
#[test]
#[ignore = "fresh production helper + owned CLAP mode7; typed retained control and independent restored seed PCM"]
fn installed_clap_retained_configuration_candidate_captures_actual_activated_profile() {
    let catalog = DiscoveredClapAudioProcessorSpecResolver::discover(
        native_path("MONDRIAN_CLAP_TEST_HELPER"),
        [native_path("MONDRIAN_CLAP_SIDECHAIN_TEST_PLUGIN")],
    )
    .expect("CLAP control catalog");
    for mode in [AudioProcessingMode::Realtime, AudioProcessingMode::Offline] {
        let render = AudioRenderContract { processing_mode: mode, ..test_render_contract() };
        let authored = catalog
            .create_instance(
                "org.mondrian.fixture.sidechain",
                render,
                Some(clap_configuration(7, false)),
            )
            .expect("actual CLAP profile");
        let (mut processor, keys, cohort) = trigger_clap_configuration(&catalog, &authored, render);
        let token = NonZeroU64::new(19).expect("service token");
        let below_grant = processor
            .service_native_configuration(NativeConfigurationControlRequest {
                expected_cohort: cohort,
                control_token: token,
                canonical_constant_values: &[],
                configuration_limit_bytes: 64 * 1024,
                control_buffer_grant_bytes: 1024,
            })
            .expect("CLAP bounded grant refusal");
        assert_eq!(
            below_grant,
            NativeConfigurationControlOutcome::CapabilityRefused(
                NativeConfigurationRefusal::BufferGrantExceeded
            )
        );
        assert_eq!(
            processor.native_configuration_cohort().expect("retained pending"),
            Some(cohort)
        );
        let ready = processor
            .service_native_configuration(NativeConfigurationControlRequest {
                expected_cohort: cohort,
                control_token: token,
                canonical_constant_values: &[],
                configuration_limit_bytes: 64 * 1024,
                control_buffer_grant_bytes: 64 * 1024,
            })
            .expect("retained native CLAP service");
        let NativeConfigurationControlOutcome::ReadyForInstall(candidate) = ready else {
            panic!("real CLAP candidate expected: {ready:?}");
        };
        assert_candidate(
            &candidate,
            cohort,
            token,
            NativeConfigurationFormat::ClapState,
        );
        assert_eq!(
            candidate.configuration,
            clap_project_configuration_after_restart()
        );
        assert_blocked_retained(&mut *processor, &keys, 12, mode);
        let repeated = processor
            .service_native_configuration(NativeConfigurationControlRequest {
                expected_cohort: cohort,
                control_token: token,
                canonical_constant_values: &[],
                configuration_limit_bytes: 64 * 1024,
                control_buffer_grant_bytes: 128 * 1024,
            })
            .expect("candidate owner remains live and stopped");
        assert_eq!(
            repeated,
            NativeConfigurationControlOutcome::CapabilityRefused(
                NativeConfigurationRefusal::AwaitingInstallation
            )
        );
        for _ in 0..2 {
            let fresh = catalog
                .create_instance(
                    "org.mondrian.fixture.sidechain",
                    render,
                    Some(candidate.configuration.clone()),
                )
                .expect("actual fresh CLAP state");
            assert_fresh_candidate(&catalog, &fresh, render, candidate.observed_contract);
        }
    }
}

#[test]
#[ignore = "normal Product and owned CLAP mode37; cold reopen from a captured auxiliary input roster"]
fn installed_clap_auxiliary_input_reprepare_factory_reopens_captured_roster() {
    let catalog = DiscoveredClapAudioProcessorSpecResolver::discover(
        native_path("MONDRIAN_CLAP_TEST_HELPER"),
        [native_path("MONDRIAN_CLAP_SIDECHAIN_TEST_PLUGIN")],
    )
    .unwrap();
    let render = test_render_contract();
    let mut state = vec![37];
    state.extend_from_slice(&0.5_f32.to_le_bytes());
    let authored = catalog
        .create_instance("org.mondrian.fixture.sidechain", render, Some(state))
        .unwrap();
    let factory =
        IsolatedAudioProcessorFactory::prepare(configuration_spec(&catalog, &authored, render))
            .unwrap();
    let (mut worker, _, cohort) = trigger_clap_configuration(&catalog, &authored, render);
    let request = || NativeConfigurationControlRequest {
        expected_cohort: cohort,
        control_token: NonZeroU64::new(19).unwrap(),
        canonical_constant_values: &[],
        configuration_limit_bytes: 64 * 1024,
        control_buffer_grant_bytes: 64 * 1024,
    };
    let (proposal, candidate) = capture_clap_port_change(&mut *worker, &factory, render, request);
    assert_eq!(candidate.configuration[0], 38);
    let seed = NativeConfigurationSeedTicket::from_candidate(&candidate);
    let mut peak = 0;
    let rebound = factory
        .with_native_reprepare_configuration(
            seed,
            &candidate.configuration,
            Some(&proposal),
            candidate.input_port_names.as_ref(),
            None,
            &mut |bytes| peak = peak.max(bytes),
        )
        .unwrap()
        .unwrap();
    assert!(
        peak <= factory
            .native_reprepare_factory_bound(
                seed,
                candidate.configuration.len(),
                Some(&proposal),
                None
            )
            .unwrap()
    );
    assert_eq!(
        rebound
            .auxiliary_input_names()
            .into_iter()
            .map(|name| (name.bus_key, name.name))
            .collect::<Vec<_>>(),
        [
            ("clap.audio-input.19".to_owned(), "附加探测".to_owned()),
            ("clap.audio-input.11".to_owned(), "压缩探测 🙂".to_owned()),
            ("clap.audio-input.7".to_owned(), "备用探测".to_owned()),
        ],
    );
    drop(worker);
    rebound.create(None).unwrap().enter_state(0).unwrap();
}

#[test]
#[ignore = "normal Product and owned CLAP surround sidechain rescan fixture"]
fn installed_clap_surround_rescan_keeps_native_owner_and_speaker_pcm() {
    let catalog = DiscoveredClapAudioProcessorSpecResolver::discover(
        native_path("MONDRIAN_CLAP_TEST_HELPER"),
        [native_path("MONDRIAN_CLAP_SIDECHAIN_TEST_PLUGIN")],
    )
    .unwrap();
    let render = AudioRenderContract {
        channel_layout: AudioChannelLayout::Surround51Side,
        ..test_render_contract()
    };
    let mut state = vec![51];
    state.extend_from_slice(&0.5_f32.to_le_bytes());
    let authored = catalog
        .create_instance("org.mondrian.fixture.sidechain", render, Some(state))
        .unwrap();
    let spec = configuration_spec(&catalog, &authored, render);
    let factory = IsolatedAudioProcessorFactory::prepare(spec).unwrap();
    let mut worker = factory.create(None).unwrap();
    let object = worker.native_audio_object_observation().unwrap().unwrap();
    assert_ne!(object.process_id().get(), std::process::id());
    worker.enter_state(0).unwrap();
    assert_surround_rescan_pcm(&mut *worker, render, 0, false);
    let cohort = worker.native_configuration_cohort().unwrap().unwrap();
    assert_eq!(
        cohort.request,
        mondrian_core::NativeAudioReprepareRequest::ClapRestart
    );
    let request = || NativeConfigurationControlRequest {
        expected_cohort: cohort,
        control_token: NonZeroU64::MIN,
        canonical_constant_values: &[],
        configuration_limit_bytes: 64 * 1024,
        control_buffer_grant_bytes: 64 * 1024,
    };
    let (proposal, candidate) = capture_clap_port_change(&mut *worker, &factory, render, request);
    let main = proposal.inputs().next().unwrap();
    assert!(main.is_main);
    assert_eq!(main.channel_layout, render.channel_layout);
    assert_eq!(
        proposal.auxiliary_inputs().map(|port| port.native_id).collect::<Vec<_>>(),
        [19, 11, 7],
    );
    assert_eq!(candidate.configuration[0], 52);
    let ticket = NativeConfigurationSeedTicket::from_candidate(&candidate);
    let NativeConfigurationSeedOutcome::Accepted(staged) = worker
        .stage_native_configuration_seed(NativeConfigurationSeedRequest {
            ticket,
            configuration: &candidate.configuration,
            seed_capacity_grant_bytes: 64 * 1024,
        })
        .unwrap()
    else {
        panic!("surround configuration seed was refused");
    };
    assert_eq!(
        worker.commit_native_configuration_seed(ticket).unwrap(),
        NativeConfigurationSeedOutcome::Accepted(staged),
    );
    assert_eq!(
        worker.native_audio_object_observation().unwrap(),
        Some(object)
    );
    worker.enter_state(4).unwrap();
    assert_surround_rescan_pcm(&mut *worker, render, 4, true);
    assert!(worker.preflight_reprepare().unwrap().is_none());
}

fn assert_surround_rescan_pcm(
    worker: &mut dyn AudioProcessor,
    render: AudioRenderContract,
    start: i64,
    extended: bool,
) {
    // Every speaker and frame has a distinct source value. The fixture's
    // native lane gain becomes this sequence in canonical speaker order.
    let main: Vec<f32> = (1..=24).map(|value| (start + value) as f32 / 32.0).collect();
    let routed_sample = if extended { 0.375 } else { 0.25 };
    let routed_input = [routed_sample; 8];
    let inputs = [
        AudioProcessorInputBus {
            bus_key: "clap.audio-input.19",
            channel_layout: AudioChannelLayout::Mono,
            frames: 4,
            interleaved: &[0.75; 4],
        },
        AudioProcessorInputBus {
            bus_key: "clap.audio-input.11",
            channel_layout: AudioChannelLayout::Stereo,
            frames: 4,
            interleaved: &routed_input,
        },
        AudioProcessorInputBus {
            bus_key: "clap.audio-input.7",
            channel_layout: AudioChannelLayout::Stereo,
            frames: 4,
            interleaved: &[-0.5; 8],
        },
    ];
    let mut audio = PortRescanAudio {
        layout: render.channel_layout,
        main: main.clone(),
        inputs: &inputs[usize::from(!extended)..],
    };
    let context = AudioProcessorProcessContext::new(
        AudioRenderRequest {
            transport_activity: None,
            start_sample: start,
            frames: 4,
        },
        AudioSampleRate::new(render.sample_rate).unwrap(),
        render.channel_layout,
        render.processing_mode,
        AudioKernelBackend::ScalarReference,
    );
    worker
        .process(
            context,
            &mut audio,
            AudioParameterEventBatch::new(start, 4, &[], &[], &[]),
        )
        .unwrap();
    let gains = [3.0, 6.0, 2.0, 4.0, 5.0, 1.0];
    let expected: Vec<_> = main
        .iter()
        .zip(gains.into_iter().cycle())
        .map(|(value, gain)| value * gain + routed_sample)
        .collect();
    assert_eq!(audio.main, expected);
}

struct PortRescanAudio<'a> {
    layout: AudioChannelLayout,
    main: Vec<f32>,
    inputs: &'a [AudioProcessorInputBus<'a>],
}

impl AudioProcessorAudioIo for PortRescanAudio<'_> {
    fn main_layout(&self) -> AudioChannelLayout {
        self.layout
    }
    fn frames(&self) -> usize {
        self.main.len() / self.layout.channel_count()
    }
    fn main_interleaved(&mut self) -> &mut [f32] {
        &mut self.main
    }
    fn auxiliary_input(&self, key: &str) -> Option<AudioProcessorInputBus<'_>> {
        self.inputs.iter().copied().find(|bus| bus.bus_key == key)
    }
    fn main_and_auxiliary_input(
        &mut self,
        key: &str,
    ) -> Option<AudioProcessorMainAndInputBuses<'_>> {
        let auxiliary = self.inputs.iter().copied().find(|bus| bus.bus_key == key)?;
        Some(AudioProcessorMainAndInputBuses {
            main_layout: self.layout,
            frames: self.frames(),
            main_interleaved: &mut self.main,
            auxiliary,
        })
    }
}

fn capture_clap_port_change<'a>(
    worker: &mut dyn AudioProcessor,
    factory: &IsolatedAudioProcessorFactory,
    render: AudioRenderContract,
    request: impl Fn() -> NativeConfigurationControlRequest<'a>,
) -> (NativeAudioPortProposal, NativeConfigurationCandidate) {
    let observed = worker.service_native_configuration(request()).unwrap();
    let NativeConfigurationControlOutcome::AudioPortsChanged(proposal) = observed else {
        panic!("CLAP inactive port observation was refused: {observed:?}");
    };
    let NativeAudioPortBufferOutcome::Staged(buffers) = worker
        .stage_native_audio_port_buffers(NativeAudioPortBufferRequest {
            proposal,
            max_block_frames: render.max_block_frames,
            buffer_grant_bytes: native_audio_port_buffer_reservation(
                &proposal,
                render.max_block_frames,
            )
            .unwrap(),
        })
        .unwrap()
    else {
        panic!("CLAP port buffers were refused");
    };
    let mut mapping = NativeAudioPortMappingRequest {
        basis: crate::NativeAudioPortMappingBasis::Pcm(buffers),
        channel_layout: render.channel_layout,
        parameter_lane_count: factory.spec.parameter_ids.len(),
        parameter_event_capacity: factory.spec.parameter_event_capacity,
        note_event_capacity: factory.spec.note_input_contract.limits.input_events,
        note_end_capacity: factory.spec.note_input_contract.limits.output_ends,
        auxiliary_output_channels: factory.spec.auxiliary_outputs.channel_count(),
        mapping_grant_bytes: 0,
    };
    mapping.mapping_grant_bytes = native_audio_port_mapping_reservation(mapping).unwrap();
    assert!(matches!(
        worker.stage_native_audio_port_mapping(mapping).unwrap(),
        NativeAudioPortMappingOutcome::Staged(_)
    ));
    let NativeConfigurationControlOutcome::ReadyForInstall(candidate) =
        worker.service_native_configuration(request()).unwrap()
    else {
        panic!("CLAP updated configuration could not be captured");
    };
    (proposal, candidate)
}

#[test]
#[ignore = "normal Product worker and upstream Steppe Script Player with an isolated script library"]
fn steppe_clap_script_reload_preserves_owner_and_updates_sidechain_pcm() {
    use crate::tests::steppe_reprepare::{write_steppe_script, STEPPE_PLUGIN_ID};
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    let script = PathBuf::from(
        std::env::var_os("MONDRIAN_STEPPE_SCRIPT").expect("explicit isolated Player script"),
    );
    let plugin = native_path("MONDRIAN_STEPPE_CLAP");
    let helper = native_path("MONDRIAN_CLAP_TEST_HELPER");
    for mode in [AudioProcessingMode::Realtime, AudioProcessingMode::Offline] {
        write_steppe_script(&script, false).unwrap();
        let render = AudioRenderContract { processing_mode: mode, ..test_render_contract() };
        let catalog =
            DiscoveredClapAudioProcessorSpecResolver::discover(helper.clone(), [plugin.clone()])
                .unwrap();
        let authored = catalog.create_instance(STEPPE_PLUGIN_ID, render, None).unwrap();
        let spec = configuration_spec(&catalog, &authored, render);
        assert!(spec.auxiliary_inputs.buses.is_empty());
        let factory = IsolatedAudioProcessorFactory::prepare(spec).unwrap();
        let mut worker = factory.create(None).unwrap();
        let owner = worker.native_audio_object_observation().unwrap().unwrap();
        assert_ne!(owner.process_id().get(), std::process::id());
        worker.enter_state(0).unwrap();
        let parameter_ids = &factory.spec.parameter_ids;
        assert!(
            !parameter_ids.is_empty(),
            "the script declares a native-owned Trim parameter"
        );
        assert_steppe_route_pcm(&mut *worker, mode, 0, false, parameter_ids);

        const STATE_LIMIT: usize = 64 * 1024;
        let native_constants = vec![None; parameter_ids.len()];
        let control_grant = STATE_LIMIT + std::mem::size_of_val(native_constants.as_slice());
        for (next, start) in [(true, 4), (false, 8)] {
            write_steppe_script(&script, next).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            let cohort = loop {
                if let Some(cohort) = worker.native_configuration_cohort().unwrap() {
                    break cohort;
                }
                assert!(
                    Instant::now() < deadline,
                    "the Player must request a restart"
                );
                std::thread::sleep(Duration::from_millis(15));
            };
            assert_eq!(
                cohort.request,
                mondrian_core::NativeAudioReprepareRequest::ClapRestart
            );
            let request = || NativeConfigurationControlRequest {
                expected_cohort: cohort,
                control_token: NonZeroU64::new(start as u64).unwrap(),
                canonical_constant_values: &native_constants,
                configuration_limit_bytes: STATE_LIMIT,
                control_buffer_grant_bytes: control_grant,
            };
            let (proposal, candidate) =
                capture_clap_port_change(&mut *worker, &factory, render, request);
            let main_input = proposal.inputs().next().expect("stable Main input");
            assert!(main_input.is_main);
            assert_eq!(main_input.native_id, 0);
            assert_eq!(main_input.channel_layout, AudioChannelLayout::Stereo);
            let sidechain: Vec<_> = proposal
                .auxiliary_inputs()
                .map(|port| (port.native_id, port.channel_layout))
                .collect();
            if next {
                assert_eq!(sidechain, [(1, AudioChannelLayout::Stereo)]);
            } else {
                assert!(sidechain.is_empty());
            }
            let ticket = NativeConfigurationSeedTicket::from_candidate(&candidate);
            let staged = worker
                .stage_native_configuration_seed(NativeConfigurationSeedRequest {
                    ticket,
                    configuration: &candidate.configuration,
                    seed_capacity_grant_bytes: candidate.configuration.len(),
                })
                .unwrap();
            assert!(
                matches!(staged, NativeConfigurationSeedOutcome::Accepted(_)),
                "{staged:?}"
            );
            assert_eq!(
                worker.commit_native_configuration_seed(ticket).unwrap(),
                staged
            );
            assert_eq!(
                worker.native_audio_object_observation().unwrap(),
                Some(owner)
            );
            worker.enter_state(start).unwrap();
            assert_steppe_route_pcm(&mut *worker, mode, start, next, parameter_ids);
            assert!(worker.preflight_reprepare().unwrap().is_none());
        }
    }
}

fn assert_steppe_route_pcm(
    worker: &mut dyn AudioProcessor,
    mode: AudioProcessingMode,
    start: i64,
    with_sidechain: bool,
    parameter_ids: &[mondrian_core::ParameterId],
) {
    let ranges = vec![0..0; parameter_ids.len()];
    let main = [0.5, -0.25].repeat(4);
    let key = [0.125, -0.25].repeat(4);
    let input = [AudioProcessorInputBus {
        bus_key: "clap.audio-input.1",
        channel_layout: AudioChannelLayout::Stereo,
        frames: 4,
        interleaved: &key,
    }];
    let mut io = PortRescanAudio {
        layout: AudioChannelLayout::Stereo,
        main,
        inputs: if with_sidechain { &input } else { &[] },
    };
    worker
        .process(
            configuration_context(start, mode),
            &mut io,
            AudioParameterEventBatch::new(start, 4, parameter_ids, &ranges, &[]),
        )
        .unwrap();
    let frame = if with_sidechain {
        [0.375, -0.375]
    } else {
        [0.25, -0.125]
    };
    assert_eq!(io.main, frame.repeat(4));
}

#[test]
#[ignore = "normal Product and owned CLAP mode43; software PCM and live names on the same hosted object"]
fn installed_clap_active_port_names_update_without_restarting_dsp() {
    for (mode, expected, input_names, initial_outputs) in [
        (
            43,
            2.625,
            &[
                ("clap.audio-input.11", "侧链更新 🔊"),
                ("clap.audio-input.7", "备用探测"),
            ][..],
            ["Main", "分轨"],
        ),
        (44, 1.0, &[][..], ["Main", "分轨"]),
        (45, 1.0, &[][..], ["静态主输出", "静态分轨"]),
    ] {
        assert_live_clap_port_names(mode, expected, input_names, initial_outputs);
    }
}

fn assert_live_clap_port_names(
    mode: u8,
    expected: f32,
    input_names: &[(&str, &str)],
    initial_outputs: [&str; 2],
) {
    let catalog = DiscoveredClapAudioProcessorSpecResolver::discover(
        native_path("MONDRIAN_CLAP_TEST_HELPER"),
        [native_path("MONDRIAN_CLAP_SIDECHAIN_TEST_PLUGIN")],
    )
    .unwrap();
    let render = test_render_contract();
    let mut state = vec![mode];
    state.extend_from_slice(&0.5_f32.to_le_bytes());
    let authored = catalog
        .create_instance("org.mondrian.fixture.sidechain", render, Some(state))
        .unwrap();
    let spec = configuration_spec(&catalog, &authored, render);
    let keys = auxiliary_keys(&spec);
    let factory = IsolatedAudioProcessorFactory::prepare(spec).unwrap();
    let cold = factory.auxiliary_input_names();
    let cold_main = if mode == 43 { "主输入" } else { "Main" };
    assert_eq!(factory.main_input_name().as_deref(), Some(cold_main));
    assert_eq!(cold.len(), input_names.len());
    if let Some(first) = cold.first() {
        assert_eq!(first.name, "压缩探测 🙂");
    }
    let mut processor = factory.create(None).unwrap();
    processor.enter_state(0).unwrap();
    let object = processor
        .poll_native_observations(crate::NativeAudioObservationConsumption::Preserve)
        .unwrap()
        .object
        .unwrap();
    let binding = crate::NativeAudioObjectBindRequest {
        binding: mondrian_core::AudioProcessorBindingId::new(),
        expected_object: object,
    };
    assert!(matches!(
        processor.bind_native_audio_object(binding).unwrap(),
        crate::NativeAudioObjectBindOutcome::Bound(_)
    ));
    let initial = processor
        .query_native_port_names(binding, 0)
        .unwrap()
        .expect("initial names of the exact activated child");
    assert_eq!(initial.auxiliary_inputs, cold);
    assert_eq!(initial.main_input.as_deref(), Some(cold_main));
    assert_eq!(initial.main_output.as_deref(), Some(initial_outputs[0]));
    assert_eq!(initial.auxiliary_outputs.len(), 1);
    assert_eq!(initial.auxiliary_outputs[0].bus_key, "clap.audio-output.11");
    assert_eq!(initial.auxiliary_outputs[0].name, initial_outputs[1]);
    assert_eq!(
        processor.query_native_port_names(binding, initial.revision.get()).unwrap(),
        None
    );
    struct Io {
        inputs: NativeSidechainAudioIo,
        output: [f32; 8],
    }
    impl AudioProcessorAudioIo for Io {
        fn main_layout(&self) -> AudioChannelLayout {
            self.inputs.main_layout()
        }
        fn frames(&self) -> usize {
            self.inputs.frames()
        }
        fn main_interleaved(&mut self) -> &mut [f32] {
            self.inputs.main_interleaved()
        }
        fn auxiliary_input(&self, key: &str) -> Option<AudioProcessorInputBus<'_>> {
            self.inputs.auxiliary_input(key)
        }
        fn main_and_auxiliary_input(
            &mut self,
            key: &str,
        ) -> Option<AudioProcessorMainAndInputBuses<'_>> {
            self.inputs.main_and_auxiliary_input(key)
        }
        fn auxiliary_output(&mut self, key: &str) -> Option<crate::AudioProcessorOutputBus<'_>> {
            (key == "clap.audio-output.11").then_some(crate::AudioProcessorOutputBus {
                bus_key: "clap.audio-output.11",
                channel_layout: AudioChannelLayout::Stereo,
                frames: self.output.len() / 2,
                interleaved: &mut self.output,
            })
        }
    }
    let block = render.max_block_frames;
    let render_pcm = |processor: &mut dyn AudioProcessor, start| {
        let mut audio = Io {
            inputs: configuration_audio(&keys),
            output: [f32::NAN; 8],
        };
        processor
            .process(
                configuration_context(start, render.processing_mode),
                &mut audio,
                AudioParameterEventBatch::new(start, block, &[], &[], &[]),
            )
            .unwrap();
        for (offset, frame) in audio.inputs.main.chunks_exact(2).enumerate() {
            let value = if start + (offset as i64) < 3 {
                0.0
            } else {
                expected
            };
            assert_eq!(
                frame,
                [value, -value * 0.5],
                "Main PCM under active name rescan"
            );
        }
        assert_eq!(
            audio.output.as_slice(),
            audio.inputs.main.as_slice(),
            "separate auxiliary output PCM"
        );
    };
    render_pcm(&mut *processor, 0);
    let wrong = crate::NativeAudioObjectBindRequest {
        binding: mondrian_core::AudioProcessorBindingId::new(),
        ..binding
    };
    assert_eq!(processor.query_native_port_names(wrong, 0).unwrap(), None);
    let update = processor.query_native_port_names(binding, initial.revision.get()).unwrap();
    if mode == 45 {
        assert!(update.is_none());
        assert_eq!(
            processor.query_native_port_names(binding, 0).unwrap(),
            Some(initial)
        );
    } else {
        let update = update.expect("active names update from this exact child");
        let main = if mode == 43 {
            "主输入更新 🎙"
        } else {
            cold_main
        };
        assert_eq!(update.main_input.as_deref(), Some(main));
        assert_eq!(
            update
                .auxiliary_inputs
                .iter()
                .map(|name| (name.bus_key.as_str(), name.name.as_str()))
                .collect::<Vec<_>>(),
            input_names,
        );
        assert_eq!(update.main_output.as_deref(), Some("主输出更新 🔊"));
        assert_eq!(
            update
                .auxiliary_outputs
                .iter()
                .map(|name| (name.bus_key.as_str(), name.name.as_str()))
                .collect::<Vec<_>>(),
            [("clap.audio-output.11", "分轨更新 🎚")],
        );
        assert_eq!(
            processor.query_native_port_names(binding, update.revision.get()).unwrap(),
            None
        );
    }
    render_pcm(&mut *processor, block as i64);
    assert!(processor.preflight_reprepare().unwrap().is_none());
    assert_eq!(
        processor
            .poll_native_observations(crate::NativeAudioObservationConsumption::Preserve)
            .unwrap()
            .object,
        Some(object)
    );
}

#[test]
#[ignore = "fresh production helper + owned CLAP state8; same-bit capture callback must remain pending"]
fn installed_clap_configuration_capture_preserves_new_same_bit_request_cohort() {
    let catalog = DiscoveredClapAudioProcessorSpecResolver::discover(
        native_path("MONDRIAN_CLAP_TEST_HELPER"),
        [native_path("MONDRIAN_CLAP_SIDECHAIN_TEST_PLUGIN")],
    )
    .expect("CLAP cohort catalog");
    let render = test_render_contract();
    let authored = catalog
        .create_instance(
            "org.mondrian.fixture.sidechain",
            render,
            Some(clap_configuration(8, false)),
        )
        .expect("capture-callback fixture");
    let (mut processor, keys, cohort) = trigger_clap_configuration(&catalog, &authored, render);
    let outcome = processor
        .service_native_configuration(NativeConfigurationControlRequest {
            expected_cohort: cohort,
            control_token: NonZeroU64::new(23).expect("token"),
            canonical_constant_values: &[],
            configuration_limit_bytes: 64 * 1024,
            control_buffer_grant_bytes: 128 * 1024,
        })
        .expect("capture callback is recoverable");
    let NativeConfigurationControlOutcome::StillPending(Some(newer)) = outcome else {
        panic!("new same-bit callback must prevent retirement: {outcome:?}");
    };
    assert_eq!(newer.request, cohort.request);
    assert_eq!(newer.serial, cohort.serial + 1);
    assert_eq!(
        processor.native_configuration_cohort().expect("no lost callback"),
        Some(newer)
    );
    assert_blocked_retained(&mut *processor, &keys, 12, render.processing_mode);
}

#[test]
#[ignore = "fresh production helper + owned CLAP state9; ignored stream overflow must be independently rejected"]
fn installed_clap_configuration_capture_refuses_ignored_writer_overflow_without_child_fault() {
    let catalog = DiscoveredClapAudioProcessorSpecResolver::discover(
        native_path("MONDRIAN_CLAP_TEST_HELPER"),
        [native_path("MONDRIAN_CLAP_SIDECHAIN_TEST_PLUGIN")],
    )
    .expect("CLAP bounded state catalog");
    let render = test_render_contract();
    let authored = catalog
        .create_instance(
            "org.mondrian.fixture.sidechain",
            render,
            Some(clap_configuration(9, false)),
        )
        .expect("ignored-overflow fixture");
    let (mut processor, keys, cohort) = trigger_clap_configuration(&catalog, &authored, render);
    let outcome = processor
        .service_native_configuration(NativeConfigurationControlRequest {
            expected_cohort: cohort,
            control_token: NonZeroU64::new(29).expect("token"),
            canonical_constant_values: &[],
            configuration_limit_bytes: 64 * 1024,
            control_buffer_grant_bytes: 128 * 1024,
        })
        .expect("bounded state refusal is recoverable");
    assert_eq!(
        outcome,
        NativeConfigurationControlOutcome::CapabilityRefused(
            NativeConfigurationRefusal::ConfigurationTooLarge
        )
    );
    assert_eq!(
        processor.native_configuration_cohort().expect("retained owner remains live"),
        Some(cohort)
    );
    assert_blocked_retained(&mut *processor, &keys, 12, render.processing_mode);
}

fn native_path(name: &str) -> PathBuf {
    std::env::var_os(name)
        .map(PathBuf::from)
        .expect("current product/native fixture artifact")
}
fn clap_configuration(mode: u8, restarted: bool) -> Vec<u8> {
    let mut state = vec![mode];
    state.extend_from_slice(&0.5_f32.to_le_bytes());
    state.push(u8::from(restarted));
    state
}

fn clap_project_configuration_after_restart() -> Vec<u8> {
    let mut state = clap_configuration(7, true);
    state.push(b'P');
    state
}
fn configuration_spec(
    resolver: &impl IsolatedAudioProcessorSpecResolver,
    authored: &mondrian_timeline::audio::AudioProcessorInstance,
    render: AudioRenderContract,
) -> IsolatedAudioProcessorWorkerSpec {
    resolver
        .resolve(AudioProcessorPrepareRequest::new(
            AudioProcessorOccurrence {
                instance_id: authored.id,
                owner: AudioProcessorOccurrenceOwner::Output(ProgramOutputId::new()),
                insertion: AudioProcessorInsertionPoint::PreFader,
            },
            &authored.definition,
            &authored.parameters,
            authored.opaque_state.as_ref().map(AsRef::as_ref),
            render,
        ))
        .expect("actual configuration spec")
}
fn auxiliary_keys(spec: &IsolatedAudioProcessorWorkerSpec) -> Vec<String> {
    spec.auxiliary_inputs.buses.iter().map(|bus| bus.bus_key.clone()).collect()
}
fn configuration_audio(keys: &[String]) -> NativeSidechainAudioIo {
    NativeSidechainAudioIo {
        main: [1.0, -0.5].repeat(4),
        inputs: keys
            .iter()
            .zip([0.25, 0.5])
            .map(|(key, value)| (key.clone(), [value, -value * 0.5].repeat(4)))
            .collect(),
    }
}
fn configuration_context(
    start_sample: i64,
    mode: AudioProcessingMode,
) -> AudioProcessorProcessContext<'static> {
    AudioProcessorProcessContext::new(
        AudioRenderRequest { transport_activity: None, start_sample, frames: 4 },
        AudioSampleRate::new(48_000).expect("sample rate"),
        AudioChannelLayout::Stereo,
        mode,
        AudioKernelBackend::ScalarReference,
    )
}
fn assert_constant_delay(pcm: &[f32], processed: usize, delay: usize) {
    for (offset, frame) in pcm.chunks_exact(2).enumerate() {
        let expected = if processed + offset < delay {
            0.0
        } else {
            2.625
        };
        assert_eq!(
            frame,
            [expected, -expected * 0.5],
            "independent delay {delay}, actual input-frame {}",
            processed + offset
        );
    }
}

fn assert_configuration_audio_unchanged(
    audio: &NativeSidechainAudioIo,
    main: &[f32],
    inputs: &[(String, Vec<f32>)],
) {
    let bits = |samples: &[f32]| samples.iter().map(|sample| sample.to_bits()).collect::<Vec<_>>();
    assert_eq!(bits(&audio.main), bits(main));
    assert_eq!(audio.inputs.len(), inputs.len());
    for ((key, actual), (expected_key, expected)) in audio.inputs.iter().zip(inputs) {
        assert_eq!(key, expected_key);
        assert_eq!(bits(actual), bits(expected));
    }
}

fn trigger_vst3_configuration(
    processor: &mut dyn AudioProcessor,
    keys: &[String],
    ids: &[ParameterId],
    mode: AudioProcessingMode,
    explicit_value: Option<f64>,
) -> NativeRequestCohort {
    trigger_vst3_configuration_flags(processor, keys, ids, mode, explicit_value, 8)
}

fn trigger_vst3_configuration_flags(
    processor: &mut dyn AudioProcessor,
    keys: &[String],
    ids: &[ParameterId],
    mode: AudioProcessingMode,
    explicit_value: Option<f64>,
    flags: u32,
) -> NativeRequestCohort {
    let events = explicit_value.map(|value| AudioParameterEvent { sample_offset: 0, value });
    let events = events.as_slice();
    let restart = mondrian_core::NativeAudioReprepareRequest::Vst3Restart { flags };
    processor.enter_state(0).expect("old epoch");
    for start in [0, 4] {
        let mut audio = configuration_audio(keys);
        let original_main = audio.main.clone();
        let original_inputs = audio.inputs.clone();
        let result = processor.process(
            configuration_context(start, mode),
            &mut audio,
            AudioParameterEventBatch::new(
                start,
                4,
                ids,
                std::slice::from_ref(&(0..events.len())),
                events,
            ),
        );
        if start == 0 {
            result.expect("first admitted component DSP must complete");
            assert_constant_delay(&audio.main, 0, 3);
        } else {
            match result {
                Ok(()) => assert_constant_delay(&audio.main, start as usize, 3),
                Err(error) => {
                    assert!(
                        matches!(error, AudioProcessorHostError::ReprepareRequired(observed) if observed.request() == restart)
                    );
                    assert_configuration_audio_unchanged(&audio, &original_main, &original_inputs);
                }
            }
        }
    }
    // Main may consume the first scalar sync before or after the first DSP
    // changes profile 5 to 6. If the second block is admitted, its sync follows
    // that DSP; otherwise the restart is already observed. This control query
    // services the sync without submitting another block.
    let cohort = processor
        .native_configuration_cohort()
        .expect("live control query")
        .expect("actual component-requested cohort within the two-block bound");
    assert!(cohort.serial > 0);
    assert_eq!(cohort.request, restart);
    assert_eq!(
        processor.preflight_reprepare().expect("pending preflight"),
        Some(crate::NativeObservedRequest::Cohort(cohort))
    );
    let mut audio = configuration_audio(keys);
    let original_main = audio.main.clone();
    let original_inputs = audio.inputs.clone();
    assert_eq!(
        processor.process(
            configuration_context(8, mode),
            &mut audio,
            AudioParameterEventBatch::new(
                8,
                4,
                ids,
                std::slice::from_ref(&(0..events.len())),
                events,
            ),
        ),
        Err(AudioProcessorHostError::ReprepareRequired(
            crate::NativeObservedRequest::Cohort(cohort)
        ))
    );
    assert_configuration_audio_unchanged(&audio, &original_main, &original_inputs);
    assert_eq!(
        processor.native_configuration_cohort().expect("same pending cohort"),
        Some(cohort)
    );
    cohort
}
fn assert_candidate(
    candidate: &NativeConfigurationCandidate,
    cohort: NativeRequestCohort,
    token: NonZeroU64,
    format: NativeConfigurationFormat,
) {
    assert_eq!(candidate.serviced_cohort, cohort);
    assert_eq!(candidate.control_token, token);
    assert_eq!(candidate.format, format);
    assert_eq!(candidate.observed_contract.algorithmic_latency_frames(), 7);
    assert_eq!(
        candidate.observed_contract.tail(),
        AudioProcessorTail::Finite(7)
    );
    assert_eq!(
        candidate.parent_configuration_capacity_bytes,
        candidate.configuration.capacity()
    );
    assert!(candidate.configuration.len() <= candidate.buffers.configuration_capacity_bytes);
    assert!(candidate.buffers.peak_bytes().expect("checked byte buffers") <= 1024 * 1024);
}
fn assert_blocked_retained(
    processor: &mut dyn AudioProcessor,
    keys: &[String],
    start: i64,
    mode: AudioProcessingMode,
) {
    assert!(
        matches!(
            processor.enter_state(start),
            Err(crate::AudioProcessorHostError::ReprepareRequired(_))
        ),
        "old seed cannot enter after control changed activation"
    );
    let mut audio = configuration_audio(keys);
    let original = audio.main.clone();
    assert!(matches!(
        processor.process(
            configuration_context(start, mode),
            &mut audio,
            AudioParameterEventBatch::new(start, 4, &[], &[], &[])
        ),
        Err(crate::AudioProcessorHostError::ReprepareRequired(_))
    ));
    assert_eq!(
        audio.main, original,
        "blocked old-contract PCM is never copied/published"
    );
    assert!(processor.preflight_reprepare().expect("retained live child").is_some());
}
fn trigger_clap_configuration(
    catalog: &DiscoveredClapAudioProcessorSpecResolver,
    authored: &mondrian_timeline::audio::AudioProcessorInstance,
    render: AudioRenderContract,
) -> (Box<dyn AudioProcessor>, Vec<String>, NativeRequestCohort) {
    assert!(authored.parameters.is_empty());
    let spec = configuration_spec(catalog, authored, render);
    let keys = auxiliary_keys(&spec);
    let mut processor = IsolatedAudioProcessorFactory::prepare(spec)
        .expect("CLAP profile factory")
        .create(None)
        .expect("retained CLAP child");
    processor.enter_state(0).expect("old epoch");
    for start in [0, 4, 8] {
        let mut audio = configuration_audio(&keys);
        processor
            .process(
                configuration_context(start, render.processing_mode),
                &mut audio,
                AudioParameterEventBatch::new(start, 4, &[], &[], &[]),
            )
            .expect("old trigger window completes");
        assert_constant_delay(&audio.main, start as usize, 3);
    }
    let cohort = processor
        .native_configuration_cohort()
        .expect("native cohort query")
        .expect("actual CLAP callback cohort");
    assert_eq!(
        cohort.request,
        mondrian_core::NativeAudioReprepareRequest::ClapRestart
    );
    (processor, keys, cohort)
}
fn assert_fresh_candidate(
    resolver: &impl IsolatedAudioProcessorSpecResolver,
    authored: &mondrian_timeline::audio::AudioProcessorInstance,
    render: AudioRenderContract,
    observed: AudioProcessorExecutionContract,
) {
    let spec = configuration_spec(resolver, authored, render);
    assert_eq!(spec.plugin_execution_contract, observed);
    let keys = auxiliary_keys(&spec);
    let ids: Vec<_> = authored.parameters.keys().cloned().collect();
    let mut processor = IsolatedAudioProcessorFactory::prepare(spec)
        .expect("fresh observed factory")
        .create(None)
        .expect("fresh seed child");
    processor.enter_state(100).expect("fresh state entry");
    for (processed, start) in [100, 104, 108].into_iter().enumerate() {
        let mut audio = configuration_audio(&keys);
        let values = [AudioParameterEvent { sample_offset: 0, value: 0.5 }];
        let parameter_range = 0..1;
        let ranges = if ids.is_empty() {
            &[][..]
        } else {
            std::slice::from_ref(&parameter_range)
        };
        let events = if ids.is_empty() { &[][..] } else { &values[..] };
        processor
            .process(
                configuration_context(start, render.processing_mode),
                &mut audio,
                AudioParameterEventBatch::new(start, 4, &ids, ranges, events),
            )
            .expect("real independently restored seed PCM");
        assert_constant_delay(&audio.main, processed * 4, 7);
    }
    assert_eq!(
        processor.preflight_reprepare().expect("stable final profile"),
        None,
        "seed must not oscillate to an old profile"
    );
}

#[test]
#[ignore = "fresh product helper + existing owned VST3 constant-profile fixture; same-child seed then two fresh Enter PCM oracles"]
fn installed_vst3_configuration_seed_commit_preserves_new_profile_on_fresh_enter() {
    let catalog = DiscoveredVst3AudioProcessorSpecResolver::discover(
        native_path("MONDRIAN_VST3_TEST_HELPER"),
        [native_path("MONDRIAN_VST3_SIDECHAIN_TEST_PLUGIN")],
    )
    .expect("actual constant-profile catalog");
    let class = &catalog.descriptors()[0].class_id;
    for mode in [AudioProcessingMode::Realtime, AudioProcessingMode::Offline] {
        let render = AudioRenderContract { processing_mode: mode, ..test_render_contract() };
        let authored = catalog
            .create_instance(class, render, Some(vst3_sidechain_snapshot(0.5, 5)))
            .expect("independent old seed");
        let ids: Vec<_> = authored.parameters.keys().cloned().collect();
        let spec = configuration_spec(&catalog, &authored, render);
        let keys = auxiliary_keys(&spec);
        let factory = IsolatedAudioProcessorFactory::prepare(spec).expect("factory");
        let mut processor = factory.create(None).expect("same persistent child");
        let cohort = trigger_vst3_configuration(&mut *processor, &keys, &ids, mode, Some(0.5));
        let before_service = processor
            .native_audio_object_observation()
            .expect("actual retained object before configuration service")
            .expect("VST3 object capability while the old cohort is held");
        let result = processor
            .service_native_configuration(NativeConfigurationControlRequest {
                expected_cohort: cohort,
                control_token: NonZeroU64::new(71).expect("token"),
                canonical_constant_values: &[Some(0.5)],
                configuration_limit_bytes: 128 * 1024,
                control_buffer_grant_bytes: 1024 * 1024,
            })
            .expect("real retained activation/state control");
        let NativeConfigurationControlOutcome::ReadyForInstall(candidate) = result else {
            panic!("actual candidate: {result:?}");
        };
        assert_eq!(
            processor
                .native_audio_object_observation()
                .expect("actual retained object after configuration service"),
            Some(before_service),
            "configuration service must retain the exact child and component incarnation"
        );
        assert_candidate(
            &candidate,
            cohort,
            NonZeroU64::new(71).expect("token"),
            NativeConfigurationFormat::Vst3ComponentAndController,
        );
        // The same original admitted Factory consumes the real component +
        // controller envelope, without creating/probing a replacement worker.
        let ticket = NativeConfigurationSeedTicket::from_candidate(&candidate);
        let old_contract = factory.execution_contract();
        let old_payload = factory.spec.preparation_payload.clone();
        let bound = factory
            .native_reprepare_factory_bound(ticket, candidate.configuration.len(), None, None)
            .expect("real flags8 candidate has a finite Factory bound");
        let mut peak = 0;
        let next = factory
            .with_native_reprepare_configuration(
                ticket,
                &candidate.configuration,
                None,
                None,
                None,
                &mut |n| peak = peak.max(n),
            )
            .expect("actual VST3 execution-only Factory rebind")
            .expect("flags8 component/controller format is supported");
        assert_eq!(next.execution_contract().algorithmic_latency_frames(), 7);
        assert_eq!(
            next.execution_contract().tail(),
            AudioProcessorTail::Finite(7)
        );
        assert_eq!(
            next.execution_contract().session_scratch_bytes(),
            old_contract.session_scratch_bytes()
        );
        assert_eq!(
            next.execution_contract().requires_state_entry(),
            old_contract.requires_state_entry()
        );
        assert_eq!(
            next.execution_contract().realtime_capable(),
            old_contract.realtime_capable()
        );
        assert_eq!(
            next.execution_contract().offline_capable(),
            old_contract.offline_capable()
        );
        assert!(peak > 0 && peak <= bound);
        assert_eq!(factory.execution_contract(), old_contract);
        assert_eq!(factory.spec.preparation_payload, old_payload);
        drop(next);
        qualify_same_child_seed(&mut *processor, candidate, &keys, &ids, mode);
    }
}

/// Adapter-only successor to an actual configuration seed. The request uses a
/// real closed peer source; it does not establish canonical Runtime, Source,
/// author history, PDC or editor permission.
#[test]
#[ignore = "current Windows product + owned VST3 mode5/6; actual seed then closed-peer state entry"]
fn installed_vst3_configuration_seed_commit_allows_new_contract_state_entry() {
    use crate::{
        NativeAudioAuthorDeliveryState, NativeAudioAuthorStateEntryOutcome,
        NativeAudioAuthorStateEntryRequest, NativeAudioAuthorStateEntrySource,
        NativeAudioObjectBindOutcome, NativeAudioObjectBindRequest,
        NativeAudioObservationConsumption,
    };
    use sha2::{Digest, Sha256};

    let catalog = DiscoveredVst3AudioProcessorSpecResolver::discover(
        native_path("MONDRIAN_VST3_TEST_HELPER"),
        [native_path("MONDRIAN_VST3_SIDECHAIN_TEST_PLUGIN")],
    )
    .expect("actual constant-profile catalog");
    let class = &catalog.descriptors()[0].class_id;
    for mode in [AudioProcessingMode::Realtime, AudioProcessingMode::Offline] {
        let render = AudioRenderContract { processing_mode: mode, ..test_render_contract() };
        let authored = catalog
            .create_instance(class, render, Some(vst3_sidechain_snapshot(0.5, 5)))
            .expect("independent old configuration");
        let ids: Vec<_> = authored.parameters.keys().cloned().collect();
        let spec = configuration_spec(&catalog, &authored, render);
        let old_contract = spec.plugin_execution_contract;
        assert_eq!(old_contract.algorithmic_latency_frames(), 3);
        assert_eq!(old_contract.tail(), AudioProcessorTail::Finite(3));
        assert!(
            spec.native_lane.is_some(),
            "real scoped lane admits state-entry storage"
        );
        let keys = auxiliary_keys(&spec);
        let mut processor = IsolatedAudioProcessorFactory::prepare(spec)
            .expect("actual profile factory")
            .create(None)
            .expect("same persistent native child");
        let cohort = trigger_vst3_configuration(&mut *processor, &keys, &ids, mode, Some(0.5));
        let token = NonZeroU64::new(79).expect("control token");
        let outcome = processor
            .service_native_configuration(NativeConfigurationControlRequest {
                expected_cohort: cohort,
                control_token: token,
                canonical_constant_values: &[Some(0.5)],
                configuration_limit_bytes: 128 * 1024,
                control_buffer_grant_bytes: 1024 * 1024,
            })
            .expect("actual retained activation and state capture");
        let NativeConfigurationControlOutcome::ReadyForInstall(candidate) = outcome else {
            panic!("actual new-profile candidate required: {outcome:?}");
        };
        assert_candidate(
            &candidate,
            cohort,
            token,
            NativeConfigurationFormat::Vst3ComponentAndController,
        );
        assert_ne!(candidate.observed_contract, old_contract);
        // Keep all existing refusal/commit checks and both real fresh-Enter PCM
        // controls. Return the same owned configuration without another clone.
        let candidate = qualify_same_child_seed(&mut *processor, candidate, &keys, &ids, mode);
        let object = processor
            .native_audio_object_observation()
            .expect("actual post-seed object observation")
            .expect("supported native object");
        let binding = NativeAudioObjectBindRequest {
            binding: mondrian_core::AudioProcessorBindingId::new(),
            expected_object: object,
        };
        let NativeAudioObjectBindOutcome::Bound(bound) =
            processor.bind_native_audio_object(binding).expect("same actual object binding")
        else {
            panic!("current native object must acknowledge binding");
        };
        assert_eq!((bound.binding(), bound.object()), (binding.binding, object));
        let observed = processor
            .poll_native_observations(NativeAudioObservationConsumption::Preserve)
            .expect("actual source before destructive preparation");
        assert_eq!(observed.object, Some(object));
        assert!(observed.editor_cleanup.is_none());
        assert!(observed.pending_reprepare.is_none());
        let author = observed.author.expect("actual VST3 author source");
        assert!(
            author.source.closed_empty(),
            "no fabricated closed boundary"
        );
        assert_eq!(author.delivery, NativeAudioAuthorDeliveryState::Preserved);
        let source =
            NativeAudioAuthorStateEntrySource::CanonicalPeer { revision: author.source.revision() };
        let prepared =
            processor.prepare_native_author_state_entry(NativeAudioAuthorStateEntryRequest {
                binding,
                source,
                format: candidate.format,
                configuration: &candidate.configuration,
            });
        let after = if matches!(
            &prepared,
            Ok(NativeAudioAuthorStateEntryOutcome::Prepared(_))
        ) {
            processor.native_audio_object_observation()
        } else {
            Ok(None)
        };
        // Run the original supervisor Drop before the target assertion, including
        // the old parent's post-receipt error. Outer Lab still checks teardown.
        drop(processor);
        let receipt = match &prepared {
            Ok(NativeAudioAuthorStateEntryOutcome::Prepared(receipt)) => *receipt,
            Err(AudioProcessorHostError::InvalidContract(detail))
                if detail == "restored native plugin contract changed" =>
            {
                panic!("NATIVE_SEED_PARENT_CONTRACT state-entry must accept committed contract: {prepared:?}");
            }
            _ => panic!("state-entry prerequisite failed after committed seed: {prepared:?}"),
        };
        assert_eq!(receipt.contract(), candidate.observed_contract);
        assert_eq!(receipt.source_binding(), binding);
        assert_eq!(receipt.source(), source);
        assert_eq!(receipt.configuration_bytes(), candidate.configuration.len());
        assert_eq!(
            receipt.configuration_sha256(),
            <[u8; 32]>::from(Sha256::digest(&candidate.configuration))
        );
        assert_eq!(
            after.expect("actual fresh object observation"),
            Some(receipt.object())
        );
        assert_eq!(receipt.object().process_id(), object.process_id());
        assert!(receipt.object().object_serial() > object.object_serial());
    }
}

#[test]
#[ignore = "fresh product helper + existing owned CLAP constant-profile fixture; blocked seed stage then two fresh reset PCM oracles"]
fn installed_clap_configuration_seed_commit_preserves_new_profile_on_fresh_enter() {
    let catalog = DiscoveredClapAudioProcessorSpecResolver::discover(
        native_path("MONDRIAN_CLAP_TEST_HELPER"),
        [native_path("MONDRIAN_CLAP_SIDECHAIN_TEST_PLUGIN")],
    )
    .expect("actual constant-profile catalog");
    for mode in [AudioProcessingMode::Realtime, AudioProcessingMode::Offline] {
        let render = AudioRenderContract { processing_mode: mode, ..test_render_contract() };
        let authored = catalog
            .create_instance(
                "org.mondrian.fixture.sidechain",
                render,
                Some(clap_configuration(7, false)),
            )
            .expect("old independent state");
        let (mut processor, keys, cohort) = trigger_clap_configuration(&catalog, &authored, render);
        let result = processor
            .service_native_configuration(NativeConfigurationControlRequest {
                expected_cohort: cohort,
                control_token: NonZeroU64::new(73).expect("token"),
                canonical_constant_values: &[],
                configuration_limit_bytes: 64 * 1024,
                control_buffer_grant_bytes: 128 * 1024,
            })
            .expect("legal actual retained activation/state control");
        let NativeConfigurationControlOutcome::ReadyForInstall(candidate) = result else {
            panic!("actual candidate: {result:?}");
        };
        assert_eq!(
            candidate.configuration,
            clap_project_configuration_after_restart()
        );
        assert_candidate(
            &candidate,
            cohort,
            NonZeroU64::new(73).expect("token"),
            NativeConfigurationFormat::ClapState,
        );
        qualify_same_child_seed(&mut *processor, candidate, &keys, &[], mode);
    }
}

fn qualify_same_child_seed(
    processor: &mut dyn AudioProcessor,
    candidate: NativeConfigurationCandidate,
    keys: &[String],
    ids: &[ParameterId],
    mode: AudioProcessingMode,
) -> NativeConfigurationCandidate {
    use crate::{
        NativeAudioObjectBindOutcome, NativeAudioObjectBindRefusal, NativeAudioObjectBindRequest,
    };

    let mut vst3_binding =
        if candidate.format == NativeConfigurationFormat::Vst3ComponentAndController {
            let object = processor
                .native_audio_object_observation()
                .expect("actual post-service VST3 object")
                .expect("VST3 object capability while the candidate is held");
            assert_ne!(object.process_id().get(), std::process::id());
            Some(NativeAudioObjectBindRequest {
                binding: mondrian_core::AudioProcessorBindingId::new(),
                expected_object: object,
            })
        } else {
            None
        };
    let ticket = NativeConfigurationSeedTicket::from_candidate(&candidate);
    let old = candidate.serviced_cohort.request;
    assert_eq!(
        processor
            .commit_native_configuration_seed(ticket)
            .expect("no stage is safe refusal"),
        NativeConfigurationSeedOutcome::Refused(NativeConfigurationSeedRefusal::SeedNotStaged)
    );
    assert_eq!(
        processor
            .stage_native_configuration_seed(NativeConfigurationSeedRequest {
                ticket,
                configuration: &candidate.configuration,
                seed_capacity_grant_bytes: candidate.configuration.len().saturating_sub(1),
            })
            .expect("resource refusal preserves framed connection"),
        NativeConfigurationSeedOutcome::Refused(
            NativeConfigurationSeedRefusal::BufferGrantExceeded
        )
    );
    assert_blocked_retained(processor, keys, 100, mode);
    let mut stale = ticket;
    stale.control_token =
        NonZeroU64::new(ticket.control_token.get() + 1).expect("different service");
    assert_eq!(
        processor
            .stage_native_configuration_seed(NativeConfigurationSeedRequest {
                ticket: stale,
                configuration: &candidate.configuration,
                seed_capacity_grant_bytes: 128 * 1024,
            })
            .expect("stale same-child identity is typed refusal"),
        NativeConfigurationSeedOutcome::Refused(NativeConfigurationSeedRefusal::StaleTicket)
    );
    assert_eq!(
        processor.preflight_reprepare().expect("still retained"),
        Some(crate::NativeObservedRequest::RequestOnly(old))
    );
    let result = processor
        .stage_native_configuration_seed(NativeConfigurationSeedRequest {
            ticket,
            configuration: &candidate.configuration,
            seed_capacity_grant_bytes: 128 * 1024,
        })
        .expect("same actual child seed staging");
    let NativeConfigurationSeedOutcome::Accepted(staged) = result else {
        panic!("exact native seed required, got {result:?}");
    };
    assert_eq!(staged.ticket, ticket);
    assert!(staged.child_seed_capacity_bytes >= candidate.configuration.len());
    assert!(staged.child_seed_capacity_bytes <= 128 * 1024);
    assert_blocked_retained(processor, keys, 100, mode);
    assert_eq!(
        processor
            .commit_native_configuration_seed(stale)
            .expect("old ticket cannot consume another staged owner"),
        NativeConfigurationSeedOutcome::Refused(NativeConfigurationSeedRefusal::SeedNotStaged)
    );
    assert_eq!(
        processor
            .commit_native_configuration_seed(ticket)
            .expect("matching exact seed commit"),
        NativeConfigurationSeedOutcome::Accepted(staged)
    );
    assert_eq!(
        processor.preflight_reprepare().expect("no implicit restart loop"),
        None
    );
    assert_eq!(
        processor
            .commit_native_configuration_seed(ticket)
            .expect("duplicate commit is refused"),
        NativeConfigurationSeedOutcome::Refused(NativeConfigurationSeedRefusal::SeedNotStaged)
    );
    if let Some(binding) = vst3_binding {
        assert_eq!(
            processor
                .native_audio_object_observation()
                .expect("actual committed VST3 object"),
            Some(binding.expected_object),
            "seed staging and commit must retain the post-service component incarnation"
        );
        let NativeAudioObjectBindOutcome::Bound(receipt) = processor
            .bind_native_audio_object(binding)
            .expect("committed component acknowledges its exact object")
        else {
            panic!("committed VST3 object must remain bindable before Fresh Enter");
        };
        assert_eq!(receipt.binding(), binding.binding);
        assert_eq!(receipt.object(), binding.expected_object);
    }
    // This explicitly starts fresh DSP. It never resumes the old cursor/history.
    // VST3 actually destroys/reloads its component twice from the installed seed.
    for anchor in [100, -101] {
        processor.enter_state(anchor).expect("new explicit continuity generation");
        if let Some(previous) = vst3_binding {
            let object = processor
                .native_audio_object_observation()
                .expect("actual VST3 object after Fresh Enter")
                .expect("same live child's reloaded component");
            assert_eq!(object.process_id(), previous.expected_object.process_id());
            assert!(object.object_serial() > previous.expected_object.object_serial());
            assert_eq!(
                processor
                    .bind_native_audio_object(previous)
                    .expect("old component binding has a typed refusal"),
                NativeAudioObjectBindOutcome::Refused(NativeAudioObjectBindRefusal::ObjectChanged)
            );
            let current = NativeAudioObjectBindRequest {
                binding: mondrian_core::AudioProcessorBindingId::new(),
                expected_object: object,
            };
            let NativeAudioObjectBindOutcome::Bound(receipt) = processor
                .bind_native_audio_object(current)
                .expect("same child remains bindable after refusing the old incarnation")
            else {
                panic!("actual fresh VST3 object must acknowledge its binding");
            };
            assert_eq!(receipt.binding(), current.binding);
            assert_eq!(receipt.object(), object);
            assert_eq!(
                processor
                    .native_audio_object_observation()
                    .expect("actual bound child retained"),
                Some(object)
            );
            vst3_binding = Some(current);
        }
        for index in 0..3 {
            let start = anchor + index * 4;
            let mut audio = configuration_audio(keys);
            let values = [AudioParameterEvent { sample_offset: 0, value: 0.5 }];
            let parameter_range = 0..1;
            let ranges = if ids.is_empty() {
                &[][..]
            } else {
                std::slice::from_ref(&parameter_range)
            };
            let events = if ids.is_empty() { &[][..] } else { &values[..] };
            processor
                .process(
                    configuration_context(start, mode),
                    &mut audio,
                    AudioParameterEventBatch::new(start, 4, ids, ranges, events),
                )
                .expect("same child new-profile PCM");
            assert_constant_delay(&audio.main, index as usize * 4, 7);
        }
        assert_eq!(
            processor.preflight_reprepare().expect("stable observed new contract"),
            None
        );
    }
    candidate
}
