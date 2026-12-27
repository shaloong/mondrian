//! Published plugin latency reconfiguration through the canonical parallel Audio DAG.

use super::*;
use mondrian_core::{AudioOwnerInstallationSource, NativeAudioReprepareRequest};
use std::path::PathBuf;

const BLOCK: usize = 64;
const IMPULSE_INTERVAL: i64 = 73;
const IMPULSE_LEVEL: f32 = 0.25;

#[test]
#[ignore = "requires current Product and published Dusk Audio 4K EQ 2 CLAP 1.0.6"]
fn published_clap_eq_runtime_installs_changed_parallel_latency() {
    let asset = |key| PathBuf::from(std::env::var_os(key).expect("native test material"));
    let catalog = Arc::new(
        DiscoveredClapAudioProcessorSpecResolver::discover(
            asset("MONDRIAN_CLAP_TEST_HELPER"),
            [asset("MONDRIAN_DUSK_EQ_CLAP")],
        )
        .unwrap(),
    );
    let [descriptor]: [_; 1] = catalog.descriptors().try_into().expect("one published plugin");
    assert!(descriptor.name.contains("4K EQ"), "{descriptor:?}");
    assert_eq!(descriptor.version.as_deref(), Some("1.0.6"));
    for mode in [AudioProcessingMode::Realtime, AudioProcessingMode::Offline] {
        let latency = verify_parallel_restart(catalog.clone(), &descriptor.plugin_id, mode, None);
        // The first owner raises a restart. A second live owner in the same
        // preflight must not inherit an unread response after the hold.
        verify_parallel_restart(catalog.clone(), &descriptor.plugin_id, mode, Some(latency));
    }
}

