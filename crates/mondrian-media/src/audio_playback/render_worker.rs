use super::*;

pub(super) fn spawn_render_worker(
    worker_queue: Arc<RenderWorkQueue>,
    completion_tx: mpsc::Sender<RenderCompletion>,
    terminal: Arc<AtomicU8>,
) -> io::Result<JoinHandle<()>> {
    // Startup is ordinary control work, never a per-window/physical callback
    // allocation. The parent cannot enqueue PCM before native admission succeeds.
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), AudioThreadSchedulingError>>(1);
    let owner_queue = Arc::clone(&worker_queue);
    let worker = thread::Builder::new()
        .name("mondrian-audio-render".to_owned())
        .stack_size(AUDIO_PLAYBACK_PRODUCER_STACK_BYTES)
        .spawn(move || {
            // Use the same physical scope contract as native DSP. POSIX
            // evidence explicitly reports inherited policy, never MMCSS/boost.
            #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
            let scheduling =
                match RealtimeAudioThreadLease::enter(RealtimeAudioThreadRole::PlaybackProducer) {
                    Ok(lease) => Some(lease),
                    Err(error) => {
                        *worker_queue.scheduling.lock() =
                            AudioPlaybackProducerScheduling::Refused(error);
                        let _ = ready_tx.send(Err(error));
                        terminal.store(
                            RENDER_WORKER_TERMINAL_SCHEDULING_UNCONFIRMED,
                            AtomicOrdering::Release,
                        );
                        return;
                    }
                };
            #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
            let scheduling: Option<RealtimeAudioThreadLease> = None;
            *worker_queue.scheduling.lock() = match &scheduling {
                Some(lease) => AudioPlaybackProducerScheduling::Active(lease.evidence()),
                None => AudioPlaybackProducerScheduling::OrdinaryPlatform {
                    platform: std::env::consts::OS,
                },
            };
            // A lost startup owner must not leave a producer blocked forever.
            let startup_received = ready_tx.send(Ok(())).is_ok();
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if startup_received {
                    run_render_worker(&worker_queue, &completion_tx)
                } else {
                    RENDER_WORKER_TERMINAL_NORMAL
                }
            }));
            let restored = scheduling.map(RealtimeAudioThreadLease::finish).transpose();
            let restoration_confirmed = restored.is_ok();
            *worker_queue.scheduling.lock() = match restored {
                Ok(Some(evidence)) => AudioPlaybackProducerScheduling::Restored(evidence),
                Ok(None) => AudioPlaybackProducerScheduling::OrdinaryPlatform {
                    platform: std::env::consts::OS,
                },
                Err(error) => AudioPlaybackProducerScheduling::Refused(error),
            };
            let terminal_outcome = match outcome {
                Ok(RENDER_WORKER_TERMINAL_NORMAL) if !restoration_confirmed => {
                    RENDER_WORKER_TERMINAL_SCHEDULING_UNCONFIRMED
                }
                Ok(terminal_outcome) => terminal_outcome,
                Err(payload) => {
                    if dispose_canonical_or_abandon_opaque_panic_payload(payload) {
                        RENDER_WORKER_TERMINAL_OPAQUE_PANIC_ABANDONED
                    } else {
                        RENDER_WORKER_TERMINAL_PANICKED
                    }
                }
            };
            terminal.store(terminal_outcome, AtomicOrdering::Release);
        })?;
    match ready_rx.recv() {
        Ok(Ok(())) => Ok(worker),
        Ok(Err(error)) => {
            // A partial admission failure may leave the OS state unconfirmed;
            // this dedicated owner thread exits and is joined before refusal.
            owner_queue.stop();
            if let Err(payload) = worker.join() {
                let _ = dispose_canonical_or_abandon_opaque_panic_payload(payload);
            }
            Err(io::Error::other(error))
        }
        Err(_) => {
            owner_queue.stop();
            if let Err(payload) = worker.join() {
                let _ = dispose_canonical_or_abandon_opaque_panic_payload(payload);
            }
            Err(io::Error::from(io::ErrorKind::BrokenPipe))
        }
    }
}

