//! Shared deterministic input and original-owner census for finite native Runtime tests.

use mondrian_audio::{AudioDecodedSource, AudioMediaResolver, ResolvedAudioSource};
use mondrian_core::{
    AssetId, AudioChannelLayout, AudioSourceComponentId, ExecutionCancellationToken,
};
use std::sync::Arc;

#[derive(Clone)]
pub(super) struct Signal {
    pub(super) asset: AssetId,
    pub(super) layout: AudioChannelLayout,
    pub(super) rate: u32,
}

pub(super) fn sample(frame: i64, channel: usize) -> f32 {
    if frame < 0 {
        return 0.0;
    }
    (((frame as usize * 29 + channel * 11) % 113) as f32 - 56.0) / 256.0
}

impl AudioMediaResolver for Signal {
    fn resolve(
        &self,
        asset: AssetId,
        component: AudioSourceComponentId,
        rate: u32,
    ) -> Result<ResolvedAudioSource, String> {
        assert_eq!(
            (asset, component, rate),
            (self.asset, AudioSourceComponentId::primary(), self.rate)
        );
        Ok(ResolvedAudioSource::new(
            self.layout,
            Arc::new(self.clone()),
        ))
    }
}

impl AudioDecodedSource for Signal {
    fn read_interleaved(
        &self,
        start: i64,
        frames: usize,
        output: &mut [f32],
        cancel: &ExecutionCancellationToken,
    ) -> Result<(), String> {
        assert!(!cancel.is_canceled());
        let channels = self.layout.channel_count();
        assert_eq!(output.len(), frames * channels);
        for (index, frame) in output.chunks_exact_mut(channels).enumerate() {
            for (channel, value) in frame.iter_mut().enumerate() {
                *value = sample(start + index as i64, channel);
            }
        }
        Ok(())
    }
}

#[path = "native_child_census.rs"]
mod native_child_census;
pub(super) use native_child_census::Census;
