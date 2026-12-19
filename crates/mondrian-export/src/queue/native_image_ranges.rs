//! Two contiguous CPU ranges under one attempt. Only the queue owner can
//! yield, advance job progress, schedule file syncs or authorize publication.

use super::*;
use crate::preset::ImageSequenceFormat;
use mondrian_media::{PreviewDecodeSessionResidencyConfig, PreviewDecodeWorkerResources};
use std::{ffi::OsString, ops::Range, sync::mpsc, thread};

// The shortest qualified split amortizes two native session starts over 16 frames each.
pub(super) const MIN_FRAMES: u64 = 2 * 16;

/// A deferred pull must not execute an unexamined upstream effect at another
/// time. Require the first and only definition to consume raw media directly.
pub(super) fn direct_cpu_filter(closure: &PreparedExportVisualClosure) -> bool {
    use mondrian_effects::{EffectGraphNodeKind as Node, EffectRenderOp};

    let [root] = closure.nodes() else {
        return false;
    };
    let frame = root.evaluation();
    let [TimelineRenderPlanElement::Media(media)] = frame.plan().elements.as_slice() else {
        return false;
    };
    let graph = &media.effect_graph;
    let [stage] = graph.stage_bindings() else {
        return false;
    };
    let [id] = stage.emitted_nodes() else {
        return false;
    };
    let Some(Node::UnaryEffect { input, op } | Node::DomainEffect { input, op, .. }) =
        graph.graph().node(*id).map(|node| &node.kind)
    else {
        return false;
    };
    frame.temporal_batches().is_empty()
        && matches!(
            graph.graph().node(*input).map(|node| &node.kind),
            Some(Node::Source)
        )
        && matches!(op, EffectRenderOp::Custom { processor: Some(binding), .. }
            if binding.named_inputs().is_none() && binding.requires_input_service())
        && prepared_export_visual_closure_supports_cpu_float(closure)
}

pub(super) struct Plan {
    policy: service::ExportExecutionResourcePolicy,
    resources: PreviewDecodeWorkerResources,
}

