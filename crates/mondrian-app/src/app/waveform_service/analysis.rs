//! Dedicated worker and streaming waveform-analysis Adapter.

use std::sync::{mpsc, Arc};
use std::time::Instant;

use mondrian_media::{AudioSourceCache, WaveformEnvelopeBuilder};

use crate::app::single_worker_activity::SingleWorkerActivity;

use super::state::{
    WaveformFailure, WaveformJob, WaveformResult, WaveformSource, WaveformWorkerIdentity,
};
use super::{
    WaveformDispatchGate, WaveformFailureReason, WAVEFORM_DECODE_WINDOW_SECONDS,
    WAVEFORM_MAX_WIDTH, WAVEFORM_SAMPLE_RATE,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WaveformWorkerExit {
    JobChannelClosed,
    ResultTransportFull,
    ResultTransportDisconnected,
}

pub(super) fn waveform_worker(
    jobs: mpsc::Receiver<WaveformJob>,
    results: mpsc::SyncSender<WaveformResult>,
    source_cache: Arc<AudioSourceCache>,
    dispatch_gate: Arc<WaveformDispatchGate>,
    activity: Arc<SingleWorkerActivity<WaveformWorkerIdentity>>,
) -> WaveformWorkerExit {
    for job in jobs {
        let identity = job.worker_identity();
        let mut activity_lease = activity.begin(identity);
        let started = Instant::now();
        let source = if dispatch_gate.wait_until_enabled(&job.cancellation) {
            activity_lease.mark_running();
            build_waveform_source(&job, &source_cache)
        } else {
            Err(canceled_failure())
        };
        let result = WaveformResult {
            key: job.key,
            generation: job.generation,
            source,
            elapsed: started.elapsed(),
        };
        activity_lease.finish_for_publication();
        match results.try_send(result) {
            Ok(()) => activity_lease.commit_publication(),
            Err(mpsc::TrySendError::Full(_)) => {
                return WaveformWorkerExit::ResultTransportFull;
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {
                return WaveformWorkerExit::ResultTransportDisconnected;
            }
        }
    }
    WaveformWorkerExit::JobChannelClosed
}

fn build_waveform_source(
    job: &WaveformJob,
    source_cache: &Arc<AudioSourceCache>,
) -> Result<WaveformSource, WaveformFailure> {
    if job.cancellation.is_canceled() {
        return Err(canceled_failure());
    }
    let reader = source_cache.open(&job.path, job.key.selection.clone()).map_err(|error| {
        WaveformFailure::new(WaveformFailureReason::DecodeFailed, error.to_string())
    })?;
    let width = usize::try_from(job.total_frames.min(u64::from(WAVEFORM_MAX_WIDTH)))
        .unwrap_or(WAVEFORM_MAX_WIDTH as usize)
        .max(1);
    let mut envelope =
        WaveformEnvelopeBuilder::new(job.total_frames, width as u32).map_err(|error| {
            WaveformFailure::new(
                WaveformFailureReason::DurationUnavailable,
                error.to_string(),
            )
        })?;
    let window_frames = WAVEFORM_SAMPLE_RATE as usize * WAVEFORM_DECODE_WINDOW_SECONDS;
    let channels = reader.channel_layout().channel_count();
    let mut samples = vec![0.0_f32; window_frames * channels];
    let mut start = 0_u64;
    while start < job.total_frames {
        if job.cancellation.is_canceled() {
            return Err(canceled_failure());
        }
        let frames = usize::try_from((job.total_frames - start).min(window_frames as u64))
            .unwrap_or(window_frames);
        reader
            .read_interleaved_cancellable(
                i64::try_from(start).map_err(|_| {
                    WaveformFailure::new(
                        WaveformFailureReason::DurationUnavailable,
                        "waveform source duration exceeds signed sample coordinates",
                    )
                })?,
                frames,
                &mut samples[..frames * channels],
                &job.cancellation,
            )
            .map_err(|error| {
                if job.cancellation.is_canceled() {
                    canceled_failure()
                } else {
                    WaveformFailure::new(WaveformFailureReason::DecodeFailed, error.to_string())
                }
            })?;
        for (chunk_index, chunk) in samples[..frames * channels].chunks(4096 * channels).enumerate()
        {
            if job.cancellation.is_canceled() {
                return Err(canceled_failure());
            }
            let chunk_start = start + (chunk_index * 4096) as u64;
            envelope.accumulate_interleaved(chunk_start, channels, chunk).map_err(|error| {
                WaveformFailure::new(WaveformFailureReason::DecodeFailed, error.to_string())
            })?;
        }
        start = start.saturating_add(frames as u64);
    }
    let envelope = envelope.finish();
    Ok(WaveformSource {
        envelope: envelope.peaks,
        total_frames: envelope.total_frames,
        sample_rate: WAVEFORM_SAMPLE_RATE,
    })
}

fn canceled_failure() -> WaveformFailure {
    WaveformFailure::new(
        WaveformFailureReason::Canceled,
        "waveform execution generation was canceled",
    )
}

pub(super) fn slice_and_resample(
    source: &WaveformSource,
    start_secs: f64,
    end_secs: f64,
    pixel_width: u32,
) -> Vec<f32> {
    let len = source.envelope.len();
    if len == 0 || !start_secs.is_finite() || !end_secs.is_finite() {
        return Vec::new();
    }
    let total_secs = (source.total_frames as f64 / source.sample_rate as f64).max(f64::EPSILON);
    let start = (start_secs.min(end_secs) / total_secs).clamp(0.0, 1.0);
    let end = (start_secs.max(end_secs) / total_secs).clamp(start, 1.0);

    let start_index = ((start * len as f64).floor() as usize).min(len.saturating_sub(1));
    let end_index = ((end * len as f64).ceil() as usize).clamp(start_index + 1, len);
    let mut peaks = resample_peaks(&source.envelope[start_index..end_index], pixel_width);
    if start_secs > end_secs {
        peaks.reverse();
    }
    peaks
}

pub(super) fn resample_peaks(peaks: &[f32], target_width: u32) -> Vec<f32> {
    let target = target_width.clamp(1, WAVEFORM_MAX_WIDTH) as usize;
    if peaks.len() == target {
        return peaks.to_vec();
    }
    if peaks.len() > target {
        return (0..target)
            .map(|index| {
                let start = index.saturating_mul(peaks.len()) / target;
                let end = (index + 1).saturating_mul(peaks.len()).div_ceil(target).min(peaks.len());
                peaks[start..end].iter().copied().fold(0.0_f32, f32::max)
            })
            .collect();
    }
    (0..target)
        .map(|index| {
            let source_index = index.saturating_mul(peaks.len()) / target;
            peaks.get(source_index).copied().unwrap_or(0.0)
        })
        .collect()
}
