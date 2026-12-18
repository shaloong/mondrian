//! Isolated benchmark of the production job/completion slots and dispatcher.
//!
//! The worker checks command order and returns a typed synthetic completion.
//! No PCM adapter, plugin, socket, device, native-main work or full processing
//! scope is measured. Timings are observations, never portable pass thresholds.

use super::*;
use crate::processor_isolation::{measure_host_allocations_for_test, protocol::CommandKind};
use std::time::Instant;

struct MainService {
    calls: usize,
    fail: bool,
}

impl IsolatedAudioProcessorMainRole for MainService {
    fn service_native_main_thread(&mut self) -> Result<(), AudioProcessorHostError> {
        self.calls += 1;
        if self.fail {
            return Err(failed("injected main service failure"));
        }
        Ok(())
    }

    fn finish_processing_scope(&mut self) -> Result<(), AudioProcessorHostError> {
        panic!("the slot benchmark does not own a complete native processing scope")
    }

    fn native_configuration_cohort(
        &self,
    ) -> Result<Option<super::super::NativeRequestCohort>, AudioProcessorHostError> {
        Ok(None)
    }

    fn pending_reprepare(
        &self,
    ) -> Result<Option<crate::NativeObservedRequest>, AudioProcessorHostError> {
        Ok(None)
    }
}

// A panic on either side must wake the peer before the enclosing scoped join.
struct CloseSlots<'a>(&'a NativeProcessingSlots);
impl Drop for CloseSlots<'_> {
    fn drop(&mut self) {
        self.0.jobs.close();
        self.0.completed.close();
        self.0.ready.close();
    }
}

fn roundtrip(
    dsp: &NativeDspDispatch<'_>,
    main: &mut MainService,
    ordinal: usize,
) -> Result<(), AudioProcessorHostError> {
    let command = WorkerCommand {
        transport_activity: None,
        kind: CommandKind::Process,
        start_sample: i64::try_from(ordinal).expect("bounded benchmark ordinal"),
        frames: [4, 64, 256][ordinal % 3],
        event_count: 0,
        note_count: 0,
    };
    assert_eq!(
        dsp.process(
            command,
            Some((main, Instant::now() + NATIVE_MAIN_SERVICE_INTERVAL))
        )?,
        (
            WorkerProcessCompletion { note_end_count: None, tail: None },
            None
        )
    );
    Ok(())
}

#[test]
fn native_pcm_ready_at_service_deadline_wins_and_stalled_job_retains_ownership() {
    let jobs = FixedSlot::new();
    let completed = FixedSlot::new();
    let dsp = NativeDspDispatch {
        jobs: &jobs,
        completed: &completed,
        inflight: AtomicBool::new(false),
        scheduling_entry: None,
    };
    let mut main = MainService { calls: 0, fail: true };
    let command = WorkerCommand {
        transport_activity: None,
        kind: CommandKind::Process,
        start_sample: 0,
        frames: 64,
        event_count: 0,
        note_count: 0,
    };
    // Model the DSP having replied by the first slot check. An expired
    // deadline makes both paths deterministic without sleeps or a race.
    let block = WorkerProcessCompletion { note_end_count: None, tail: None };
    completed
        .publish(Ok(NativeDspCompletion::Pcm { block, pending: None }))
        .unwrap();
    assert_eq!(
        dsp.process(command, Some((&mut main, Instant::now()))).unwrap(),
        (block, None),
    );
    assert_eq!(main.calls, 0);
    assert!(matches!(jobs.take().unwrap(), NativeDspJob::Pcm(_)));
    assert!(!dsp.inflight.load(Ordering::Acquire));

    assert!(dsp.process(command, Some((&mut main, Instant::now()))).is_err());
    assert_eq!(main.calls, 1);
    assert!(matches!(jobs.take().unwrap(), NativeDspJob::Pcm(_)));
    assert!(dsp.inflight.load(Ordering::Acquire));
    assert!(
        dsp.observe_pending().is_err(),
        "only teardown can retire the failed job"
    );
}

fn percentile(sorted: &[u128], percent: usize) -> u128 {
    sorted[(sorted.len() * percent).div_ceil(100) - 1]
}

