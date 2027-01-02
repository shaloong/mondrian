//! Non-intrusive process-memory sampling for realtime acceptance runs.
//!
//! Native process-tree discovery may enumerate processes and query multiple
//! handles. It must never execute on the thread that advances transport,
//! submits Viewer work, or pumps an audio Adapter.

use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::Context;
use mondrian_platform::{ProcessMemoryProbe, ProcessMemoryProbeResult, SystemPlatformService};

const SAMPLE_INTERVAL: Duration = Duration::from_secs(1);

pub(crate) struct TimedProcessMemorySample {
    pub(crate) observed_at_us: u64,
    pub(crate) sample: ProcessMemoryProbeResult,
}

pub(crate) struct ProfessionalProcessMemorySampler {
    commands: mpsc::Sender<Command>,
    sample_receiver: mpsc::Receiver<TimedProcessMemorySample>,
    worker: Option<JoinHandle<()>>,
}

// Construction belongs to setup. Only the clock handoff runs inside the
// observation window. A dropped preparation sends Stop to the idle worker.
enum Command {
    Start(Instant),
    Stop,
}

pub(crate) struct PreparedProcessMemorySampler(ProfessionalProcessMemorySampler);

impl PreparedProcessMemorySampler {
    pub(crate) fn start(
        self,
        observation_origin: Instant,
    ) -> anyhow::Result<ProfessionalProcessMemorySampler> {
        self.0
            .commands
            .send(Command::Start(observation_origin))
            .context("activate playback process-memory evidence worker")?;
        Ok(self.0)
    }
}

impl ProfessionalProcessMemorySampler {
    pub(crate) fn prepare() -> anyhow::Result<PreparedProcessMemorySampler> {
        Self::prepare_with_probe(SAMPLE_INTERVAL, SystemPlatformService)
    }

    fn prepare_with_probe<P>(
        interval: Duration,
        probe: P,
    ) -> anyhow::Result<PreparedProcessMemorySampler>
    where
        P: ProcessMemoryProbe + 'static,
    {
        anyhow::ensure!(
            !interval.is_zero(),
            "process-memory sample interval must be positive"
        );
        let (commands, receiver) = mpsc::channel();
        let (sample_sender, sample_receiver) = mpsc::channel();
        let worker = std::thread::Builder::new()
            .name("playback-memory-evidence".to_owned())
            .spawn(move || {
                let Ok(Command::Start(observation_origin)) = receiver.recv() else {
                    return;
                };
                let mut next_sample_at = Instant::now();
                loop {
                    if receiver.try_recv().is_ok() {
                        break;
                    }
                    let sample_started = Instant::now();
                    let observed_at_us = sample_started
                        .saturating_duration_since(observation_origin)
                        .as_micros()
                        .min(u128::from(u64::MAX)) as u64;
                    if sample_sender
                        .send(TimedProcessMemorySample {
                            observed_at_us,
                            sample: probe.product_process_tree_memory(),
                        })
                        .is_err()
                    {
                        break;
                    }
                    // Skip missed intervals. A slow process-tree enumeration must
                    // not create an unbounded burst of catch-up work.
                    next_sample_at =
                        next_sample_at.checked_add(interval).unwrap_or_else(Instant::now);
                    let now = Instant::now();
                    if next_sample_at <= now {
                        next_sample_at = now.checked_add(interval).unwrap_or(now);
                    }
                    if !matches!(
                        receiver.recv_timeout(next_sample_at.saturating_duration_since(now)),
                        Err(mpsc::RecvTimeoutError::Timeout)
                    ) {
                        break;
                    }
                }
            })
            .context("start playback process-memory evidence worker")?;
        Ok(PreparedProcessMemorySampler(Self {
            commands,
            sample_receiver,
            worker: Some(worker),
        }))
    }

    pub(super) fn finish(mut self) -> anyhow::Result<Vec<TimedProcessMemorySample>> {
        self.stop_worker()?;
        Ok(self.sample_receiver.try_iter().collect())
    }

    #[cfg(feature = "validation")]
    /// Drain samples already completed by the native probe worker without
    /// blocking the realtime coordinator.
    pub(crate) fn drain_ready(&self) -> Vec<TimedProcessMemorySample> {
        self.sample_receiver.try_iter().collect()
    }

    fn stop_worker(&mut self) -> anyhow::Result<()> {
        let Some(worker) = self.worker.take() else {
            return Ok(());
        };
        let _ = self.commands.send(Command::Stop);
        worker
            .join()
            .map_err(|_| anyhow::anyhow!("playback process-memory evidence worker panicked"))
    }
}

impl Drop for ProfessionalProcessMemorySampler {
    fn drop(&mut self) {
        let _ = self.stop_worker();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use mondrian_platform::ProcessMemoryScope;

    use super::*;

    struct SlowProbe {
        caller: std::thread::ThreadId,
        observations: Arc<AtomicUsize>,
    }

    impl ProcessMemoryProbe for SlowProbe {
        fn process_memory(&self, scope: ProcessMemoryScope) -> ProcessMemoryProbeResult {
            assert_ne!(self.caller, std::thread::current().id());
            std::thread::sleep(Duration::from_millis(20));
            self.observations.fetch_add(1, Ordering::Relaxed);
            ProcessMemoryProbeResult::unsupported(scope, "test probe")
        }
    }

    #[test]
    fn preparation_can_be_retired_without_running_a_probe() {
        let observations = Arc::new(AtomicUsize::new(0));
        let prepared = ProfessionalProcessMemorySampler::prepare_with_probe(
            SAMPLE_INTERVAL,
            SlowProbe {
                caller: std::thread::current().id(),
                observations: Arc::clone(&observations),
            },
        )
        .unwrap();
        drop(prepared);
        assert_eq!(observations.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn slow_native_probe_runs_outside_the_realtime_caller() {
        let observations = Arc::new(AtomicUsize::new(0));
        let prepared = ProfessionalProcessMemorySampler::prepare_with_probe(
            Duration::from_millis(5),
            SlowProbe {
                caller: std::thread::current().id(),
                observations: Arc::clone(&observations),
            },
        )
        .expect("prepare sampler");
        let started = Instant::now();
        let sampler = prepared.start(started).expect("start sampler");
        assert!(started.elapsed() < Duration::from_millis(20));
        let deadline = started + Duration::from_secs(5);
        while observations.load(Ordering::Relaxed) == 0 {
            assert!(Instant::now() < deadline, "worker never sampled");
            std::thread::sleep(Duration::from_millis(1));
        }
        let samples = sampler.finish().expect("finish sampler");

        assert!(!samples.is_empty());
        assert_eq!(samples.len(), observations.load(Ordering::Relaxed));
    }
}