pub(super) fn spawn_render_owner_retirement_worker(
    queue: Arc<RenderOwnerRetirementQueue>,
    tracker: Arc<ForeignOwnerRetirementTracker>,
    terminal: Arc<AtomicU8>,
    lane: RenderOwnerRetirementLane,
) -> io::Result<JoinHandle<()>> {
    thread::Builder::new().name(lane.thread_name().to_owned()).spawn(move || {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run_render_owner_retirement_worker(&queue, &tracker, lane)
        }));
        let terminal_outcome = match outcome {
            Ok(()) => RENDER_WORKER_TERMINAL_NORMAL,
            Err(payload) => {
                let opaque = dispose_canonical_or_abandon_opaque_panic_payload(payload);
                queue.mark_faulted();
                if opaque {
                    RENDER_WORKER_TERMINAL_OPAQUE_PANIC_ABANDONED
                } else {
                    RENDER_WORKER_TERMINAL_PANICKED
                }
            }
        };
        terminal.store(terminal_outcome, AtomicOrdering::Release);
    })
}

pub(super) fn stop_initial_retirement_workers(
    queue: &RenderOwnerRetirementQueue,
    workers: Vec<RenderOwnerRetirementWorker>,
) {
    queue.stop();
    // Called only by the constructor, which owns both handles.
    for worker in workers {
        if let Err(payload) = worker.handle.join() {
            let _ = dispose_canonical_or_abandon_opaque_panic_payload(payload);
        }
    }
}

#[cfg(test)]
pub(super) fn supervise_render_worker(terminal: &AtomicU8, work: impl FnOnce()) {
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
    let terminal_outcome = match outcome {
        Ok(()) => RENDER_WORKER_TERMINAL_NORMAL,
        Err(payload) => {
            if dispose_canonical_or_abandon_opaque_panic_payload(payload) {
                RENDER_WORKER_TERMINAL_OPAQUE_PANIC_ABANDONED
            } else {
                RENDER_WORKER_TERMINAL_PANICKED
            }
        }
    };
    terminal.store(terminal_outcome, AtomicOrdering::Release);
}

