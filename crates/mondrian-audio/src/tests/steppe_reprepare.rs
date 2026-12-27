//! Native Steppe topology changes through the Audio Routing DAG and Root installation.
use super::*;
use mondrian_core::{AudioOwnerInstallationSource, NativeAudioReprepareRequest};
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[path = "../../tests/fixtures/steppe_script.rs"]
mod steppe_script;
pub(crate) use steppe_script::{write_steppe_script, STEPPE_PLUGIN_ID};
const SIDECHAIN: &str = "clap.audio-input.1";
const FRAMES: usize = 4;

#[test]
#[ignore = "normal Product audio worker and upstream Steppe with an isolated script library"]
fn steppe_adds_unconnected_sidechain_and_installs_on_same_owner() {
    verify_steppe_sidechain_change(false);
}

#[test]
#[ignore = "normal Product audio worker and upstream Steppe with an isolated script library"]
fn steppe_removing_routed_sidechain_preserves_held_dag_and_pcm() {
    verify_steppe_sidechain_change(true);
}

fn verify_steppe_sidechain_change(initially_routed: bool) {
    let asset = |name| PathBuf::from(std::env::var_os(name).expect(name));
    let script = asset("MONDRIAN_STEPPE_SCRIPT");
    let helper = asset("MONDRIAN_CLAP_TEST_HELPER");
    let plugin = asset("MONDRIAN_STEPPE_CLAP");
    for processing_mode in [AudioProcessingMode::Realtime, AudioProcessingMode::Offline] {
        write_steppe_script(&script, initially_routed).unwrap();
        let render = AudioRenderContract {
            sample_rate: 48_000,
            channel_layout: AudioChannelLayout::Stereo,
            max_block_frames: FRAMES,
            processing_mode,
            processor_session_scratch_budget_bytes: 32 * 1024 * 1024,
            public_output_lookahead_budget_frames: 1024,
            compensation_delay_scratch_budget_bytes: 1024 * 1024,
        };
        let catalog = Arc::new(
            DiscoveredClapAudioProcessorSpecResolver::discover(helper.clone(), [plugin.clone()])
                .unwrap(),
        );
        let mut instance = catalog.create_instance(STEPPE_PLUGIN_ID, render, None).unwrap();
        let (id, trim) = instance
            .parameters
            .iter_mut()
            .find(|(_, parameter)| parameter.ui.display_name.as_deref() == Some("Trim"))
            .expect("the script's writable Trim parameter");
        // The script declares unity gain as its default. Its CLAP scalar is
        // normalized and need not equal the displayed 0 dB.
        let mondrian_core::PropertyValue::Double(unity_trim) = &trim.schema.default_value else {
            panic!("Script Player Trim must expose a continuous scalar");
        };
        trim.set_automation(ExactAutomationCurve::new(id.clone(), *unity_trim).unwrap())
            .unwrap();
        let resolver = IsolatedAudioProcessorResolver::new(catalog);
        let mut sequence = sequence_with_audio_clip();
        sequence.settings.audio_channel_layout = render.channel_layout;
        sequence.settings.audio_sample_rate = render.sample_rate;
        let occurrence = AudioProcessorOccurrence {
            instance_id: instance.id,
            owner: AudioProcessorOccurrenceOwner::Output(sequence.audio_program.outputs[0].id),
            insertion: AudioProcessorInsertionPoint::PreFader,
        };
        if initially_routed {
            sequence.audio_program.sidechain_routes.push(AudioProcessorSidechainRoute::new(
                AudioRouteSource::Track {
                    track_id: sequence.audio_tracks[0].id,
                    port: AudioChannelStripOutputPort::PostMute,
                },
                instance.id,
                SIDECHAIN,
            ));
        }
        sequence.audio_program.outputs[0].strip.pre_fader.processors.push(instance);
        let author = serde_json::to_value(&sequence).unwrap();
        let mut runtime = AudioProgramRuntime::build_with_processor_resolver_and_resource_grant(
            &sequence,
            &[],
            &StereoRampResolver,
            &resolver,
            render,
            None,
            AudioRuntimeResourceGrant::new(1, 64 * 1024 * 1024, 32 * 1024 * 1024),
        )
        .unwrap();
        let installation = AudioOwnerInstallationSource::new();
        let (registration, verifier) = installation.register().unwrap();
        runtime.bind_native_owner_installation(verifier.clone()).unwrap();
        let claim = installation
            .begin_commit(installation.reserve_install(&registration, None).unwrap())
            .unwrap()
            .commit()
            .unwrap();
        let cancellation = ExecutionCancellationToken::new();
        runtime.install_native_owner_bindings(&claim, &cancellation).unwrap();
        let epoch = AudioContinuityEpoch::new(1);
        runtime.enter_state(AudioStateEntry { epoch, start_sample: 0 }).unwrap();
        let initial = steppe_cursors(&runtime);
        let address = initial.address(occurrence, epoch);
        let lease = runtime.native_owner_lease(address).unwrap();
        let owner = runtime.observe_native_owner_object(lease).unwrap();
        assert_ne!(owner.process_id().get(), std::process::id());

        let gain = if initially_routed { 1.5 } else { 0.5 };
        let mut pcm = [f32::NAN; FRAMES * 2];
        runtime.render_into(steppe_window(0), &mut pcm).unwrap();
        assert_steppe_pcm(&pcm, 0, gain);
        write_steppe_script(&script, !initially_routed).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut start_sample = FRAMES as i64;
        let ticket = loop {
            assert!(
                Instant::now() < deadline,
                "Script Player must request a graph restart"
            );
            pcm.fill(99.0);
            match runtime.render_into(steppe_window(start_sample), &mut pcm) {
                Ok(()) => {
                    assert_steppe_pcm(&pcm, start_sample, gain);
                    start_sample += FRAMES as i64;
                }
                Err(AudioExecutionError::ReprepareRequired(ticket)) => break ticket,
                Err(error) => panic!("render before graph restart: {error:?}"),
            }
            std::thread::sleep(Duration::from_millis(15));
        };
        assert_eq!(pcm, [99.0; FRAMES * 2]);
        assert_eq!(ticket.occurrence, occurrence);
        assert_eq!(ticket.continuity_epoch, Some(epoch));
        assert_eq!(
            ticket.request.request(),
            NativeAudioReprepareRequest::ClapRestart
        );
        let held = steppe_cursors(&runtime);

        let operation =
            runtime.service_pending_native_reprepare(ticket.product_notice(), &cancellation);
        if initially_routed {
            let Err(NativeAudioReprepareError::Compile(AudioCompileError::InvalidPreparedGraph(
                detail,
            ))) = operation
            else {
                panic!("removing a bound sidechain must refuse the candidate: {operation:?}");
            };
            assert!(detail.contains(SIDECHAIN), "{detail}");
            verifier.validate(&claim).unwrap();
            assert_eq!(runtime.observe_native_owner_object(lease).unwrap(), owner);
            assert_eq!(
                runtime.render_into(steppe_window(start_sample), &mut pcm),
                Err(AudioExecutionError::ReprepareRequired(ticket)),
            );
            assert_eq!(pcm, [99.0; FRAMES * 2]);
            assert_eq!(steppe_cursors(&runtime), held);
        } else {
            let operation = operation.unwrap();
            let prepared = runtime
                .prepare_native_reprepare_plan(&operation, verifier.clone(), &cancellation)
                .unwrap();
            assert_eq!(prepared.schedule().maximum_processor_auxiliary_channels, 2);
            assert_eq!(steppe_cursors(&runtime), held);
            let mut authorization = installation
                .authorize_runtime_installation(
                    installation.reserve_install(&registration, Some(&claim)).unwrap(),
                )
                .unwrap();
            let receipt = runtime
                .install_native_reprepare_plan(&operation, &mut authorization, &cancellation)
                .unwrap();
            assert_eq!(receipt.previous_epoch(), Some(epoch));
            verifier.validate(receipt.claim()).unwrap();
            assert!(verifier.validate(&claim).is_err());
            runtime.finish_native_reprepare_retirement(receipt.retire()).unwrap();

            let epoch = AudioContinuityEpoch::new(2);
            runtime.enter_state(AudioStateEntry { epoch, start_sample }).unwrap();
            let next = steppe_cursors(&runtime);
            let lease = runtime.native_owner_lease(next.address(occurrence, epoch)).unwrap();
            assert_eq!(runtime.observe_native_owner_object(lease).unwrap(), owner);
            for at in [start_sample, start_sample + FRAMES as i64] {
                runtime.render_into(steppe_window(at), &mut pcm).unwrap();
                // No author route is attached to the new input, so its PCM contribution is zero.
                assert_steppe_pcm(&pcm, at, gain);
            }
        }
        assert_eq!(serde_json::to_value(&sequence).unwrap(), author);
    }
}

