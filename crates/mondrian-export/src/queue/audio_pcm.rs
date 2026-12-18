//! Ordered delivery of already-rendered PCM. The renderer and all native
//! processor lifetimes stay on the export owner.

use super::JobExecutionResult;
use std::io::{self, Write};
use std::sync::mpsc;
use std::thread;

pub(super) fn write_block(
    writer: &mut impl Write,
    loudness: &mut super::AudioLoudnessAnalyzer,
    pcm: &[f32],
) -> Result<()> {
    loudness.observe_interleaved(pcm).map_err(|error| {
        JobExecutionResult::Failed(format!("导出音频响度/真峰值分析失败: {error}"))
    })?;
    write_f32le(writer, pcm)
        .map_err(|error| JobExecutionResult::Failed(format!("写入临时音频文件失败: {error}")))
}

fn write_f32le(writer: &mut impl Write, pcm: &[f32]) -> io::Result<()> {
    #[cfg(target_endian = "little")]
    return writer.write_all(bytemuck::cast_slice(pcm));

    #[cfg(target_endian = "big")]
    {
        for sample in pcm {
            writer.write_all(&sample.to_le_bytes())?;
        }
        Ok(())
    }
}

type Result<T> = std::result::Result<T, JobExecutionResult>;

/// A batch keeps its original output order and (for stems) source-cache cuts.
pub(super) struct Plan {
    pub start: i64,
    pub frames: usize,
    pub block: usize,
    pub channels: usize,
    pub cache_window: Option<i64>,
}

#[derive(Clone, Copy)]
struct Block {
    output: usize,
    request: super::AudioRenderRequest,
    samples: usize,
    // Only the last output in the batch can complete this interval.
    progress: Option<usize>,
}

impl Plan {
    fn for_each(&self, outputs: usize, mut step: impl FnMut(Block) -> Result<()>) -> Result<()> {
        let mut offset = 0;
        while offset < self.frames {
            let start_sample = i64::try_from(offset)
                .ok()
                .and_then(|offset| self.start.checked_add(offset))
                .ok_or_else(|| {
                    JobExecutionResult::Failed("audio sample position exceeds i64".into())
                })?;
            let mut frames = (self.frames - offset).min(self.block);
            if let Some(window) = self.cache_window {
                let left = window - start_sample.rem_euclid(window);
                frames = frames.min(usize::try_from(left).unwrap_or(usize::MAX));
            }
            let request = super::AudioRenderRequest {
                transport_activity: Some(mondrian_core::TimelineTransportActivity::Playing),
                start_sample,
                frames,
            };
            offset += frames;
            for output in 0..outputs {
                step(Block {
                    output,
                    request,
                    samples: frames * self.channels,
                    progress: (output + 1 == outputs).then_some(offset),
                })?;
            }
        }
        Ok(())
    }

    pub(super) fn render(
        &self,
        deliveries: &mut [super::ExportAudioDelivery],
        gate: &super::service::ExportExecutionGate,
        cancel: &super::ExecutionCancellationToken,
        mut write: impl FnMut(usize, &[f32]) -> Result<()> + Send,
        progress: impl FnMut(usize),
    ) -> Result<()> {
        self.deliver(
            deliveries.len(),
            gate.resource_policy().audio_pcm_write_ahead,
            |block, pcm, settle| {
                if block.output == 0 {
                    gate.wait_at_boundary_before_yield(
                        super::ExportProgressPhase::Preparing,
                        cancel,
                        settle,
                    )?;
                }
                deliveries[block.output]
                    .render_into_cancellable(block.request, pcm, cancel)
                    .map_err(|error| {
                        if cancel.is_canceled() {
                            JobExecutionResult::Cancelled
                        } else {
                            JobExecutionResult::Failed(format!(
                                "执行导出音频 Program 失败: {error}"
                            ))
                        }
                    })
            },
            |block, pcm| {
                if cancel.is_canceled() {
                    return Err(JobExecutionResult::Cancelled);
                }
                write(block.output, pcm)
            },
            progress,
        )
    }