pub(super) fn retire_render_completion(
    completion: RenderCompletion,
    queue: &RenderOwnerRetirementQueue,
    tracker: &ForeignOwnerRetirementTracker,
) {
    // Exhaustively separate actual foreign Work from host-owned completion
    // data. New variants or local payload fields require this boundary review.
    // Pure PCM/DTO storage must not consume foreign retirement capacity.
    let work = match completion {
        RenderCompletion::NativeAuthorTerminalBatch(completion) => {
            completion.retire_parked();
            None
        }
        RenderCompletion::NativeReprepare(completion) => {
            drop(completion);
            None
        }
        RenderCompletion::NativeAuthorHandoff(completion) => {
            completion.into_retired_work().map(RenderWork::NativeAuthorHandoff)
        }
        RenderCompletion::Pcm(PcmRenderCompletion {
            generation,
            renderer_id,
            request,
            allow_window_silence,
            result,
        }) => {
            match result {
                RenderCompletionResult::Rendered(AudioBuffer {
                    samples,
                    sample_rate,
                    channel_layout,
                }) => drop((
                    generation,
                    renderer_id,
                    request,
                    allow_window_silence,
                    samples,
                    sample_rate,
                    channel_layout,
                )),
                RenderCompletionResult::DeferredForNativeAuthor { target, .. } => drop((
                    generation,
                    renderer_id,
                    request,
                    allow_window_silence,
                    target,
                )),
                RenderCompletionResult::DeferredForReprepare(notice) => drop((
                    generation,
                    renderer_id,
                    request,
                    allow_window_silence,
                    RenderCompletionResult::DeferredForReprepare(notice),
                )),
                RenderCompletionResult::DeferredForEditorCleanup(target) => drop((
                    generation,
                    renderer_id,
                    request,
                    allow_window_silence,
                    RenderCompletionResult::DeferredForEditorCleanup(target),
                )),
                RenderCompletionResult::Failed(detail) => drop((
                    generation,
                    renderer_id,
                    request,
                    allow_window_silence,
                    detail,
                )),
            }
            None
        }
        RenderCompletion::NativeParameterQuery(completion) => {
            drop(completion);
            None
        }
        RenderCompletion::NativeEditor(completion) => {
            drop(completion);
            None
        }
        RenderCompletion::NativeObservations {
            generation,
            renderer_id,
            installation_generation,
            result,
        } => {
            match result {
                NativeObservationCompletion::SourceClosed(result) => {
                    if let Err(error) = result {
                        enqueue_retired_render_owners(
                            queue,
                            tracker,
                            RetiredRenderOwners {
                                pending: VecDeque::new(),
                                renderers: VecDeque::new(),
                                errors: VecDeque::from([error]),
                                native_author_requests: VecDeque::new(),
                            },
                        );
                    }
                }
                NativeObservationCompletion::Observed(batch) => {
                    drop((generation, renderer_id, installation_generation, batch));
                }
                NativeObservationCompletion::PortNames { observation, .. } => drop(observation),
                NativeObservationCompletion::Refused(refusal) => drop((
                    generation,
                    renderer_id,
                    installation_generation,
                    NativeObservationCompletion::Refused(refusal),
                )),
            }
            None
        }
        RenderCompletion::NativeOwnerBindings {
            generation,
            renderer_id,
            installation_generation,
            status,
        } => {
            drop(RenderCompletion::NativeOwnerBindings {
                generation,
                renderer_id,
                installation_generation,
                status,
            });
            None
        }
    };
    if let Some(work) = work {
        enqueue_retired_render_owners(
            queue,
            tracker,
            RetiredRenderOwners {
                pending: VecDeque::from([work]),
                renderers: VecDeque::new(),
                errors: VecDeque::new(),
                native_author_requests: VecDeque::new(),
            },
        );
    }
}

pub(super) fn publish_render_completion(
    sender: &mpsc::Sender<RenderCompletion>,
    completion: RenderCompletion,
    queue: &RenderWorkQueue,
) -> bool {
    // Use stop's original lock. A successful send is entirely before stop;
    // no late producer can refill the receiver after shutdown's drain.
    // No payload is destroyed or provider code invoked under this guard.
    let pcm = matches!(&completion, RenderCompletion::Pcm(_));
    let mut wake = None;
    let retired = {
        let state = queue.state.lock();
        if state.stopped {
            Some(completion)
        } else {
            match sender.send(completion) {
                Ok(()) => {
                    #[cfg(test)]
                    queue.completion_publications.fetch_add(1, AtomicOrdering::Release);
                    if pcm {
                        wake = state.pcm_completion_wake.upgrade();
                    }
                    None
                }
                Err(error) => Some(error.0),
            }
        }
    };
    if let Some(completion) = retired {
        retire_render_completion(
            completion,
            &queue.retirement_queue,
            &queue.retirement_tracker,
        );
        false
    } else {
        if let Some(signal) = wake.and_then(|wake| wake.0.upgrade()) {
            signal.publish();
        }
        true
    }
}