#[test]
#[ignore = "manual scheduling baseline; run alone on an idle host with --exact --ignored --show-output"]
fn native_dsp_handoff_baseline() {
    const WARMUP: usize = 512;
    const SAMPLES: usize = 10_000;
    for mode in [AudioProcessingMode::Offline, AudioProcessingMode::Realtime] {
        for round in 0..3 {
            let slots = NativeProcessingSlots {
                jobs: FixedSlot::new(),
                completed: FixedSlot::new(),
                ready: FixedSlot::new(),
            };
            // Allocate observations before either timed/allocator scope.
            let mut timings = vec![0_u128; SAMPLES];
            let (entry, exit, main_allocations, dsp_allocations, service_calls) =
                std::thread::scope(|scope| {
                    let cleanup = CloseSlots(&slots);
                    let task = scope.spawn(|| {
                        let _cleanup = CloseSlots(&slots);
                        let schedule = match mode {
                            AudioProcessingMode::Offline => None,
                            AudioProcessingMode::Realtime => Some(
                                RealtimeAudioThreadLease::enter(RealtimeAudioThreadRole::NativeDsp)
                                    .expect("actual benchmark DSP scheduling entry"),
                            ),
                        };
                        slots
                            .ready
                            .publish(Ok(schedule
                                .as_ref()
                                .map(RealtimeAudioThreadLease::evidence)))
                            .expect("real slot readiness");
                        let ((), allocations) = measure_host_allocations_for_test(|| {
                            for ordinal in 0..WARMUP + SAMPLES {
                                let NativeDspJob::Pcm(command) =
                                    slots.jobs.take().expect("one actual job")
                                else {
                                    panic!("PCM-only benchmark cannot accept a control flush");
                                };
                                assert_eq!(command.start_sample, ordinal as i64);
                                assert_eq!(command.frames, [4, 64, 256][ordinal % 3]);
                                slots
                                    .completed
                                    .publish(Ok(NativeDspCompletion::Pcm {
                                        block: WorkerProcessCompletion {
                                            note_end_count: None,
                                            tail: None,
                                        },
                                        pending: None,
                                    }))
                                    .expect("one typed completion per job");
                            }
                            assert!(slots
                                .jobs
                                .receive_until_closed()
                                .expect("owner closes after the final completion is consumed")
                                .is_none());
                        });
                        let exit = schedule.map(|lease| lease.finish().expect("same-thread exit"));
                        (exit, allocations)
                    });
                    let entry = slots.ready.take().expect("actual readiness").expect("entry");
                    let dsp = NativeDspDispatch {
                        jobs: &slots.jobs,
                        completed: &slots.completed,
                        inflight: AtomicBool::new(false),
                        scheduling_entry: entry,
                    };
                    let mut main = MainService { calls: 0, fail: false };
                    for ordinal in 0..WARMUP {
                        roundtrip(&dsp, &mut main, ordinal).expect("untimed warmup");
                    }
                    let ((), allocations) = measure_host_allocations_for_test(|| {
                        for (index, elapsed) in timings.iter_mut().enumerate() {
                            let begin = Instant::now();
                            roundtrip(&dsp, &mut main, WARMUP + index).expect("measured handoff");
                            *elapsed = begin.elapsed().as_nanos();
                        }
                    });
                    slots.jobs.close();
                    let (exit, dsp_allocations) = task.join().expect("original DSP joined");
                    assert!(!dsp.inflight.load(Ordering::Acquire));
                    drop(cleanup);
                    (entry, exit, allocations, dsp_allocations, main.calls)
                });
            assert_eq!(entry, exit.map(|value| value.registration()));
            assert_eq!(entry.is_some(), mode == AudioProcessingMode::Realtime);
            assert_eq!(main_allocations, [0; 4], "measured Rust main allocations");
            assert_eq!(
                dsp_allocations, [0; 4],
                "Rust DSP allocations including warmup"
            );
            let total = timings.iter().sum::<u128>();
            timings.sort_unstable();
            println!(
                "native DSP handoff baseline: {}",
                serde_json::json!({
                    "mode":format!("{mode:?}"), "round":round, "warmup":WARMUP,
                    "samples":SAMPLES, "mean_ns":total / SAMPLES as u128,
                    "p50_ns":percentile(&timings,50), "p95_ns":percentile(&timings,95),
                    "p99_ns":percentile(&timings,99), "max_ns":timings[SAMPLES-1],
                    "main_allocations":main_allocations, "dsp_allocations":dsp_allocations,
                    "main_service_calls":service_calls,
                    "scheduling":entry.map(|value|format!("{:?}",value.scheduling())),
                    "scope":"slots+dispatch only; synthetic completion; no PCM/plugin/IPC/device/RT qualification"
                })
            );
        }
    }
}
