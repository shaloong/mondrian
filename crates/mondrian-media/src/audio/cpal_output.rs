//! Portable CPAL physical-output Adapter.

use super::{RealtimeAudioCallbackControl, RealtimeAudioOutputTelemetry};
use crate::audio_device::{
    RealtimeAudioOutputContract, RealtimeAudioOutputOpenFailure, RealtimeAudioOutputOpenFailureCode,
};
use cpal::traits::{DeviceTrait, StreamTrait};
use cpal::{FromSample, SizedSample};
use crossbeam_queue::ArrayQueue;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
pub(super) mod coreaudio_clock;

pub(super) fn build_and_start(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    sample_format: cpal::SampleFormat,
    queue: Arc<ArrayQueue<f32>>,
    callback_control: Arc<RealtimeAudioCallbackControl>,
    telemetry: Arc<RealtimeAudioOutputTelemetry>,
    contract: RealtimeAudioOutputContract,
) -> Result<cpal::Stream, RealtimeAudioOutputOpenFailure> {
    let open = |config: &cpal::StreamConfig| {
        build_stream(
            device,
            config,
            sample_format,
            Arc::clone(&queue),
            Arc::clone(&callback_control),
            Arc::clone(&telemetry),
            contract,
        )
    };
    let stream = open(config)?;
    // CPAL 0.18 ALSA reports the negotiated period (not ring capacity)
    // before play. Preserve server-selected periods on e.g. PipeWire.
    #[cfg(target_os = "linux")]
    let stream = if matches!(stream.as_inner(), cpal::platform::StreamInner::Alsa(_))
        && config.buffer_size == cpal::BufferSize::Default
        && let Ok(period) = stream.buffer_size()
        && let Some(frames) =
            shorter_alsa_period(config.sample_rate, period, contract.supported_buffer_size)
    {
        // Release the paused PCM before reopening the same endpoint once.
        // Actual callbacks remain the sole source of clock uncertainty.
        drop(stream);
        open(&cpal::StreamConfig {
            buffer_size: cpal::BufferSize::Fixed(frames),
            ..*config
        })?
    } else {
        stream
    };
    stream.play().map_err(|error| {
        RealtimeAudioOutputOpenFailure::after_selection(
            RealtimeAudioOutputOpenFailureCode::StreamStartFailed,
            contract,
            error.to_string(),
        )
    })?;
    Ok(stream)
}

#[cfg(target_os = "linux")]
fn shorter_alsa_period(
    rate: u32,
    period: u32,
    supported: crate::audio_device::RealtimeAudioSupportedBufferSize,
) -> Option<u32> {
    use crate::audio_device::RealtimeAudioSupportedBufferSize::Range;
    // Playback's default 20 ms phase budget includes the entire callback
    // span plus the measured phase error. A period equal to that budget
    // leaves no room for even one frame of skew. Aim for half on reopen.
    let limit = rate.div_ceil(50);
    if period < limit {
        return None;
    }
    let Range { min_frames, max_frames } = supported else {
        return None;
    };
    let request = limit.div_ceil(2).max(min_frames);
    (min_frames > 0 && request <= max_frames && request < limit).then_some(request)
}

#[cfg(target_os = "linux")]
#[test]
fn alsa_only_renegotiates_a_long_negotiated_period() {
    use crate::audio_device::RealtimeAudioSupportedBufferSize::{Range, Unknown};
    let range = Range { min_frames: 16, max_frames: 262_144 };
    for rate in [8_000, 44_100, 48_000, 96_000, 192_000] {
        let budget = rate / 50;
        assert_eq!(shorter_alsa_period(rate, budget - 1, range), None);
        assert_eq!(shorter_alsa_period(rate, budget, range), Some(budget / 2));
        assert_eq!(shorter_alsa_period(rate, 16_384, range), Some(budget / 2));
    }
    assert_eq!(shorter_alsa_period(48_000, 16_384, Unknown), None);
    let bounded = Range { min_frames: 512, max_frames: 16_384 };
    assert_eq!(shorter_alsa_period(48_000, 16_384, bounded), Some(512));
    assert_eq!(shorter_alsa_period(22_050, 4096, bounded), None);
    let fixed = Range { min_frames: 4096, max_frames: 4096 };
    assert_eq!(shorter_alsa_period(48_000, 4096, fixed), None);
}