fn run_render_worker(
    worker_queue: &RenderWorkQueue,
    completion_tx: &mpsc::Sender<RenderCompletion>,
) -> u8 {
    let mut pending_editor: Option<(Box<NativeEditorWork>, std::time::Instant)> = None;
    loop {
        let polling;
        let work = if let Some((editor, next_poll)) = pending_editor.as_ref() {
            if let Some(pcm) =
                worker_queue.pop_pcm_during_editor_open(editor.renderer_id, *next_poll)
            {
                polling = false;
                pcm
            } else {
                polling = true;
                RenderWork::NativeEditor(pending_editor.take().expect("pending editor").0)
            }
        } else {
            polling = false;
            let Some(work) = worker_queue.pop() else {
                break;
            };
            work
        };
        let work = match work {
            RenderWork::Pcm(work) => work,
            RenderWork::NativeReprepare(mut work) => {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    native_reprepare::execute(&mut work)
                }));
                match result {
                    Ok(execution) => {
                        if let Some(completion) =
                            native_reprepare::complete(work, execution, worker_queue)
                            && !publish_render_completion(
                                completion_tx,
                                RenderCompletion::NativeReprepare(completion),
                                worker_queue,
                            )
                        {
                            break;
                        }
                    }
                    Err(payload) => {
                        work.terminal();
                        enqueue_retired_render_owners(
                            &worker_queue.retirement_queue,
                            &worker_queue.retirement_tracker,
                            RetiredRenderOwners {
                                pending: VecDeque::from([RenderWork::NativeReprepare(work)]),
                                ..Default::default()
                            },
                        );
                        return if dispose_canonical_or_abandon_opaque_panic_payload(payload) {
                            RENDER_WORKER_TERMINAL_OPAQUE_PANIC_ABANDONED
                        } else {
                            RENDER_WORKER_TERMINAL_PANICKED
                        };
                    }
                }
                continue;
            }
            RenderWork::NativeAuthorHandoff(work) => {
                if work.continuation.is_some() {
                    match author_batch::run(work, worker_queue, completion_tx) {
                        author_batch::RunOutcome::Continue => continue,
                        author_batch::RunOutcome::Stopped => return RENDER_WORKER_TERMINAL_NORMAL,
                        author_batch::RunOutcome::Panicked(true) => {
                            return RENDER_WORKER_TERMINAL_OPAQUE_PANIC_ABANDONED
                        }
                        author_batch::RunOutcome::Panicked(false) => {
                            return RENDER_WORKER_TERMINAL_PANICKED
                        }
                    }
                }
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    native_author::execute_native_author_handoff(&work)
                }));
                let completion = match result {
                    Ok(execution) => {
                        native_author::complete_native_author_handoff(work, execution, worker_queue)
                    }
                    Err(payload) => {
                        enqueue_retired_render_owners(
                            &worker_queue.retirement_queue,
                            &worker_queue.retirement_tracker,
                            RetiredRenderOwners {
                                pending: VecDeque::from([RenderWork::NativeAuthorHandoff(work)]),
                                renderers: VecDeque::new(),
                                errors: VecDeque::new(),
                                native_author_requests: VecDeque::new(),
                            },
                        );
                        return if dispose_canonical_or_abandon_opaque_panic_payload(payload) {
                            RENDER_WORKER_TERMINAL_OPAQUE_PANIC_ABANDONED
                        } else {
                            RENDER_WORKER_TERMINAL_PANICKED
                        };
                    }
                };
                if !publish_render_completion(
                    completion_tx,
                    RenderCompletion::NativeAuthorHandoff(Box::new(completion)),
                    worker_queue,
                ) {
                    break;
                }
                continue;
            }
            RenderWork::NativeParameterQuery(work) => {
                use mondrian_core::{
                    NativeAudioParameterQueryOutcome as Out,
                    NativeAudioParameterQueryRefusal as Refusal,
                };
                use AudioNativeParameterQueryCompletion as Completion;
                let NativeParameterQueryWork {
                    ticket,
                    generation,
                    renderer_id,
                    renderer,
                    claim,
                    cancellation,
                    query,
                } = *work;
                let installed_generation = claim.generation();
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    if cancellation.is_canceled() {
                        return Err(mondrian_core::MondrianError::Cancelled);
                    }
                    let Some(verifier) = renderer.owner_installation_verifier() else {
                        return Ok(Out::Refused(Refusal::UnsupportedAdapter));
                    };
                    if verifier.validate(&claim).is_err() {
                        return Ok(Out::Refused(Refusal::OwnerChanged));
                    }
                    let outcome = renderer.query_native_parameter(&query, &cancellation)?;
                    if cancellation.is_canceled() {
                        return Err(mondrian_core::MondrianError::Cancelled);
                    }
                    if verifier.validate(&claim).is_err() {
                        return Ok(Out::Refused(Refusal::OwnerChanged));
                    }
                    Ok(outcome)
                }));
                let completion = match result {
                    Ok(Ok(outcome)) => Completion::Completed(outcome),
                    Ok(Err(mondrian_core::MondrianError::Cancelled)) => Completion::Cancelled,
                    Ok(Err(error)) => {
                        enqueue_retired_render_owners(
                            &worker_queue.retirement_queue,
                            &worker_queue.retirement_tracker,
                            RetiredRenderOwners {
                                pending: VecDeque::new(),
                                renderers: VecDeque::new(),
                                errors: VecDeque::from([error]),
                                native_author_requests: VecDeque::new(),
                            },
                        );
                        Completion::Completed(Out::Refused(Refusal::Unavailable))
                    }
                    Err(payload) => {
                        enqueue_retired_render_owners(
                            &worker_queue.retirement_queue,
                            &worker_queue.retirement_tracker,
                            RetiredRenderOwners {
                                pending: VecDeque::new(),
                                renderers: VecDeque::from([renderer]),
                                errors: VecDeque::new(),
                                native_author_requests: VecDeque::new(),
                            },
                        );
                        return if dispose_canonical_or_abandon_opaque_panic_payload(payload) {
                            RENDER_WORKER_TERMINAL_OPAQUE_PANIC_ABANDONED
                        } else {
                            RENDER_WORKER_TERMINAL_PANICKED
                        };
                    }
                };
                // Retire only this temporary work alias via the original queue;
                // ordinary cancellation never removes the installed Source.
                enqueue_retired_render_owners(
                    &worker_queue.retirement_queue,
                    &worker_queue.retirement_tracker,
                    RetiredRenderOwners {
                        pending: VecDeque::new(),
                        renderers: VecDeque::from([renderer]),
                        errors: VecDeque::new(),
                        native_author_requests: VecDeque::new(),
                    },
                );
                if !publish_render_completion(
                    completion_tx,
                    RenderCompletion::NativeParameterQuery(Box::new(
                        NativeParameterQueryCompletion {
                            ticket,
                            generation,
                            renderer_id,
                            installed_generation,
                            cancellation,
                            query,
                            completion,
                        },
                    )),
                    worker_queue,
                ) {
                    break;
                }
                continue;
            }
            RenderWork::NativeEditor(work) => {
                use mondrian_core::{
                    NativeAudioEditorControlOutcome as Outcome,
                    NativeAudioEditorControlRefusal as Refusal,
                };
                let NativeEditorWork { renderer, claim, cancellation, intent, .. } = &*work;
                let retained_close = matches!(
                    intent,
                    mondrian_core::NativeAudioEditorControlIntent::Close { .. }
                );
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    if polling {
                        if worker_queue.state.lock().stopped {
                            let stopped = ExecutionCancellationToken::new();
                            stopped.cancel();
                            return renderer.poll_native_editor_control(&stopped);
                        }
                        return renderer.poll_native_editor_control(cancellation);
                    }
                    if cancellation.is_canceled() {
                        return Ok(Some(Outcome::Refused(Refusal::Cancelled)));
                    }
                    let Some(verifier) = renderer.owner_installation_verifier() else {
                        return Ok(Some(Outcome::Refused(Refusal::UnsupportedAdapter)));
                    };
                    if !retained_close && verifier.validate(claim).is_err() {
                        return Ok(Some(Outcome::Refused(Refusal::OwnerChanged)));
                    }
                    renderer.begin_native_editor_control(intent.clone(), cancellation)
                }));
                let outcome = match result {
                    Ok(Ok(None)) => {
                        pending_editor = Some((
                            work,
                            std::time::Instant::now() + std::time::Duration::from_millis(4),
                        ));
                        continue;
                    }
                    Ok(Ok(Some(outcome))) => outcome,
                    Ok(Err(error)) => {
                        enqueue_retired_render_owners(
                            &worker_queue.retirement_queue,
                            &worker_queue.retirement_tracker,
                            RetiredRenderOwners {
                                pending: VecDeque::new(),
                                renderers: VecDeque::new(),
                                errors: VecDeque::from([error]),
                                native_author_requests: VecDeque::new(),
                            },
                        );
                        Outcome::Refused(Refusal::ProcessorRejected)
                    }
                    Err(payload) => {
                        let NativeEditorWork { renderer, .. } = *work;
                        enqueue_retired_render_owners(
                            &worker_queue.retirement_queue,
                            &worker_queue.retirement_tracker,
                            RetiredRenderOwners {
                                pending: VecDeque::new(),
                                renderers: VecDeque::from([renderer]),
                                errors: VecDeque::new(),
                                native_author_requests: VecDeque::new(),
                            },
                        );
                        return if dispose_canonical_or_abandon_opaque_panic_payload(payload) {
                            RENDER_WORKER_TERMINAL_OPAQUE_PANIC_ABANDONED
                        } else {
                            RENDER_WORKER_TERMINAL_PANICKED
                        };
                    }
                };
                let NativeEditorWork { renderer_id, renderer, claim, cancellation, intent } = *work;
                enqueue_retired_render_owners(
                    &worker_queue.retirement_queue,
                    &worker_queue.retirement_tracker,
                    RetiredRenderOwners {
                        pending: VecDeque::new(),
                        renderers: VecDeque::from([renderer]),
                        errors: VecDeque::new(),
                        native_author_requests: VecDeque::new(),
                    },
                );
                if !publish_render_completion(
                    completion_tx,
                    RenderCompletion::NativeEditor(Box::new(NativeEditorCompletion {
                        renderer_id,
                        cancellation,
                        claim,
                        intent,
                        outcome,
                    })),
                    worker_queue,
                ) {
                    break;
                }
                continue;
            }
            RenderWork::NativeObservations(work) => {
                let NativeObservationWork {
                    generation,
                    renderer_id,
                    renderer,
                    cancellation,
                    installation_generation,
                    operation,
                } = work;
                let label_locator = match &operation {
                    NativeObservationOperation::PortNames(query) => Some(query.locator),
                    _ => None,
                };
                let observed =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match operation {
                        NativeObservationOperation::SourceClosed(ticket) => {
                            Ok(NativeObservationCompletion::SourceClosed(
                                source_close::execute(&renderer, &ticket, &cancellation),
                            ))
                        }
                        _ if cancellation.is_canceled() => {
                            Ok(NativeObservationCompletion::Refused(
                                AudioNativeObservationPollRefusal::Cancelled,
                            ))
                        }
                        NativeObservationOperation::PortNames(query) => renderer
                            .query_native_port_names(*query, &cancellation)
                            .map(|observation| NativeObservationCompletion::PortNames {
                                locator: query.locator,
                                observation: observation.map(Box::new),
                            }),
                        NativeObservationOperation::Poll(priority) => renderer
                            .poll_native_observations(priority.as_deref(), &cancellation)
                            .map(|batch| {
                                NativeObservationCompletion::Observed(batch.and_then(|batch| {
                                    (!batch.is_empty_complete()).then(|| Box::new(batch))
                                }))
                            }),
                    }));
                let result = match observed {
                    Ok(Ok(result)) => result,
                    Ok(Err(error)) => {
                        enqueue_retired_render_owners(
                            &worker_queue.retirement_queue,
                            &worker_queue.retirement_tracker,
                            RetiredRenderOwners {
                                pending: VecDeque::new(),
                                renderers: VecDeque::new(),
                                errors: VecDeque::from([error]),
                                native_author_requests: VecDeque::new(),
                            },
                        );
                        match label_locator {
                            Some(locator) => NativeObservationCompletion::PortNames {
                                locator,
                                observation: None,
                            },
                            None => NativeObservationCompletion::Refused(
                                AudioNativeObservationPollRefusal::ProcessorRejected,
                            ),
                        }
                    }
                    Err(payload) => {
                        enqueue_retired_render_owners(
                            &worker_queue.retirement_queue,
                            &worker_queue.retirement_tracker,
                            RetiredRenderOwners {
                                pending: VecDeque::new(),
                                renderers: VecDeque::from([renderer]),
                                errors: VecDeque::new(),
                                native_author_requests: VecDeque::new(),
                            },
                        );
                        return if dispose_canonical_or_abandon_opaque_panic_payload(payload) {
                            RENDER_WORKER_TERMINAL_OPAQUE_PANIC_ABANDONED
                        } else {
                            RENDER_WORKER_TERMINAL_PANICKED
                        };
                    }
                };
                enqueue_retired_render_owners(
                    &worker_queue.retirement_queue,
                    &worker_queue.retirement_tracker,
                    RetiredRenderOwners {
                        pending: VecDeque::new(),
                        renderers: VecDeque::from([renderer]),
                        errors: VecDeque::new(),
                        native_author_requests: VecDeque::new(),
                    },
                );
                if !publish_render_completion(
                    completion_tx,
                    RenderCompletion::NativeObservations {
                        generation,
                        renderer_id,
                        installation_generation,
                        result,
                    },
                    worker_queue,
                ) {
                    break;
                }
                continue;
            }
            RenderWork::NativeOwnerBindings(work) => {
                let NativeOwnerBindingWork {
                    generation,
                    renderer_id,
                    renderer,
                    claim,
                    verifier,
                    cancellation,
                } = work;
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    if cancellation.is_canceled() {
                        return Ok(AudioPcmNativeOwnerBindingStatus::Unavailable(
                            AudioPcmNativeOwnerBindingRefusal::Cancelled,
                        ));
                    }
                    if verifier.validate(&claim).is_err() {
                        return Ok(AudioPcmNativeOwnerBindingStatus::Unavailable(
                            AudioPcmNativeOwnerBindingRefusal::Superseded,
                        ));
                    }
                    renderer.install_native_owner_bindings(&claim, &cancellation)
                }));
                let status = match result {
                    Ok(Ok(status)) => {
                        if cancellation.is_canceled() {
                            AudioPcmNativeOwnerBindingStatus::Unavailable(
                                AudioPcmNativeOwnerBindingRefusal::Cancelled,
                            )
                        } else if verifier.validate(&claim).is_err() {
                            AudioPcmNativeOwnerBindingStatus::Unavailable(
                                AudioPcmNativeOwnerBindingRefusal::Superseded,
                            )
                        } else {
                            status
                        }
                    }
                    Ok(Err(error)) => {
                        enqueue_retired_render_owners(
                            &worker_queue.retirement_queue,
                            &worker_queue.retirement_tracker,
                            RetiredRenderOwners {
                                pending: VecDeque::new(),
                                renderers: VecDeque::new(),
                                errors: VecDeque::from([error]),
                                native_author_requests: VecDeque::new(),
                            },
                        );
                        AudioPcmNativeOwnerBindingStatus::Unavailable(
                            AudioPcmNativeOwnerBindingRefusal::ProcessorRejected,
                        )
                    }
                    Err(payload) => {
                        enqueue_retired_render_owners(
                            &worker_queue.retirement_queue,
                            &worker_queue.retirement_tracker,
                            RetiredRenderOwners {
                                pending: VecDeque::new(),
                                renderers: VecDeque::from([renderer]),
                                errors: VecDeque::new(),
                                native_author_requests: VecDeque::new(),
                            },
                        );
                        return if dispose_canonical_or_abandon_opaque_panic_payload(payload) {
                            RENDER_WORKER_TERMINAL_OPAQUE_PANIC_ABANDONED
                        } else {
                            RENDER_WORKER_TERMINAL_PANICKED
                        };
                    }
                };
                enqueue_retired_render_owners(
                    &worker_queue.retirement_queue,
                    &worker_queue.retirement_tracker,
                    RetiredRenderOwners {
                        pending: VecDeque::new(),
                        renderers: VecDeque::from([renderer]),
                        errors: VecDeque::new(),
                        native_author_requests: VecDeque::new(),
                    },
                );
                if !publish_render_completion(
                    completion_tx,
                    RenderCompletion::NativeOwnerBindings {
                        generation,
                        renderer_id,
                        installation_generation: claim.generation(),
                        status,
                    },
                    worker_queue,
                ) {
                    break;
                }
                continue;
            }
        };
        let PcmRenderWork {
            generation,
            renderer_id,
            request,
            allow_window_silence,
            renderer,
            cancellation,
        } = work;
        let rendered = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            renderer.render(request, &cancellation)
        }));
        enqueue_retired_render_owners(
            &worker_queue.retirement_queue,
            &worker_queue.retirement_tracker,
            RetiredRenderOwners {
                pending: VecDeque::new(),
                renderers: VecDeque::from([renderer]),
                errors: VecDeque::new(),
                native_author_requests: VecDeque::new(),
            },
        );
        let result = match rendered {
            Ok(result) => stabilize_render_result(
                result,
                &worker_queue.retirement_queue,
                &worker_queue.retirement_tracker,
            ),
            Err(payload) => {
                return if dispose_canonical_or_abandon_opaque_panic_payload(payload) {
                    RENDER_WORKER_TERMINAL_OPAQUE_PANIC_ABANDONED
                } else {
                    RENDER_WORKER_TERMINAL_PANICKED
                };
            }
        };
        if !publish_render_completion(
            completion_tx,
            RenderCompletion::Pcm(PcmRenderCompletion {
                generation,
                renderer_id,
                request,
                allow_window_silence,
                result,
            }),
            worker_queue,
        ) && pending_editor.is_none()
        {
            break;
        }
    }
    RENDER_WORKER_TERMINAL_NORMAL
}