    fn deliver(
        &self,
        outputs: usize,
        overlap: bool,
        mut render: impl FnMut(Block, &mut [f32], &mut dyn FnMut() -> Result<()>) -> Result<()>,
        mut write: impl FnMut(Block, &[f32]) -> Result<()> + Send,
        mut progress: impl FnMut(usize),
    ) -> Result<()> {
        if outputs == 0
            || self.block == 0
            || self.channels == 0
            || self.cache_window.is_some_and(|n| n <= 0)
        {
            return Err(JobExecutionResult::Failed(
                "invalid PCM delivery layout".into(),
            ));
        }
        let samples = self
            .block
            .checked_mul(self.channels)
            .ok_or_else(|| JobExecutionResult::Failed("PCM block size overflow".into()))?;
        let mut pcm = vec![0.0; samples];
        if overlap && self.frames > self.block {
            let outcome = thread::scope(|scope| {
                let (submit, requests) = mpsc::sync_channel::<(Block, Vec<f32>)>(1);
                let (done, replies) = mpsc::sync_channel(1);
                let consume = &mut write;
                let worker = thread::Builder::new()
                    .name("mondrian-pcm-write".into())
                    .spawn_scoped(scope, move || {
                        for (block, data) in requests {
                            let result = consume(block, &data[..block.samples]);
                            if done.send((result, block.progress, data)).is_err() {
                                break;
                            }
                        }
                    })
                    .ok()?;

                // Two buffers, one outstanding write. A failed write cannot
                // admit another write or advance completed-frame progress.
                let stopped = || JobExecutionResult::Failed("PCM writer stopped".into());
                let mut receive = || -> Result<Vec<f32>> {
                    let (result, end, data) = replies.recv().map_err(|_| stopped())?;
                    result?;
                    if let Some(end) = end {
                        progress(end);
                    }
                    Ok(data)
                };
                let mut spare = Some(vec![0.0; samples]);
                let result = self.for_each(outputs, |block| {
                    render(block, &mut pcm[..block.samples], &mut || {
                        // A paused job may report yielded only after the
                        // previous write has settled outside the queue lock.
                        if spare.is_none() {
                            spare = Some(receive()?);
                        }
                        Ok(())
                    })?;
                    let next = match spare.take() {
                        Some(first) => first,
                        None => receive()?,
                    };
                    submit.send((block, std::mem::replace(&mut pcm, next))).map_err(|_| stopped())
                });
                drop(submit);
                let result = result.and_then(|()| receive().map(drop));
                drop(replies);
                if worker.join().is_err() {
                    return Some(Err(JobExecutionResult::Failed(
                        "PCM writer panicked".into(),
                    )));
                }
                Some(result)
            });
            // A failed spawn has not touched the graph or the writer.
            if let Some(result) = outcome {
                return result;
            }
        }

        self.for_each(outputs, |block| {
            render(block, &mut pcm[..block.samples], &mut || Ok(()))?;
            write(block, &pcm[..block.samples])?;
            if let Some(end) = block.progress {
                progress(end);
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan() -> Plan {
        Plan {
            start: -3,
            frames: 14,
            block: 5,
            channels: 2,
            cache_window: Some(8),
        }
    }

    #[test]
    fn ordered_outputs_preserve_cache_cuts_partial_blocks_and_pcm_bits() {
        for overlap in [false, true] {
            let plan = plan();
            let mut files = [Vec::new(), Vec::new()];
            let mut writes = vec![];
            let mut progress = vec![];
            let owner = thread::current().id();
            plan.deliver(
                files.len(),
                overlap,
                |block, pcm, _| {
                    assert_eq!(thread::current().id(), owner);
                    for (i, frame) in pcm.chunks_exact_mut(plan.channels).enumerate() {
                        frame[0] = (block.request.start_sample + i as i64) as f32;
                        frame[1] = -(block.output as f32);
                    }
                    Ok(())
                },
                |block, pcm| {
                    writes.push((
                        block.output,
                        block.request.start_sample,
                        pcm.len() / plan.channels,
                    ));
                    write_f32le(&mut files[block.output], pcm).unwrap();
                    Ok(())
                },
                |end| {
                    assert_eq!(thread::current().id(), owner);
                    progress.push(end);
                },
            )
            .unwrap();
            assert_eq!(
                writes,
                [
                    (0, -3, 3),
                    (1, -3, 3),
                    (0, 0, 5),
                    (1, 0, 5),
                    (0, 5, 3),
                    (1, 5, 3),
                    (0, 8, 3),
                    (1, 8, 3),
                ]
            );
            assert_eq!(progress, [3, 8, 11, 14]);
            for (i, file) in files.iter().enumerate() {
                let expected: Vec<_> = (-3..11)
                    .flat_map(|n| [n as f32, -(i as f32)])
                    .flat_map(f32::to_le_bytes)
                    .collect();
                assert_eq!(file, &expected);
            }
        }
    }

    #[test]
    fn failed_write_never_advances_progress_or_submits_a_successor() {
        for overlap in [false, true] {
            for fail_at in 1..=4 {
                let mut writes = 0;
                let mut progress = vec![];
                let result = plan().deliver(
                    1,
                    overlap,
                    |_, _, _| Ok(()),
                    |_, _| {
                        writes += 1;
                        if writes == fail_at {
                            return Err(JobExecutionResult::Failed(
                                "injected write failure".into(),
                            ));
                        }
                        Ok(())
                    },
                    |end| progress.push(end),
                );
                assert!(
                    matches!(result, Err(JobExecutionResult::Failed(s)) if s == "injected write failure")
                );
                assert_eq!(writes, fail_at);
                assert_eq!(progress, [3, 8, 11, 14][..fail_at - 1]);
            }
        }
    }

    #[test]
    fn pause_collects_the_previous_interval_before_yield_then_resumes_once() {
        let completed = std::cell::Cell::new(0);
        let mut writes = 0;
        plan()
            .deliver(
                2,
                true,
                |block, _, settle| {
                    if block.output == 0 {
                        settle()?;
                        assert_eq!(
                            completed.get(),
                            (block.request.start_sample - plan().start) as usize
                        );
                    }
                    Ok(())
                },
                |_, _| {
                    writes += 1;
                    Ok(())
                },
                |end| completed.set(end),
            )
            .unwrap();
        assert_eq!(writes, 8);
        assert_eq!(completed.get(), plan().frames);
    }

    #[test]
    fn cancelled_render_settles_the_outstanding_writer() {
        let mut writes = 0;
        let result = plan().deliver(
            1,
            true,
            |block, _, _| {
                if block.request.start_sample >= 0 {
                    return Err(JobExecutionResult::Cancelled);
                }
                Ok(())
            },
            |_, _| {
                writes += 1;
                Ok(())
            },
            |end| assert!(end <= 3),
        );
        assert!(matches!(result, Err(JobExecutionResult::Cancelled)));
        assert_eq!(writes, 1);
    }
}