impl Plan {
    pub(super) fn admit(
        session: &ExportVisualRenderSession,
        contract: ImageSequenceValidationContract,
        pixels: ExportFrameContract,
        observations: ExportRenderObservations<'_>,
    ) -> Option<Self> {
        if !session.direct_cpu_range
            || !session.heterogeneous_route_contracts.is_empty()
            || session.composite_scratch.has_sequential_render()
            || observations.broadcast_qc_profile.is_some()
            || !matches!(
                contract.format,
                ImageSequenceFormat::OpenExrFloat | ImageSequenceFormat::OpenExrHalf
            )
        {
            return None;
        }
        let peak = session.visual_diagnostics.independent_cpu_materialization_peak_bytes?;
        let packed = (contract.width as usize)
            .checked_mul(contract.height as usize)?
            .checked_mul(pixels.bytes_per_pixel())?;
        let policy = split_grant(session.resource_policy, peak, packed)?;
        let resources = PreviewDecodeWorkerResources::default();
        let residency = resources.session_residency_config();
        let capacity = residency
            .max_interactive_sessions_per_worker()
            .min(residency.max_playback_sessions_per_worker());
        // Each context also retains one still. Reserve the additional slot.
        if capacity < 3 {
            return None;
        }
        resources.reconfigure_session_residency(
            PreviewDecodeSessionResidencyConfig::from_family_resource_unit_budget(capacity - 1, 2),
        );
        Some(Self { policy, resources })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render(
        self,
        staging: &mut OwnedPublicationDirectory,
        contract: ImageSequenceValidationContract,
        timeline: &TimelineExportSnapshot,
        range: TimelineRenderRange,
        delivery: &ResolvedExportDeliveryContract,
        cancel: &ExecutionCancellationToken,
        gate: &service::ExportExecutionGate,
        report: &mut dyn FnMut(ExportProgress),
        report_diagnostics: &mut dyn FnMut(ExportJobDiagnostics),
        session: ExportVisualRenderSession,
        observations: ExportRenderObservations<'_>,
    ) -> JobExecutionResult {
        let generation = session.effect_execution_generation;
        let visual = session.prepared_visual.clone();
        let mut base = session.visual_diagnostics();
        drop(session);
        let directory = staging.path().to_owned();
        let total = range.total_frames;
        let mut rendered = 0;
        let mut snapshots = [(ExportJobColorDiagnostics::default(), 0); 2];
        let run = |owner: Owner| {
            let mut local = match ExportVisualRenderSession::for_execution_generation_with_resources(
                generation,
                self.policy,
                &visual,
                self.resources.clone(),
            ) {
                Ok(local) => local,
                Err(error) => return JobExecutionResult::Failed(error),
            };
            local.route_contracts_sealed = true;
            native_image_sink::with_native_image_sink(
                native_image_sink::NativeImageDestination {
                    directory: &directory,
                    frame_indices: owner.indices.clone(),
                    on_written: &mut |name| {
                        let _ = owner.events.send(Event::Written(name.to_owned()));
                    },
                },
                contract,
                export_frame_contract(delivery),
                cancel,
                local.composite_scratch.cpu_visual_execution_lease(),
                self.policy.image_encode_ahead_bytes,
                |sink| {
                    render_timeline_frames_with_sink(
                        timeline,
                        range,
                        contract.width,
                        contract.height,
                        contract.alpha_mode,
                        delivery,
                        cancel,
                        FrameSchedule::Independent(&owner),
                        &mut |_| {
                            let _ = owner.events.send(Event::Rendered);
                        },
                        &mut |d| {
                            let _ = owner.events.send(Event::Diagnostics(Box::new((
                                d.color,
                                d.visual.cpu_compatible_effect_checks,
                            ))));
                        },
                        &mut local,
                        observations,
                        sink,
                    )
                },
            )
        };
        base.independent_cpu_ranges = 2;
        let outcome = paired_ranges(total, gate, cancel, run, |slot, event| match event {
            Event::Written(name) => staging.schedule_file_sync(&name),
            Event::Rendered => {
                rendered += 1;
                report(frame_progress(rendered, total));
            }
            Event::Diagnostics(snapshot) => {
                snapshots[slot] = *snapshot;
                let [(mut color, a), (other, b)] = snapshots;
                merge_color(&mut color, other);
                let mut visual = base;
                visual.cpu_compatible_effect_checks =
                    base.cpu_compatible_effect_checks.saturating_add(a).saturating_add(b);
                report_diagnostics(ExportJobDiagnostics {
                    visual,
                    color,
                    audio: observations.initial_diagnostics.audio_analysis,
                    ..Default::default()
                });
            }
            Event::Ready => unreachable!(),
        });
        if matches!(outcome, JobExecutionResult::ReversibleWorkCompleted) && rendered != total {
            return JobExecutionResult::Failed("incomplete native image ranges".into());
        }
        outcome
    }
}

fn split_grant(
    mut p: service::ExportExecutionResourcePolicy,
    peak: u64,
    packed: usize,
) -> Option<service::ExportExecutionResourcePolicy> {
    let cpu = p.cpu_visual_execution;
    if cpu.worker_threads() < 4
        || p.effect_processor_instances < 2
        || p.cpu_color_processor_capacity < 2
    {
        return None;
    }
    // Off-time Source requests are discovered during Render. Fund a second
    // *full* effect working set from unused transient compositor capacity.
    let compositor = &mut p.cpu_composite_working_set;
    compositor.max_active_bytes = compositor
        .max_active_bytes
        .checked_sub(u64::try_from(p.effect_working_bytes).ok()?)?
        / 2;
    if peak > compositor.max_active_bytes {
        return None;
    }
    compositor.max_retained_scratch_bytes /= 2;
    p.image_encode_ahead_bytes = p.image_encode_ahead_bytes.checked_sub(packed)? / 2;
    // Each independent owner can use its share for processor callbacks.
    // with_worker_limit also preserves a tighter per-processor cap.
    p.cpu_visual_execution = cpu.with_worker_limit(cpu.worker_threads() / 2);
    p.visual_decoder_threads_per_session = (p.visual_decoder_threads_per_session / 2).max(1);
    p.opportunistic_gpu_acceleration = false;
    p.effect_cache_entries /= 2;
    p.effect_cache_bytes /= 2;
    p.effect_processor_instances /= 2;
    p.effect_processor_bytes /= 2;
    p.effect_gpu_plan_entries /= 2;
    p.effect_gpu_plan_bytes /= 2;
    p.temporal_working_source_bytes /= 2;
    p.cpu_color_processor_capacity /= 2;
    p.title_cache_entries /= 2;
    p.title_cache_bytes /= 2;
    Some(p)
}

fn merge_color(a: &mut ExportJobColorDiagnostics, b: ExportJobColorDiagnostics) {
    // Both ranges carry the same immutable asset issue summary. Count it once.
    a.diagnosed_frames = a.diagnosed_frames.saturating_add(b.diagnosed_frames);
    a.input_resolution_source_counts.accumulate(b.input_resolution_source_counts);
    a.stage_diagnostics.accumulate(b.stage_diagnostics);
    a.composite_diagnostics.accumulate(b.composite_diagnostics);
    a.record_export_output_boundary(
        b.gpu_output_attempts,
        b.gpu_output_cpu_fallbacks,
        b.gpu_output_fallback_reasons,
    );
    a.output_precision_failures =
        a.output_precision_failures.saturating_add(b.output_precision_failures);
    a.output_precision_failure_reasons = a
        .output_precision_failure_reasons
        .accumulate(b.output_precision_failure_reasons);
    a.output_transform_issues = a.output_transform_issues.saturating_add(b.output_transform_issues);
    a.output_transform_issue_reasons =
        a.output_transform_issue_reasons.accumulate(b.output_transform_issue_reasons);
}

enum Command {
    Render,
    Drain,
}
enum Event {
    Ready,
    Written(OsString),
    Rendered,
    Diagnostics(Box<(ExportJobColorDiagnostics, u64)>),
}

pub(super) struct Owner {
    pub(super) indices: Range<u64>,
    commands: mpsc::Receiver<Command>,
    events: mpsc::SyncSender<Event>,
}

impl Owner {
    pub(super) fn before_frame(
        &self,
        sink: &mut impl ExportFrameSink,
    ) -> Result<(), JobExecutionResult> {
        loop {
            self.events.send(Event::Ready).map_err(|_| JobExecutionResult::Cancelled)?;
            match self.commands.recv() {
                Ok(Command::Render) => return Ok(()),
                Ok(Command::Drain) => sink.drain()?,
                Err(_) => return Err(JobExecutionResult::Cancelled),
            }
        }
    }
}

struct Lane<'scope> {
    commands: mpsc::SyncSender<Command>,
    events: mpsc::Receiver<Event>,
    thread: thread::ScopedJoinHandle<'scope, JobExecutionResult>,
}