fn build_stream(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    sample_format: cpal::SampleFormat,
    queue: Arc<ArrayQueue<f32>>,
    callback_control: Arc<RealtimeAudioCallbackControl>,
    telemetry: Arc<RealtimeAudioOutputTelemetry>,
    contract: RealtimeAudioOutputContract,
) -> Result<cpal::Stream, RealtimeAudioOutputOpenFailure> {
    let telemetry_for_error = Arc::clone(&telemetry);
    let err_fn = move |_error| {
        telemetry_for_error.stream_failed.store(true, Ordering::Release);
    };
    let build = |error: cpal::Error| {
        RealtimeAudioOutputOpenFailure::after_selection(
            RealtimeAudioOutputOpenFailureCode::StreamBuildFailed,
            contract,
            error.to_string(),
        )
    };
    let stream = match sample_format {
        cpal::SampleFormat::I8 => build_sample_stream::<i8>(
            device,
            config,
            Arc::clone(&queue),
            Arc::clone(&callback_control),
            Arc::clone(&telemetry),
            err_fn,
        )
        .map_err(build)?,
        cpal::SampleFormat::I16 => build_sample_stream::<i16>(
            device,
            config,
            Arc::clone(&queue),
            Arc::clone(&callback_control),
            Arc::clone(&telemetry),
            err_fn,
        )
        .map_err(build)?,
        cpal::SampleFormat::I32 => build_sample_stream::<i32>(
            device,
            config,
            Arc::clone(&queue),
            Arc::clone(&callback_control),
            Arc::clone(&telemetry),
            err_fn,
        )
        .map_err(build)?,
        cpal::SampleFormat::I64 => build_sample_stream::<i64>(
            device,
            config,
            Arc::clone(&queue),
            Arc::clone(&callback_control),
            Arc::clone(&telemetry),
            err_fn,
        )
        .map_err(build)?,
        cpal::SampleFormat::U8 => build_sample_stream::<u8>(
            device,
            config,
            Arc::clone(&queue),
            Arc::clone(&callback_control),
            Arc::clone(&telemetry),
            err_fn,
        )
        .map_err(build)?,
        cpal::SampleFormat::U16 => build_sample_stream::<u16>(
            device,
            config,
            Arc::clone(&queue),
            Arc::clone(&callback_control),
            Arc::clone(&telemetry),
            err_fn,
        )
        .map_err(build)?,
        cpal::SampleFormat::U32 => build_sample_stream::<u32>(
            device,
            config,
            Arc::clone(&queue),
            Arc::clone(&callback_control),
            Arc::clone(&telemetry),
            err_fn,
        )
        .map_err(build)?,
        cpal::SampleFormat::U64 => build_sample_stream::<u64>(
            device,
            config,
            Arc::clone(&queue),
            Arc::clone(&callback_control),
            Arc::clone(&telemetry),
            err_fn,
        )
        .map_err(build)?,
        cpal::SampleFormat::F32 => build_sample_stream::<f32>(
            device,
            config,
            Arc::clone(&queue),
            Arc::clone(&callback_control),
            Arc::clone(&telemetry),
            err_fn,
        )
        .map_err(build)?,
        cpal::SampleFormat::F64 => {
            build_sample_stream::<f64>(device, config, queue, callback_control, telemetry, err_fn)
                .map_err(build)?
        }
        _ => {
            return Err(RealtimeAudioOutputOpenFailure::after_selection(
                RealtimeAudioOutputOpenFailureCode::SampleFormatUnsupported,
                contract,
                "selected CPAL sample format has no callback implementation",
            ));
        }
    };
    Ok(stream)
}

fn build_sample_stream<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    queue: Arc<ArrayQueue<f32>>,
    callback_control: Arc<RealtimeAudioCallbackControl>,
    telemetry: Arc<RealtimeAudioOutputTelemetry>,
    err_fn: impl FnMut(cpal::Error) + Send + 'static,
) -> Result<cpal::Stream, cpal::Error>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = config.channels.max(1) as usize;
    let sample_rate = config.sample_rate;
    #[cfg(target_os = "macos")]
    let clock = coreaudio_clock::CoreAudioHostClock::new()?;
    device.build_output_stream(
        *config,
        move |data: &mut [T], info| {
            let observed_at = Instant::now();
            let frames = data.len() / channels;
            let callback_span =
                match super::callback_tail_playback_delay(Duration::ZERO, frames, sample_rate) {
                    Ok(span) => span,
                    Err(_) => {
                        data.fill(T::EQUILIBRIUM);
                        telemetry.stream_failed.store(true, Ordering::Release);
                        return;
                    }
                };
            #[cfg(target_os = "macos")]
            let delay_observation = clock.observe_tail_delay(info, callback_span, observed_at);
            #[cfg(not(target_os = "macos"))]
            let delay_observation = callback_playback_delay(info)
                .checked_add(callback_span)
                .map(|delay| (delay, callback_span));
            fill_output(
                data,
                channels,
                &queue,
                &callback_control,
                &telemetry,
                observed_at,
                delay_observation,
            );
        },
        err_fn,
        None,
    )
}

pub(super) fn fill_output<T: SizedSample + FromSample<f32>>(
    data: &mut [T],
    channels: usize,
    queue: &ArrayQueue<f32>,
    callback_control: &RealtimeAudioCallbackControl,
    telemetry: &RealtimeAudioOutputTelemetry,
    observed_at: Instant,
    delay_observation: Option<(Duration, Duration)>,
) {
    let frames = data.len() / channels;
    let (playback_delay, playback_delay_uncertainty) = match delay_observation {
        Some(observation) => observation,
        None => {
            data.fill(T::EQUILIBRIUM);
            telemetry.stream_failed.store(true, Ordering::Release);
            return;
        }
    };
    let active_block = callback_control.begin_callback_block(telemetry);
    if !active_block {
        data.fill(T::EQUILIBRIUM);
        telemetry.record_callback(
            observed_at,
            false,
            frames,
            0,
            playback_delay,
            playback_delay_uncertainty,
            None,
        );
        callback_control.finish_callback_block(false, telemetry);
        return;
    }
    let mut missing_samples = 0usize;
    for sample in data {
        let value = queue
            .pop()
            .unwrap_or_else(|| {
                missing_samples = missing_samples.saturating_add(1);
                0.0
            })
            .clamp(-1.0, 1.0);
        *sample = T::from_sample(value);
    }
    telemetry.record_callback(
        observed_at,
        true,
        frames,
        missing_samples / channels,
        playback_delay,
        playback_delay_uncertainty,
        None,
    );
    callback_control.finish_callback_block(true, telemetry);
}

#[cfg(not(target_os = "macos"))]
fn callback_playback_delay(info: &cpal::OutputCallbackInfo) -> Duration {
    let timestamp = info.timestamp();
    timestamp.playback.duration_since(timestamp.callback)
}
