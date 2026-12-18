//! Published CLAP plugin exercising a latency change at the native activation boundary.

use super::*;
use std::num::NonZeroU64;

#[test]
#[ignore = "requires current Product and published Dusk Audio 4K EQ 2 CLAP 1.0.6"]
fn published_clap_eq_oversampling_reprepares_latency_and_restores_pcm() {
    let path = |key| PathBuf::from(std::env::var_os(key).expect("native test material"));
    let catalog = DiscoveredClapAudioProcessorSpecResolver::discover(
        path("MONDRIAN_CLAP_TEST_HELPER"),
        [path("MONDRIAN_DUSK_EQ_CLAP")],
    )
    .expect("published CLAP catalog");
    let [descriptor]: [_; 1] = catalog.descriptors().try_into().expect("one plugin");
    assert!(descriptor.name.contains("4K EQ"), "{descriptor:?}");
    assert_eq!(descriptor.version.as_deref(), Some("1.0.6"));

    for processing_mode in [AudioProcessingMode::Realtime, AudioProcessingMode::Offline] {
        let render = AudioRenderContract {
            max_block_frames: 64,
            processing_mode,
            ..test_render_contract()
        };
        let authored = catalog.create_instance(&descriptor.plugin_id, render, None).unwrap();
        let owner = ProgramOutputId::new();
        let resolve = |instance: &mondrian_timeline::audio::AudioProcessorInstance| {
            catalog
                .resolve(AudioProcessorPrepareRequest::new(
                    AudioProcessorOccurrence {
                        instance_id: instance.id,
                        owner: AudioProcessorOccurrenceOwner::Output(owner),
                        insertion: AudioProcessorInsertionPoint::PreFader,
                    },
                    &instance.definition,
                    &instance.parameters,
                    instance.opaque_state.as_ref().map(AsRef::as_ref),
                    render,
                ))
                .expect("published CLAP preparation")
        };
        let ids: Vec<_> = authored.parameters.keys().cloned().collect();
        let oversampling = ids
            .iter()
            .position(|id| {
                authored.parameters.get(id).unwrap().ui.display_name.as_deref()
                    == Some("Oversampling")
            })
            .expect("published oversampling parameter");
        let spec = resolve(&authored);
        assert!(spec.auxiliary_inputs.buses.is_empty());
        let old_latency = spec.plugin_execution_contract.algorithmic_latency_frames();
        // The published effect uses enum plain values 0 (1x), 1 (2x), 2 (4x).
        // Choose a definite latency change regardless of its factory default.
        let (value, expected_latency) = if old_latency == 0 {
            (1.0, 23)
        } else {
            (0.0, 0)
        };
        let mut active =
            IsolatedAudioProcessorFactory::prepare(spec).unwrap().create(None).unwrap();

        // Compare fresh DSP at the same nonzero timeline anchor before and after
        // reconfiguration. The parameter event itself is sent while active.
        let anchor = 713;
        active.enter_state(anchor).unwrap();
        let initial = eq_window(&mut *active, render, anchor, &ids, None).unwrap();
        assert_eq!(active.native_configuration_cohort().unwrap(), None);
        let mut start = anchor + render.max_block_frames as i64;
        eq_window(
            &mut *active,
            render,
            start,
            &ids,
            Some((oversampling, value)),
        )
        .expect("the trigger window completes");
        let cohort = (0..16)
            .find_map(|_| {
                let pending = active.native_configuration_cohort().unwrap();
                if pending.is_none() {
                    start += render.max_block_frames as i64;
                    eq_window(&mut *active, render, start, &ids, None).unwrap();
                }
                pending
            })
            .expect("actual CLAP request_restart after a latency-changing parameter event");
        assert_eq!(
            cohort.request,
            mondrian_core::NativeAudioReprepareRequest::ClapRestart
        );
        let ready = active
            .service_native_configuration(NativeConfigurationControlRequest {
                expected_cohort: cohort,
                control_token: NonZeroU64::new(1).unwrap(),
                canonical_constant_values: &vec![None; ids.len()],
                configuration_limit_bytes: 64 * 1024,
                control_buffer_grant_bytes: 128 * 1024,
            })
            .expect("actual retained CLAP activation and state capture");
        let NativeConfigurationControlOutcome::ReadyForInstall(candidate) = ready else {
            panic!("expected actual CLAP candidate: {ready:?}");
        };
        assert_eq!(
            candidate.observed_contract.algorithmic_latency_frames(),
            expected_latency
        );
        assert_eq!(candidate.format, NativeConfigurationFormat::ClapState);
        assert!(!candidate.configuration.is_empty());
        let ticket = NativeConfigurationSeedTicket::from_candidate(&candidate);
        let staged = active
            .stage_native_configuration_seed(NativeConfigurationSeedRequest {
                ticket,
                configuration: &candidate.configuration,
                seed_capacity_grant_bytes: 128 * 1024,
            })
            .unwrap();
        assert!(
            matches!(staged, NativeConfigurationSeedOutcome::Accepted(_)),
            "{staged:?}"
        );
        assert_eq!(
            active.commit_native_configuration_seed(ticket).unwrap(),
            staged
        );
        active.enter_state(anchor).unwrap();
        let restarted = eq_window(&mut *active, render, anchor, &ids, None).unwrap();
        assert_eq!(active.native_configuration_cohort().unwrap(), None);

        let restored = catalog
            .create_instance(&descriptor.plugin_id, render, Some(candidate.configuration))
            .expect("independent cold state restoration");
        let cold_spec = resolve(&restored);
        assert_eq!(
            cold_spec.plugin_execution_contract,
            candidate.observed_contract
        );
        let mut cold =
            IsolatedAudioProcessorFactory::prepare(cold_spec).unwrap().create(None).unwrap();
        cold.enter_state(anchor).unwrap();
        let oracle = eq_window(&mut *cold, render, anchor, &ids, None).unwrap();
        assert_eq!(
            restarted, oracle,
            "{processing_mode:?} independently reopened PCM"
        );
        assert_ne!(
            initial, oracle,
            "{processing_mode:?} latency-dependent wet PCM"
        );
        assert!(oracle.iter().any(|sample| sample.abs() > 0.001));
        println!("{processing_mode:?}: latency {old_latency} -> {expected_latency}, PCM matched cold state");
    }
}