pub(super) fn stabilize_render_result(
    result: mondrian_core::Result<AudioPcmRenderOutcome>,
    retirement_queue: &RenderOwnerRetirementQueue,
    retirement_tracker: &ForeignOwnerRetirementTracker,
) -> RenderCompletionResult {
    match result {
        Ok(AudioPcmRenderOutcome::Rendered(buffer)) => RenderCompletionResult::Rendered(buffer),
        Ok(AudioPcmRenderOutcome::DeferredForReprepare(notice)) => {
            RenderCompletionResult::DeferredForReprepare(notice)
        }
        Ok(AudioPcmRenderOutcome::DeferredForNativeAuthor { target, entry_pending }) => {
            RenderCompletionResult::DeferredForNativeAuthor { target, entry_pending }
        }
        Ok(AudioPcmRenderOutcome::DeferredForEditorCleanup(target)) => {
            RenderCompletionResult::DeferredForEditorCleanup(target)
        }
        Err(error) => {
            enqueue_retired_render_owners(
                retirement_queue,
                retirement_tracker,
                RetiredRenderOwners {
                    pending: VecDeque::new(),
                    renderers: VecDeque::new(),
                    errors: VecDeque::from([error]),
                    native_author_requests: VecDeque::new(),
                },
            );
            RenderCompletionResult::Failed("audio renderer returned an execution error".to_owned())
        }
    }
}