fn verify_parallel_restart(
    catalog: Arc<DiscoveredClapAudioProcessorSpecResolver>,
    plugin_id: &str,
    mode: AudioProcessingMode,
    follower_latency: Option<usize>,
) -> usize {
    let render = AudioRenderContract {
        sample_rate: 48_000,
        channel_layout: AudioChannelLayout::Stereo,
        max_block_frames: BLOCK,
        processing_mode: mode,
        processor_session_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_PROCESSOR_SESSION_SCRATCH_BUDGET_BYTES,
        public_output_lookahead_budget_frames:
            AudioRenderContract::DEFAULT_PUBLIC_OUTPUT_LOOKAHEAD_BUDGET_FRAMES,
        compensation_delay_scratch_budget_bytes:
            AudioRenderContract::DEFAULT_COMPENSATION_DELAY_SCRATCH_BUDGET_BYTES,
    };
    let mut instance = catalog.create_instance(plugin_id, render, None).unwrap();
    let (id, parameter) = instance
        .parameters
        .iter_mut()
        .find(|(_, parameter)| parameter.ui.display_name.as_deref() == Some("Oversampling"))
        .expect("published oversampling control");
    // An explicit author override to 1x uses the constant automation lane
    // while the archive retains the original oversampled native state.
    parameter
        .set_automation(ExactAutomationCurve::new(id.clone(), 0.0).unwrap())
        .unwrap();

    let mut sequence = sequence_with_parallel_processor(instance);
    if follower_latency.is_some() {
        sequence.audio_program.buses[0]
            .strip
            .pre_fader
            .processors
            .push(catalog.create_instance(plugin_id, render, None).unwrap());
    }
    let remaining = follower_latency.unwrap_or(0);
    sequence.settings.audio_channel_layout = AudioChannelLayout::Stereo;
    sequence.settings.audio_sample_rate = render.sample_rate;
    let processors = IsolatedAudioProcessorResolver::new(catalog);
    let build = |sequence: &Sequence| {
        AudioProgramRuntime::build_with_processor_resolver(
            sequence,
            &[],
            &ImpulseResolver,
            &processors,
            render,
            None,
        )
        .expect("timeline Runtime with dry route and published CLAP on the parallel bus")
    };

    let mut runtime = build(&sequence);
    let old_latency = runtime.public_output_lookahead_frames();
    if let Some(single) = follower_latency {
        assert_eq!(old_latency, 2 * single);
    }
    assert!(
        old_latency > 0,
        "initial oversampled state must require PDC"
    );
    let installation = AudioOwnerInstallationSource::new();
    let (registration, verifier) = installation.register().unwrap();
    runtime.bind_native_owner_installation(verifier.clone()).unwrap();
    let mut claim = installation
        .begin_commit(installation.reserve_install(&registration, None).unwrap())
        .unwrap()
        .commit()
        .unwrap();
    let cancellation = ExecutionCancellationToken::new();
    runtime.install_native_owner_bindings(&claim, &cancellation).unwrap();
    let start = 713;
    let mut epoch = AudioContinuityEpoch::new(1);
    runtime.enter_state(AudioStateEntry { epoch, start_sample: start }).unwrap();
    let mut pcm = [0.0; BLOCK * 2];
    // In this release the unchanged EQ also requests its own restart on
    // re-entry. Require one distinct ticket per owner, in execution order.
    let bus = &mut sequence.audio_program.buses[0];
    for (index, owner) in bus.strip.pre_fader.processors.iter_mut().enumerate() {
        let ticket = (0..8)
            .find_map(|block| {
                match runtime.render_into(request(start + block * BLOCK as i64), &mut pcm) {
                    Ok(()) => None,
                    Err(AudioExecutionError::ReprepareRequired(ticket)) => Some(ticket),
                    Err(other) => {
                        panic!("unexpected render result before the latency restart: {other:?}")
                    }
                }
            })
            .expect("each EQ must publish its own restart");
        let NativeObservedRequest::Cohort(cohort) = ticket.request else {
            panic!("actual request cohort: {ticket:?}");
        };
        assert_eq!(cohort.request, NativeAudioReprepareRequest::ClapRestart);
        assert_eq!(ticket.continuity_epoch, Some(epoch));
        assert_eq!(
            ticket.occurrence.owner,
            AudioProcessorOccurrenceOwner::Bus(bus.id)
        );
        assert_eq!(ticket.occurrence.instance_id, owner.id);
        let operation = runtime.service_native_reprepare(ticket, &cancellation).unwrap();
        assert_eq!(
            operation
                .configuration_identity()
                .observed_contract
                .algorithmic_latency_frames(),
            if index == 0 { 0 } else { remaining }
        );
        let restored_state = runtime.native_reprepare_configuration(&operation).unwrap().to_vec();
        let plan = runtime
            .prepare_native_reprepare_plan(&operation, verifier.clone(), &cancellation)
            .unwrap();
        assert_eq!(plan.schedule().public_output_lookahead_frames, remaining);
        assert_eq!(
            runtime.public_output_lookahead_frames(),
            if index == 0 { old_latency } else { remaining }
        );
        let mut authorization = installation
            .authorize_runtime_installation(
                installation.reserve_install(&registration, Some(&claim)).unwrap(),
            )
            .unwrap();
        let receipt = runtime
            .install_native_reprepare_plan(&operation, &mut authorization, &cancellation)
            .expect("install one canonical Root with rebuilt delay compensation");
        assert_eq!(receipt.previous_epoch(), Some(epoch));
        verifier.validate(receipt.claim()).unwrap();
        assert!(verifier.validate(&claim).is_err());
        claim = receipt.claim().clone();
        runtime.finish_native_reprepare_retirement(receipt.retire()).unwrap();
        assert_eq!(runtime.public_output_lookahead_frames(), remaining);
        owner.opaque_state = Some(restored_state.into());
        epoch = AudioContinuityEpoch::new(index as u64 + 2);
        runtime.enter_state(AudioStateEntry { epoch, start_sample: start }).unwrap();
    }

    // Compare against an independent graph opened from both captured states.
    let mut reference = build(&sequence);
    assert_eq!(reference.public_output_lookahead_frames(), remaining);
    reference.enter_state(AudioStateEntry { epoch, start_sample: start }).unwrap();
    let mut expected = [0.0; BLOCK * 2];
    let windows = 3;
    for offset in 0..windows {
        let at = start + (offset * BLOCK) as i64;
        let window = request(at);
        runtime.render_into(window, &mut pcm).unwrap();
        reference.render_into(window, &mut expected).unwrap();
        assert_eq!(pcm, expected, "resumed parallel PCM at {at}");
        assert!(pcm.iter().all(|sample| sample.is_finite()));
        if at == start {
            let impulse = (-start).rem_euclid(IMPULSE_INTERVAL) as usize * 2;
            if follower_latency.is_none() {
                assert!(pcm[..impulse].iter().all(|sample| *sample == 0.0));
            } else {
                // The oversampled follower has pre-ringing. Its compensated
                // peak must still align with the dry impulse in both channels.
                assert!(pcm[..impulse].iter().any(|sample| *sample != 0.0));
                for channel in 0..2 {
                    let peak = pcm[impulse + channel].abs();
                    assert!(pcm.chunks_exact(2).all(|frame| frame[channel].abs() <= peak));
                }
            }
            assert!(
                pcm[impulse] > IMPULSE_LEVEL,
                "dry and wet impulse at the authored sample"
            );
        }
    }
    println!(
        "{mode:?}: parallel Runtime latency {old_latency} -> {remaining}, matched {} fresh public frames",
        BLOCK * windows
    );
    old_latency
}

fn request(start_sample: i64) -> AudioRenderRequest {
    AudioRenderRequest {
        transport_activity: None,
        start_sample,
        frames: BLOCK,
    }
}

struct ImpulseResolver;

impl AudioMediaResolver for ImpulseResolver {
    fn resolve(
        &self,
        _asset_id: AssetId,
        _component_id: AudioSourceComponentId,
        _sample_rate: u32,
    ) -> Result<ResolvedAudioSource, String> {
        Ok(ResolvedAudioSource::new(
            AudioChannelLayout::Stereo,
            Arc::new(Self),
        ))
    }
}

impl AudioDecodedSource for ImpulseResolver {
    fn read_interleaved(
        &self,
        start_frame: i64,
        frames: usize,
        destination: &mut [f32],
        _cancellation: &ExecutionCancellationToken,
    ) -> Result<(), String> {
        assert_eq!(destination.len(), frames * 2);
        for (frame, pair) in destination.chunks_exact_mut(2).enumerate() {
            let value = if (start_frame + frame as i64).rem_euclid(IMPULSE_INTERVAL) == 0 {
                IMPULSE_LEVEL
            } else {
                0.0
            };
            pair.copy_from_slice(&[value, -value * 0.5]);
        }
        Ok(())
    }
}