fn eq_window(
    processor: &mut dyn AudioProcessor,
    render: AudioRenderContract,
    start: i64,
    ids: &[ParameterId],
    change: Option<(usize, f64)>,
) -> Result<Vec<f32>, AudioProcessorHostError> {
    let frames = render.max_block_frames;
    let mut audio = NativeSidechainAudioIo { main: vec![0.0; frames * 2], inputs: Vec::new() };
    audio.main[..2].copy_from_slice(&[0.25, -0.125]);
    let ranges: Vec<_> = (0..ids.len())
        .map(|index| {
            if change.is_some_and(|(lane, _)| index == lane) {
                0..1
            } else {
                0..0
            }
        })
        .collect();
    let event = change.map(|(_, value)| AudioParameterEvent { sample_offset: 0, value });
    let context = AudioProcessorProcessContext::new(
        AudioRenderRequest {
            transport_activity: None,
            start_sample: start,
            frames,
        },
        AudioSampleRate::new(render.sample_rate).unwrap(),
        AudioChannelLayout::Stereo,
        render.processing_mode,
        AudioKernelBackend::ScalarReference,
    );
    processor.process(
        context,
        &mut audio,
        AudioParameterEventBatch::new(start, frames, ids, &ranges, event.as_slice()),
    )?;
    assert!(audio.main.iter().all(|sample| sample.is_finite()));
    Ok(audio.main)
}