fn steppe_window(start_sample: i64) -> AudioRenderRequest {
    AudioRenderRequest {
        transport_activity: None,
        start_sample,
        frames: FRAMES,
    }
}

fn assert_steppe_pcm(pcm: &[f32], start_sample: i64, gain: f32) {
    for (offset, pair) in pcm.chunks_exact(2).enumerate() {
        let expected = (start_sample + offset as i64 + 1) as f32 * gain;
        assert_eq!(
            pair,
            [expected, -expected],
            "frame {start_sample} + {offset}"
        );
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct SteppeCursors {
    session: Option<AudioSessionCursorEvidence>,
    processor: Option<AudioProcessorCursorEvidence>,
}

impl AudioContinuityEvidenceVisitor for SteppeCursors {
    fn session(&mut self, value: AudioSessionCursorEvidence) -> Result<(), AudioExecutionError> {
        assert!(self.session.replace(value).is_none());
        Ok(())
    }

    fn processor(
        &mut self,
        value: AudioProcessorCursorEvidence,
    ) -> Result<(), AudioExecutionError> {
        assert!(self.processor.replace(value).is_none());
        Ok(())
    }
}

impl SteppeCursors {
    fn address(
        &self,
        occurrence: AudioProcessorOccurrence,
        epoch: AudioContinuityEpoch,
    ) -> AudioNativeProcessorAddress {
        AudioNativeProcessorAddress {
            root: self.session.unwrap().identity,
            local: self.processor.unwrap().identity,
            occurrence,
            epoch: Some(epoch),
        }
    }
}

fn steppe_cursors(runtime: &AudioProgramRuntime) -> SteppeCursors {
    let mut cursors = SteppeCursors::default();
    runtime.visit_continuity_evidence(&mut cursors).unwrap();
    cursors
}
