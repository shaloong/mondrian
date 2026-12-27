use super::*;
use crate::{
    AudioContinuityEpoch, AudioDecodedSource, AudioMediaResolver, AudioProgramDeliveryRuntime,
    AudioProgramRuntime, AudioRuntimeResourceGrant, AudioStateEntry, ResolvedAudioSource,
};
use mondrian_core::{
    AssetId, AudioOwnerInstallationSource, AudioSourceComponentId, ExecutionCancellationToken,
    TimelineTime,
};
use mondrian_timeline::{Clip, Sequence};

#[derive(Clone, Copy)]
struct SurroundPcm(AudioChannelLayout);

fn sample(frame: i64, channel: usize) -> f32 {
    ((frame % 17) * 9 + channel as i64 + 1) as f32 / 2048.0
}

impl AudioDecodedSource for SurroundPcm {
    fn read_interleaved(
        &self,
        start_frame: i64,
        _frames: usize,
        destination: &mut [f32],
        _cancellation: &ExecutionCancellationToken,
    ) -> Result<(), String> {
        for (offset, frame) in destination.chunks_exact_mut(self.0.channel_count()).enumerate() {
            for (channel, value) in frame.iter_mut().enumerate() {
                *value = sample(start_frame + offset as i64, channel);
            }
        }
        Ok(())
    }
}

impl AudioMediaResolver for SurroundPcm {
    fn resolve(
        &self,
        _asset_id: AssetId,
        _component_id: AudioSourceComponentId,
        _sample_rate: u32,
    ) -> Result<ResolvedAudioSource, String> {
        Ok(ResolvedAudioSource::new(self.0, Arc::new(*self)))
    }
}

#[test]
#[ignore = "requires the normal Product and built stateful VST3 Gain fixture"]
fn installed_vst3_surround_preserves_exact_runtime_channel_order() {
    let gain = 0.5_f32;
    let material = |name| PathBuf::from(std::env::var_os(name).expect("native test material"));
    let helper = material("MONDRIAN_VST3_TEST_HELPER");
    let binary = material("MONDRIAN_VST3_STATEFUL_TEST_PLUGIN");
    let catalog =
        Arc::new(DiscoveredVst3AudioProcessorSpecResolver::discover(helper, [binary]).unwrap());
    for layout in [
        AudioChannelLayout::Front30,
        AudioChannelLayout::Front31,
        AudioChannelLayout::Surround51Side,
        AudioChannelLayout::Surround71,
    ] {
        let mut sequence = Sequence::new("Native surround");
        sequence.settings.audio_channel_layout = layout;
        sequence
            .add_media_audio_clip(
                sequence.audio_tracks[0].id,
                Clip::new(AssetId::new(), TimelineTime::ZERO, TimelineTime::ONE).unwrap(),
                AudioSourceComponentId::primary(),
            )
            .unwrap();
        for mode in [AudioProcessingMode::Offline, AudioProcessingMode::Realtime] {
            let sizes = [1, 7, 3];
            let render = AudioRenderContract {
                channel_layout: layout,
                processing_mode: mode,
                max_block_frames: *sizes.iter().max().unwrap(),
                processor_session_scratch_budget_bytes: 32 * 1024 * 1024,
                ..test_render_contract()
            };
            let instance = catalog
                .create_instance(
                    "AE4C8B1910234F819CA26D315F8702A1",
                    render,
                    Some(stateful_gain_snapshot(f64::from(gain))),
                )
                .unwrap();
            sequence.audio_program.outputs[0].strip.pre_fader.processors = vec![instance].into();
            let resolver = IsolatedAudioProcessorResolver::new(catalog.clone());
            let mut runtime =
                AudioProgramRuntime::build_with_processor_resolver_and_resource_grant(
                    &sequence,
                    &[],
                    &SurroundPcm(layout),
                    &resolver,
                    render,
                    None,
                    AudioRuntimeResourceGrant::new(1, 32 * 1024 * 1024, 16 * 1024 * 1024),
                )
                .unwrap();
            let owner = AudioOwnerInstallationSource::new();
            let (registration, verifier) = owner.register().unwrap();
            runtime.bind_native_owner_installation(verifier).unwrap();
            let claim = owner
                .reserve_install(&registration, None)
                .and_then(|reservation| owner.begin_commit(reservation))
                .unwrap()
                .commit()
                .unwrap();
            runtime
                .install_native_owner_bindings(&claim, &ExecutionCancellationToken::new())
                .unwrap();
            let mut start = 0;
            runtime
                .enter_state(AudioStateEntry {
                    epoch: AudioContinuityEpoch::new(1),
                    start_sample: start,
                })
                .unwrap();
            for frames in sizes {
                let mut pcm = vec![f32::NAN; frames * layout.channel_count()];
                runtime
                    .render_into(
                        AudioRenderRequest {
                            transport_activity: None,
                            start_sample: start,
                            frames,
                        },
                        &mut pcm,
                    )
                    .unwrap();
                for (index, frame) in pcm.chunks_exact(layout.channel_count()).enumerate() {
                    for (channel, &value) in frame.iter().enumerate() {
                        assert_eq!(
                            value,
                            sample(start + index as i64, channel) * (channel + 1) as f32 * gain
                        );
                    }
                }
                start += frames as i64;
            }
            if mode == AudioProcessingMode::Realtime
                && matches!(
                    layout,
                    AudioChannelLayout::Front30 | AudioChannelLayout::Front31
                )
            {
                let mut monitor = AudioProgramDeliveryRuntime::prepare_standard(
                    runtime,
                    AudioChannelLayout::Stereo,
                )
                .expect("front Program to stereo monitor");
                monitor.enter_state(AudioContinuityEpoch::new(2), start).unwrap();
                let frames = sizes[1];
                let mut pcm = vec![f32::NAN; frames * AudioChannelLayout::Stereo.channel_count()];
                monitor
                    .render_into_cancellable(
                        AudioRenderRequest {
                            transport_activity: None,
                            start_sample: start,
                            frames,
                        },
                        &mut pcm,
                        &ExecutionCancellationToken::new(),
                    )
                    .expect("first monitored PCM after the native Program block");
                for (index, stereo) in pcm.chunks_exact(2).enumerate() {
                    let frame = start + index as i64;
                    let center = sample(frame, 2) * 3.0 * gain * std::f32::consts::FRAC_1_SQRT_2;
                    assert_eq!(
                        stereo,
                        &[
                            sample(frame, 0) * gain + center,
                            sample(frame, 1) * 2.0 * gain + center
                        ]
                    );
                }
            }
        }
    }
}