fn joined(handle: thread::ScopedJoinHandle<'_, JobExecutionResult>) -> JobExecutionResult {
    handle
        .join()
        .unwrap_or_else(|_| JobExecutionResult::Failed("native image range panicked".into()))
}

/// Wait until each live writer is between frames, or has drained its last
/// encode and retired. Never acknowledge a pause while a writer is busy.
fn settle(
    lanes: &mut [Option<Lane<'_>>],
    observe: &mut impl FnMut(usize, Event),
) -> Result<(), JobExecutionResult> {
    for (slot, lane) in lanes.iter_mut().enumerate() {
        let Some(active) = lane else { continue };
        loop {
            match active.events.recv() {
                Ok(Event::Ready) => break,
                Ok(event) => observe(slot, event),
                Err(_) => {
                    let outcome = joined(lane.take().unwrap().thread);
                    if !matches!(outcome, JobExecutionResult::ReversibleWorkCompleted) {
                        return Err(outcome);
                    }
                    break;
                }
            }
        }
    }
    Ok(())
}

fn paired_ranges(
    total: u64,
    gate: &service::ExportExecutionGate,
    cancel: &ExecutionCancellationToken,
    run: impl Fn(Owner) -> JobExecutionResult + Sync,
    mut observe: impl FnMut(usize, Event),
) -> JobExecutionResult {
    thread::scope(|scope| {
        let mut lanes = Vec::with_capacity(2);
        let run = &run;
        let result = (|| {
            for indices in [0..total / 2, total / 2..total] {
                let (commands, rx) = mpsc::sync_channel(1);
                let (tx, events) = mpsc::sync_channel(4);
                let owner = Owner { indices, commands: rx, events: tx };
                let thread = thread::Builder::new()
                    .name("mondrian-exr-range".into())
                    .spawn_scoped(scope, move || run(owner))
                    .map_err(|e| JobExecutionResult::Failed(e.to_string()))?;
                lanes.push(Some(Lane { commands, events, thread }));
            }
            loop {
                settle(&mut lanes, &mut observe)?;
                if lanes.iter().all(Option::is_none) {
                    return Ok(());
                }
                gate.wait_at_boundary_before_yield(ExportProgressPhase::Rendering, cancel, || {
                    for lane in lanes.iter().flatten() {
                        let _ = lane.commands.send(Command::Drain);
                    }
                    settle(&mut lanes, &mut observe)
                })?;
                for lane in lanes.iter().flatten() {
                    let _ = lane.commands.send(Command::Render);
                }
            }
        })();
        // Disconnect receivers too: a failing sibling may have stopped us
        // consuming events while another encoder was completing a write.
        for Lane { commands, events, thread } in lanes.into_iter().flatten() {
            drop((commands, events));
            let _ = joined(thread);
        }
        result.err().unwrap_or(JobExecutionResult::ReversibleWorkCompleted)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn an_odd_range_is_covered_once_and_both_owners_retire() {
        let gate = service::ExportExecutionGate::always_open_for_test();
        let cancel = ExecutionCancellationToken::new();
        let mut frames = Vec::new();
        let total = MIN_FRAMES + 1;
        let outcome = paired_ranges(
            total,
            &gate,
            &cancel,
            |owner| {
                for index in owner.indices.clone() {
                    owner.before_frame(&mut |_, _: &mut Vec<u8>| Ok(())).unwrap();
                    owner.events.send(Event::Written(index.to_string().into())).unwrap();
                }
                JobExecutionResult::ReversibleWorkCompleted
            },
            |slot, event| {
                if let Event::Written(name) = event {
                    let index = name.to_str().unwrap().parse::<u64>().unwrap();
                    assert_eq!(slot, usize::from(index >= total / 2));
                    frames.push(index);
                }
            },
        );
        assert!(matches!(
            outcome,
            JobExecutionResult::ReversibleWorkCompleted
        ));
        frames.sort_unstable();
        assert_eq!(frames, (0..total).collect::<Vec<_>>());
    }

    #[test]
    fn failure_and_cancellation_stop_both_owners_before_another_round() {
        for fail in [true, false] {
            let gate = service::ExportExecutionGate::always_open_for_test();
            let cancel = ExecutionCancellationToken::new();
            let retired = AtomicUsize::new(0);
            let issued = AtomicUsize::new(0);
            let outcome = paired_ranges(
                MIN_FRAMES,
                &gate,
                &cancel,
                |owner| {
                    let mut sink = |_, _: &mut Vec<u8>| Ok(());
                    let result = (|| {
                        owner.before_frame(&mut sink)?;
                        issued.fetch_add(1, Ordering::Relaxed);
                        if owner.indices.start == 0 {
                            if fail {
                                return Err(JobExecutionResult::Failed("frame failed".into()));
                            }
                            cancel.cancel();
                        }
                        owner.before_frame(&mut sink)
                    })();
                    retired.fetch_add(1, Ordering::Relaxed);
                    result.expect_err("no second frame after a failed or cancelled pair")
                },
                |_, _| unreachable!(),
            );
            assert_eq!(retired.load(Ordering::Relaxed), 2);
            assert_eq!(issued.load(Ordering::Relaxed), 2);
            if fail {
                assert!(
                    matches!(outcome, JobExecutionResult::Failed(error) if error == "frame failed")
                );
            } else {
                assert!(matches!(outcome, JobExecutionResult::Cancelled));
            }
        }
    }

    #[test]
    fn a_drain_must_finish_before_the_same_owner_can_resume() {
        struct Pending(bool);
        impl ExportFrameSink for Pending {
            fn write(&mut self, _: u64, _: &mut Vec<u8>) -> Result<(), JobExecutionResult> {
                unreachable!()
            }
            fn drain(&mut self) -> Result<(), JobExecutionResult> {
                assert!(self.0);
                self.0 = false;
                Ok(())
            }
        }
        let (tx, commands) = mpsc::sync_channel(2);
        let (events, rx) = mpsc::sync_channel(2);
        let owner = Owner { indices: 0..2, commands, events };
        tx.send(Command::Drain).unwrap();
        tx.send(Command::Render).unwrap();
        let mut pending = Pending(true);
        owner.before_frame(&mut pending).unwrap();
        assert!(!pending.0);
        assert!(matches!(rx.try_recv(), Ok(Event::Ready)));
        assert!(matches!(rx.try_recv(), Ok(Event::Ready)));
    }

    #[test]
    fn active_grants_include_two_full_effect_envelopes_and_the_extra_canvas() {
        let mut policy = service::ExportExecutionResourcePolicy {
            cpu_visual_execution: mondrian_renderer::TimelineCpuExecutionPolicy::new(7, 10),
            effect_processor_instances: 3,
            cpu_color_processor_capacity: 2,
            effect_working_bytes: 101,
            image_encode_ahead_bytes: 63,
            ..Default::default()
        };
        policy.cpu_composite_working_set.max_active_bytes = 201;
        let lane = split_grant(policy, 50, 21).unwrap();
        assert_eq!(lane.effect_working_bytes, policy.effect_working_bytes);
        assert_eq!(lane.cpu_composite_working_set.max_active_bytes, 50);
        assert_eq!(
            2 * lane.image_encode_ahead_bytes + 21,
            policy.image_encode_ahead_bytes
        );
        assert!(
            2 * lane.cpu_visual_execution.worker_threads()
                <= policy.cpu_visual_execution.worker_threads()
        );
        assert_eq!(
            lane.cpu_visual_execution,
            policy.cpu_visual_execution.with_worker_limit(3)
        );
        policy.cpu_visual_execution = policy
            .cpu_visual_execution
            .with_processor_thread_limit(std::num::NonZeroUsize::MIN);
        let restricted = split_grant(policy, 50, 21).unwrap();
        assert_eq!(
            restricted.cpu_visual_execution,
            policy.cpu_visual_execution.with_worker_limit(3)
        );
        assert!(split_grant(policy, 51, 21).is_none());
        assert!(split_grant(policy, 50, 64).is_none());
        policy.effect_working_bytes = 202;
        assert!(split_grant(policy, 1, 21).is_none());
    }
}
