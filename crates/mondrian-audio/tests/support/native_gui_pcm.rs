//! Independent PCM oracle; foreign smoothing has a finite bounded settling phase.
use super::{author, sample};
use mondrian_audio::{
    AudioExecutionError, AudioProgramRuntime, AudioRenderContract, AudioRenderRequest,
    NativeAudioAuthorHoldReason,
};
use mondrian_core::ExecutionCancellationToken;

pub(super) struct PcmOracle {
    render: AudioRenderContract,
    gain: f32,
    settling_until: i64,
    pub(super) position: i64,
    pub(super) held_requests: usize,
}

impl PcmOracle {
    pub(super) fn new(render: AudioRenderContract, gain: f32, settling_frames: usize) -> Self {
        assert!(gain.is_finite() && gain >= 0.0);
        Self {
            render,
            gain,
            settling_until: i64::try_from(settling_frames).unwrap(),
            position: 0,
            held_requests: 0,
        }
    }

    #[cfg(target_os = "linux")]
    pub(super) fn change_gain(&mut self, gain: f32, settling_frames: usize) {
        assert!(gain.is_finite() && gain >= 0.0);
        self.gain = gain;
        self.settling_until =
            self.position.checked_add(settling_frames.try_into().unwrap()).unwrap();
    }

    pub(super) fn settle(
        &mut self,
        runtime: &mut AudioProgramRuntime,
        author: &mut author::AuthorConsumer,
        cancel: &ExecutionCancellationToken,
    ) {
        while self.position < self.settling_until {
            let remaining = usize::try_from(self.settling_until - self.position).unwrap();
            self.check(
                runtime,
                author,
                cancel,
                remaining.min(self.render.max_block_frames),
            );
        }
    }

    pub(super) fn check(
        &mut self,
        runtime: &mut AudioProgramRuntime,
        author: &mut author::AuthorConsumer,
        cancel: &ExecutionCancellationToken,
        frames: usize,
    ) {
        let position = self.position;
        let mut pcm = vec![f32::NAN; frames * self.render.channel_layout.channel_count()];
        let request = AudioRenderRequest {
            transport_activity: None,
            start_sample: position,
            frames,
        };
        let before = author::Cursors::observe(runtime);
        if let Err(error) = runtime.render_into(request, &mut pcm) {
            let AudioExecutionError::NativeAuthorPending(held) = error else {
                panic!("native GUI PCM at sample{position}, frames{frames}: {error:?}");
            };
            assert!(
                author.accepts_updates(),
                "this case requires uninterrupted PCM: {held:?}"
            );
            assert_eq!(held.reason, NativeAudioAuthorHoldReason::PendingCallbacks);
            assert!(
                pcm.iter().all(|value| value.to_bits() == f32::NAN.to_bits()),
                "Source HOLD cannot write output"
            );
            assert_eq!(
                before,
                author::Cursors::observe(runtime),
                "Source HOLD cannot consume input"
            );
            author.observe(runtime, held.target);
            assert!(
                author.poll(runtime, cancel) > 0,
                "HOLD needs an actual canonical installation and Ack"
            );
            // Exactly one continuation of the original unconsumed request.
            runtime
                .render_into(request, &mut pcm)
                .expect("same unconsumed GUI PCM request after Ack");
            self.held_requests += 1;
        }
        for (frame, values) in
            pcm.chunks_exact(self.render.channel_layout.channel_count()).enumerate()
        {
            for (channel, actual) in values.iter().enumerate() {
                let input = sample(position + frame as i64, channel);
                if position + (frame as i64) < self.settling_until {
                    assert!(
                        actual.is_finite()
                            && actual.abs() <= input.abs() * self.gain.max(1.0) + 2e-6,
                        "bounded foreign DSP settling: frame{frame} channel{channel}: {actual}"
                    );
                } else {
                    let expected = input * self.gain;
                    assert!(
                        actual.is_finite() && (*actual - expected).abs() <= 2e-6,
                        "frame{frame} channel{channel}: {actual} vs {expected}"
                    );
                }
            }
        }
        self.position += frames as i64;
    }
}
