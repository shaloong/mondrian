//! Real socket/ingress controls for control-only and scoped DSP command routing.
use super::*;
use std::net::TcpListener;
use std::sync::mpsc;
use std::time::Duration;

struct Main {
    cohort: Option<super::super::NativeRequestCohort>,
    ticks: usize,
    started: mpsc::Sender<()>,
    author_binding: Option<crate::NativeAudioObjectBindRequest>,
    binding_checks: std::cell::Cell<usize>,
    cohort_reads: std::cell::Cell<usize>,
    pending_reads: std::cell::Cell<usize>,
}
impl super::super::IsolatedAudioProcessorMainRole for Main {
    fn service_native_main_thread(&mut self) -> Result<(), AudioProcessorHostError> {
        self.ticks += 1;
        if self.ticks <= 2 {
            self.started.send(()).expect("idle main remains serviced");
        }
        Ok(())
    }
    fn finish_processing_scope(&mut self) -> Result<(), AudioProcessorHostError> {
        panic!("control-only service has no DSP scope to finish")
    }
    fn native_configuration_cohort(
        &self,
    ) -> Result<Option<super::super::NativeRequestCohort>, AudioProcessorHostError> {
        self.cohort_reads.set(self.cohort_reads.get() + 1);
        Ok(self.cohort)
    }
    fn pending_reprepare(
        &self,
    ) -> Result<Option<crate::NativeObservedRequest>, AudioProcessorHostError> {
        self.pending_reads.set(self.pending_reads.get() + 1);
        Ok(self.cohort.map(crate::NativeObservedRequest::Cohort))
    }
    fn native_author_binding_matches(
        &self,
        binding: crate::NativeAudioObjectBindRequest,
    ) -> Result<bool, AudioProcessorHostError> {
        self.binding_checks.set(self.binding_checks.get() + 1);
        Ok(self.author_binding == Some(binding))
    }
    fn preserve_native_observations(
        &self,
    ) -> Result<crate::NativeAudioObservations, AudioProcessorHostError> {
        panic!("DrainAuthor must hand off to its owner, not consume a main Preserve path")
    }
}

fn command(kind: CommandKind, frames: u32) -> WorkerCommand {
    WorkerCommand {
        transport_activity: None,
        kind,
        start_sample: 0,
        frames,
        event_count: 0,
        note_count: 0,
    }
}

#[test]
fn control_only_main_keeps_servicing_and_preserves_pending_without_dsp() {
    use super::super::native_configuration_wire::read_cohort_reply;
    use super::super::native_worker_command::NativeCommand;
    use super::super::native_worker_ingress::with_native_ingress;
    let request = mondrian_core::NativeAudioReprepareRequest::Vst3Restart { flags: 8 };
    let cohort = super::super::NativeRequestCohort::new(7, request).unwrap();
    for pending in [Some(cohort), None] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut parent = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (child, _) = listener.accept().unwrap();
        let mut child = ControlStream::worker_tcp(child);
        for socket in [&parent, child.tcp_for_test()] {
            socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            socket.set_write_timeout(Some(Duration::from_secs(2))).unwrap();
        }
        let (started, ticks) = mpsc::channel();
        std::thread::scope(|scope| {
            let child = scope.spawn(move || {
                let mut main = Main {
                    cohort: pending,
                    ticks: 0,
                    started,
                    author_binding: None,
                    binding_checks: std::cell::Cell::new(0),
                    cohort_reads: Default::default(),
                    pending_reads: Default::default(),
                };
                with_native_ingress(&mut child, 0, None, |control, ingress| {
                    let exit =
                        service_native_main_scope(&mut main, None, ingress, control, None, false)?;
                    match (pending, exit) {
                        (Some(_), NativeScopeExit::OwnerCommand(NativeCommand::Plain(header))) => {
                            // Lifecycle/control commands return to the original
                            // full owner; the main borrow does not execute them.
                            assert_eq!(header.kind, CommandKind::Shutdown);
                            WorkerResponse::Completed.write_to(control).unwrap();
                            ingress.acknowledge()?;
                        }
                        (None, NativeScopeExit::Completed) => {}
                        _ => panic!("unexpected control-only dispatch outcome"),
                    }
                    Ok(())
                })
                .unwrap();
                assert_eq!(main.cohort, pending, "no synthetic retirement or ACK");
                // One explicit cohort poll and one stopped Process check.
                // A deferral is followed by exactly one poll of each kind.
                let extra_polls = usize::from(pending.is_some());
                assert_eq!(main.cohort_reads.get(), 1 + extra_polls);
                assert_eq!(main.pending_reads.get(), 1 + extra_polls);
                assert!(main.ticks >= 2);
            });
            // Two idle ticks prove the main role keeps being called while the
            // original ingress waits. No timing sleep or processing job is used.
            for _ in 0..2 {
                ticks.recv_timeout(Duration::from_secs(2)).unwrap();
            }
            command(CommandKind::PollConfigurationCohort, 0).write_to(&mut parent).unwrap();
            assert_eq!(read_cohort_reply(&mut parent).unwrap(), pending);
            command(CommandKind::Process, 4).write_to(&mut parent).unwrap();
            let result = WorkerResponse::read_from(&mut parent).unwrap();
            if pending.is_some() {
                assert_eq!(
                    result,
                    WorkerResponse::DeferredForConfiguration(crate::NativeObservedRequest::Cohort(
                        cohort
                    ))
                );
                command(CommandKind::PollPending, 0).write_to(&mut parent).unwrap();
                assert_eq!(
                    WorkerResponse::read_from(&mut parent).unwrap(),
                    WorkerResponse::CompletedWithPending(crate::NativeObservedRequest::Cohort(
                        cohort
                    ))
                );
                command(CommandKind::PollConfigurationCohort, 0).write_to(&mut parent).unwrap();
                assert_eq!(read_cohort_reply(&mut parent).unwrap(), pending);
                command(CommandKind::Shutdown, 0).write_to(&mut parent).unwrap();
                assert_eq!(
                    WorkerResponse::read_from(&mut parent).unwrap(),
                    WorkerResponse::Completed
                );
            } else {
                assert!(
                    matches!(result, WorkerResponse::Failed(detail) if detail.contains("explicit state entry"))
                );
            }
            child.join().unwrap();
        });
    }
}

#[test]
fn control_only_matching_author_drain_returns_intact_to_owner_without_dsp_or_reply() {
    use super::super::native_audio_object_wire::write_observation_request;
    use super::super::native_worker_command::NativeCommand;
    use super::super::native_worker_ingress::with_native_ingress;
    use crate::{
        NativeAudioObjectBindRequest, NativeAudioObjectObservation,
        NativeAudioObservationConsumption,
    };
    use std::num::{NonZeroU32, NonZeroU64};
    let binding = NativeAudioObjectBindRequest {
        binding: mondrian_core::AudioProcessorBindingId::new(),
        expected_object: NativeAudioObjectObservation::new(
            NonZeroU32::new(std::process::id()).unwrap(),
            NonZeroU64::new(19).unwrap(),
        ),
    };
    let cohort = super::super::NativeRequestCohort::new(
        7,
        mondrian_core::NativeAudioReprepareRequest::Vst3Restart { flags: 8 },
    )
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut parent = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (child, _) = listener.accept().unwrap();
    let mut child = ControlStream::worker_tcp(child);
    for socket in [&parent, child.tcp_for_test()] {
        socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        socket.set_write_timeout(Some(Duration::from_secs(2))).unwrap();
    }
    std::thread::scope(|scope| {
        let child = scope.spawn(move || {
            let (started, _ticks) = mpsc::channel();
            let mut main = Main {
                cohort: Some(cohort),
                ticks: 0,
                started,
                author_binding: Some(binding),
                binding_checks: std::cell::Cell::new(0),
                cohort_reads: Default::default(),
                pending_reads: Default::default(),
            };
            with_native_ingress(&mut child, 0, None, |control, ingress| {
                // No DSP dispatch exists. In particular this cannot acknowledge
                // a successful flush, finish a DSP scope or drain author data.
                let exit =
                    service_native_main_scope(&mut main, None, ingress, control, None, false)?;
                let NativeScopeExit::OwnerCommand(NativeCommand::PollObservations(
                    NativeAudioObservationConsumption::DrainAuthor(actual),
                )) = exit
                else {
                    panic!("original author Drain must return to the full owner");
                };
                assert_eq!(actual, binding);
                assert_eq!(main.binding_checks.get(), 1, "the binding actually matched");
                assert_eq!(main.cohort, Some(cohort));
                assert!(
                    ingress.receive()?.is_none(),
                    "no next decode before the owner's response ACK"
                );
                // Test-only closing reply at the returned-command boundary. It
                // is neither real full-owner polling nor a native author flush
                // or delivery, and must never become a successful author ACK.
                WorkerResponse::Failed("test owner handoff boundary; no author flush".into())
                    .write_to(control)
                    .unwrap();
                ingress.acknowledge()?;
                let exit =
                    service_native_main_scope(&mut main, None, ingress, control, None, false)?;
                assert!(
                    matches!(exit, NativeScopeExit::OwnerCommand(NativeCommand::Plain(header))
                    if header.kind == CommandKind::Shutdown)
                );
                assert_eq!(main.binding_checks.get(), 1);
                assert_eq!(main.cohort, Some(cohort));
                assert_eq!(main.cohort_reads.get(), 0);
                assert_eq!(main.pending_reads.get(), 0);
                WorkerResponse::Completed.write_to(control).unwrap();
                ingress.acknowledge()?;
                Ok(())
            })
            .unwrap();
        });
        command(CommandKind::PollNativeObservations, 0).write_to(&mut parent).unwrap();
        write_observation_request(
            &mut parent,
            NativeAudioObservationConsumption::DrainAuthor(binding),
        )
        .unwrap();
        command(CommandKind::Shutdown, 0).write_to(&mut parent).unwrap();
        assert_eq!(
            WorkerResponse::read_from(&mut parent).unwrap(),
            WorkerResponse::Failed("test owner handoff boundary; no author flush".into())
        );
        assert_eq!(
            WorkerResponse::read_from(&mut parent).unwrap(),
            WorkerResponse::Completed
        );
        child.join().unwrap();
    });
}

// These synthetic roles prove real command/slot dispatch, not a native author
// producer or prepared-entry/Ack lifecycle. Actual adapter evidence is separate.
struct DispatchMain {
    binding: crate::NativeAudioObjectBindRequest,
    eligible: bool,
    checks: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    finished: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    view_gate: Option<std::sync::mpsc::Receiver<()>>,
    close_pending: bool,
    first_service: Option<(
        std::sync::mpsc::SyncSender<()>,
        std::sync::mpsc::Receiver<()>,
    )>,
    steady_service: Option<SteadyServiceGate>,
    steady_attached: bool,
}

struct SteadyServiceGate {
    armed: std::sync::Arc<std::sync::atomic::AtomicBool>,
    entered: std::sync::mpsc::SyncSender<()>,
    release: std::sync::mpsc::Receiver<()>,
}
impl super::super::IsolatedAudioProcessorMainRole for DispatchMain {
    fn allocation_layouts(&self) -> Option<[crate::NativeHostBufferLayout; 2]> {
        Some([
            dispatch_layout(std::alloc::Layout::for_value(self)),
            dispatch_empty(),
        ])
    }
    fn service_native_main_thread(&mut self) -> Result<(), AudioProcessorHostError> {
        if self.view_gate.is_none()
            && let Some((entered, release)) = self.first_service.take()
        {
            entered.send(()).unwrap();
            release.recv_timeout(Duration::from_secs(2)).unwrap();
        }
        if self
            .steady_service
            .as_ref()
            .is_some_and(|gate| gate.armed.load(std::sync::atomic::Ordering::Acquire))
        {
            let gate = self.steady_service.take().unwrap();
            self.steady_attached = true;
            gate.entered.send(()).unwrap();
            gate.release.recv_timeout(Duration::from_secs(2)).unwrap();
        }
        Ok(())
    }
    fn finish_processing_scope(&mut self) -> Result<(), AudioProcessorHostError> {
        self.finished.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(())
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
    fn native_editor_open_delivery(
        &self,
        binding: crate::NativeAudioObjectBindRequest,
    ) -> Result<Option<crate::NativeAudioAuthorDeliveryState>, AudioProcessorHostError> {
        Ok((binding == self.binding).then_some(crate::NativeAudioAuthorDeliveryState::Preserved))
    }

    fn attached_editor_source(
        &self,
    ) -> Result<
        Option<(
            crate::NativeAudioObjectObservation,
            crate::NativeAudioAuthorDeliveryState,
        )>,
        AudioProcessorHostError,
    > {
        Ok(
            (self.steady_service.is_some() || self.steady_attached).then_some((
                self.binding.expected_object,
                crate::NativeAudioAuthorDeliveryState::Preserved,
            )),
        )
    }

    fn open_native_editor_view(
        &mut self,
        request: &crate::NativeAudioEditorOpenRequest,
        _projected: bool,
    ) -> Option<Result<crate::NativeAudioEditorOutcome, AudioProcessorHostError>> {
        assert_eq!(request.binding(), self.binding);
        assert_eq!(
            self.finished.load(std::sync::atomic::Ordering::Relaxed),
            0,
            "the existing DSP scope still owns its thread at view attachment"
        );
        let release = self.view_gate.take().expect("one view call");
        release
            .recv_timeout(Duration::from_secs(2))
            .expect("DSP must return while main is inside the editor call");
        if self.close_pending {
            return Some(Ok(crate::NativeAudioEditorOutcome::ClosePending {
                binding: self.binding,
                stage: crate::NativeAudioEditorCloseStage::ClearHostFrame,
            }));
        }
        Some(Ok(crate::NativeAudioEditorOutcome::Opened {
            binding: self.binding,
            width: 320,
            height: 160,
        }))
    }
    fn native_author_binding_matches(
        &self,
        binding: crate::NativeAudioObjectBindRequest,
    ) -> Result<bool, AudioProcessorHostError> {
        self.checks.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(self.eligible && self.binding == binding)
    }
}
struct DispatchDsp {
    snapshot: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    pending: std::sync::Arc<std::sync::Mutex<Vec<f64>>>,
}
impl super::super::IsolatedAudioProcessorProcessingRole for DispatchDsp {
    fn allocation_layouts(&self) -> Option<[crate::NativeHostBufferLayout; 2]> {
        Some([
            dispatch_layout(std::alloc::Layout::for_value(self)),
            dispatch_empty(),
        ])
    }
    fn process(
        &mut self,
        _: super::super::IsolatedAudioProcessorWorkerBlock<'_>,
    ) -> Result<(), AudioProcessorHostError> {
        Ok(())
    }
    fn editor_open_log_loss_reasons(&self) -> u32 {
        crate::native_audio_observations::LOSS_FULL
    }
    fn try_editor_open_source(
        &self,
    ) -> Result<Option<(crate::NativeAudioAuthorSourceStatus, bool)>, AudioProcessorHostError> {
        let observed = self.snapshot.load(std::sync::atomic::Ordering::Acquire);
        if observed == 0 {
            return Ok(None);
        }
        Ok(Some((
            crate::NativeAudioAuthorSourceStatus {
                revision: observed as u64,
                pending_events: 0,
                pending_state_dirty_only: false,
                pending_parameter_observations: 0,
                pending_dsp_feedback_values: 0,
                open_parameter_edits: 0,
                group_depth: 0,
                failure: None,
                parameter_flush_pending: false,
                publishing: false,
            },
            observed == 2,
        )))
    }

    fn pending_reprepare(&self) -> Option<crate::NativeObservedRequest> {
        Some(crate::NativeObservedRequest::Cohort(
            super::super::NativeRequestCohort::new(
                4,
                mondrian_core::NativeAudioReprepareRequest::ClapRestart,
            )
            .unwrap(),
        ))
    }
    fn flush_native_author_parameters(
        &mut self,
    ) -> Result<crate::NativeAudioAuthorParameterFlushOutcome, AudioProcessorHostError> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.pending.lock().unwrap().clear();
        Ok(crate::NativeAudioAuthorParameterFlushOutcome::Flushed)
    }
}
fn dispatch_empty() -> crate::NativeHostBufferLayout {
    crate::NativeHostBufferLayout { bytes: 0, alignment: 1 }
}
fn dispatch_layout(layout: std::alloc::Layout) -> crate::NativeHostBufferLayout {
    crate::NativeHostBufferLayout { bytes: layout.size(), alignment: layout.align() }
}

#[test]
fn author_drain_eligibility_controls_the_real_scoped_dsp_slot_before_owner_handoff() {
    native_editor_pcm_relay_contract(false);
}

#[test]
fn attached_editor_paint_does_not_block_native_pcm_preflight() {
    native_editor_pcm_relay_contract(true);
}

fn native_editor_pcm_relay_contract(probe_steady_editor: bool) {
    use super::super::native_audio_object_wire::write_observation_request;
    use super::super::native_worker_command::NativeCommand;
    use super::super::native_worker_ingress::{
        with_native_ingress, NativeCommandIngress, NativeReaderSlots,
    };
    use super::super::native_worker_processing::{
        with_processing_scope, NativeDspDispatch, NativeProcessingSlots,
    };
    use crate::NativeAudioObservationConsumption as Consumption;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    };
    for (eligible, close_pending) in [(false, false), (true, false), (true, true)] {
        for matching in [false, true] {
            if probe_steady_editor && (!eligible || !matching || close_pending) {
                continue;
            }
            let binding = crate::NativeAudioObjectBindRequest {
                binding: mondrian_core::AudioProcessorBindingId::new(),
                expected_object: crate::NativeAudioObjectObservation::new(
                    std::num::NonZeroU32::new(std::process::id()).unwrap(),
                    std::num::NonZeroU64::new(29).unwrap(),
                ),
            };
            let requested = if matching {
                binding
            } else {
                crate::NativeAudioObjectBindRequest {
                    binding: mondrian_core::AudioProcessorBindingId::new(),
                    ..binding
                }
            };
            let calls = Arc::new(AtomicUsize::new(0));
            let checks = Arc::new(AtomicUsize::new(0));
            let finished = Arc::new(AtomicUsize::new(0));
            let pending = Arc::new(Mutex::new(vec![0.875]));
            let snapshot = Arc::new(AtomicUsize::new(0));
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let mut parent = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            let (child, _) = listener.accept().unwrap();
            let mut child = ControlStream::worker_tcp(child);
            for socket in [&parent, child.tcp_for_test()] {
                socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                socket.set_write_timeout(Some(Duration::from_secs(2))).unwrap();
            }
            let owners = crate::NativeWorkerLaneOwnedLayouts {
                // This control constructs roles, not an adapter Worker Box.
                adapter_resident: dispatch_empty(),
                reader_slots: dispatch_layout(std::alloc::Layout::new::<NativeReaderSlots>()),
                processing_slots: dispatch_layout(
                    std::alloc::Layout::new::<NativeProcessingSlots>(),
                ),
                main_inline: dispatch_layout(std::alloc::Layout::new::<(
                    NativeCommandIngress<'static>,
                    WorkerProcessContext<'static>,
                    NativeDspDispatch<'static>,
                )>()),
                runtime_main_role: dispatch_layout(std::alloc::Layout::new::<DispatchMain>()),
                runtime_dsp_role: dispatch_layout(std::alloc::Layout::new::<DispatchDsp>()),
                sdk_main_role: dispatch_empty(),
                sdk_dsp_role: dispatch_empty(),
            };
            let bytes = super::super::protocol::MAX_CONTROL_FRAME_BYTES;
            let profile = crate::NativeWorkerLaneResourceProfile::scoped_main_dsp(
                owners,
                crate::NativeWorkerControlOverlapLayout {
                    decoded_input: crate::NativeHostBufferLayout {
                        bytes,
                        alignment: std::mem::align_of::<f64>(),
                    },
                    reply_storage: crate::NativeHostBufferLayout { bytes, alignment: 1 },
                    staged_seed: crate::NativeHostBufferLayout { bytes, alignment: 1 },
                },
            )
            .unwrap()
            .with_editor_open_relay(true)
            .unwrap();
            let contract = AudioRenderContract {
                sample_rate: 48000,
                channel_layout: mondrian_core::AudioChannelLayout::Stereo,
                max_block_frames: 1,
                processing_mode: crate::AudioProcessingMode::Offline,
                processor_session_scratch_budget_bytes: 0,
                public_output_lookahead_budget_frames: 0,
                compensation_delay_scratch_budget_bytes: 0,
            };
            let auxiliary = crate::AudioProcessorAuxiliaryInputContract::default();
            let auxiliary_outputs = crate::AudioProcessorAuxiliaryOutputContract::default();
            let notes = crate::AudioProcessorNoteInputContract::default();
            let layout = SharedBlockLayout::uniform(2, 1, 0, 0).unwrap();
            let context = WorkerProcessContext {
                prepared_musical_timeline: None,
                layout,
                auxiliary_inputs: &auxiliary,
                auxiliary_outputs: &auxiliary_outputs,
                note_input_contract: &notes,
                parameter_ids: &[],
                render_contract: contract,
            };
            let mut storage = vec![0_u64; layout.total_bytes.div_ceil(size_of::<u64>())];
            let shared = bytemuck::cast_slice_mut(&mut storage);
            let (release, processing_done) = std::sync::mpsc::sync_channel(1);
            let (service_entered, service_started) = std::sync::mpsc::sync_channel(1);
            let (service_done, service_release) = std::sync::mpsc::sync_channel(1);
            let steady_armed = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let (steady_entered, steady_started) = std::sync::mpsc::sync_channel(1);
            let (steady_done, steady_release) = std::sync::mpsc::sync_channel(1);
            let steady_service = probe_steady_editor.then_some(SteadyServiceGate {
                armed: Arc::clone(&steady_armed),
                entered: steady_entered,
                release: steady_release,
            });
            std::thread::scope(|scope| {
                let child = scope.spawn(|| {
                    with_native_ingress(&mut child, 0, Some(profile), |control, ingress| {
                        let split = super::super::IsolatedAudioProcessorWorkerSplit {
                            main: Box::new(DispatchMain {
                                binding, eligible, checks: checks.clone(), finished: finished.clone(),
                                view_gate: Some(processing_done),
                                close_pending,
                                first_service: (!close_pending).then_some((service_entered, service_release)),
                                steady_service,
                                steady_attached: false,
                            }),
                            processing: Box::new(DispatchDsp {
                                snapshot: snapshot.clone(), calls: calls.clone(), pending: pending.clone(),
                            }),
                        };
                        let mut editor = EditorOpenRelay::admitted(&profile).unwrap();
                        let result = with_processing_scope(split, profile, shared, context, |main, dsp| {
                            service_native_main_scope(main, Some(dsp), ingress, control, Some(&mut editor), false)
                        })?;
                        if close_pending {
                            assert!(matches!(result.value, NativeScopeExit::RecheckOwner));
                            assert_eq!(finished.load(Ordering::Relaxed), 1);
                            for _ in 0..2 {
                                let command = loop {
                                    if let Some(command) = ingress.receive()? { break command; }
                                };
                                let NativeCommand::PollEditorOpen(actual) = command else {
                                    panic!("cleanup scope must serve outstanding editor poll");
                                };
                                poll_deferred_editor_open(Some(&mut editor), actual, control)?;
                                ingress.acknowledge()?;
                            }
                            return Ok(());
                        }
                        assert!(matches!(result.value, NativeScopeExit::OwnerCommand(NativeCommand::PollObservations(
                            Consumption::DrainAuthor(actual))) if actual == requested));
                        // This is a synthetic owner boundary reply, not native
                        // AwaitingA or a successful author delivery/acceptance.
                        WorkerResponse::Failed("test joined owner boundary; no author reply".into()).write_to(control).unwrap();
                        ingress.acknowledge()?;
                        Ok(())
                    }).unwrap();
                });
                use super::super::native_audio_editor_wire::{self as editor_wire, EditorReply};
                let request = crate::NativeAudioEditorOpenRequest::new(
                    binding,
                    mondrian_core::NativeAudioEditorTitle::new("same scope view".into()).unwrap(),
                );
                command(CommandKind::BeginEditorOpen, 0).write_to(&mut parent).unwrap();
                editor_wire::write_open_request(&mut parent, &request).unwrap();
                assert!(matches!(
                    editor_wire::read_deferred_open_reply(&mut parent, binding).unwrap(),
                    EditorReply::Pending(actual) if actual == binding
                ));
                command(CommandKind::PollEditorOpen, 0).write_to(&mut parent).unwrap();
                super::super::native_audio_object_wire::write_bind_request(&mut parent, requested)
                    .unwrap();
                let poll = editor_wire::read_deferred_open_reply(&mut parent, requested).unwrap();
                if requested == binding {
                    assert!(matches!(poll, EditorReply::Pending(actual) if actual == binding));
                } else {
                    assert!(matches!(
                        poll,
                        EditorReply::Outcome(crate::NativeAudioEditorOutcome::Refused(
                            crate::NativeAudioEditorRefusal::OwnerChanged,
                        ))
                    ));
                }
                let request_cohort = super::super::NativeRequestCohort::new(
                    4,
                    mondrian_core::NativeAudioReprepareRequest::ClapRestart,
                )
                .unwrap();
                let preserve = |parent: &mut TcpStream| {
                    command(CommandKind::PollNativeObservations, 0).write_to(parent).unwrap();
                    write_observation_request(parent, Consumption::Preserve).unwrap();
                    let observation =
                        super::super::native_audio_object_wire::read_observation_reply(parent)
                            .unwrap();
                    assert_eq!(observation.object, Some(binding.expected_object));
                    assert_eq!(
                        observation.pending_reprepare,
                        Some(crate::NativeObservedRequest::Cohort(request_cohort))
                    );
                    assert_eq!(observation.editor_cleanup, None);
                    assert!(observation.logs.capacity_loss());
                    assert!(observation.logs.records().is_empty());
                    observation.author.unwrap()
                };
                let busy = preserve(&mut parent);
                assert!(busy.source.publishing());
                assert_eq!(
                    crate::native_audio_author_runtime::author_pcm_source(Some(&busy), false),
                    Err(crate::NativeAudioAuthorHoldReason::PendingCallbacks),
                );
                snapshot.store(2, Ordering::Release);
                let waiting = preserve(&mut parent);
                assert_eq!(waiting.source.revision(), 2);
                assert_eq!(
                    waiting.delivery,
                    crate::NativeAudioAuthorDeliveryState::Refused(
                        crate::NativeAudioAuthorRefusal::ControllerSynchronizationPending,
                    )
                );
                snapshot.store(3, Ordering::Release);
                let clear = preserve(&mut parent);
                assert_eq!(clear.source.revision(), 3);
                assert!(
                    crate::native_audio_author_runtime::author_pcm_source(Some(&clear), false)
                        .is_ok()
                );
                command(CommandKind::Process, 1).write_to(&mut parent).unwrap();
                assert_eq!(
                    WorkerResponse::read_from(&mut parent).unwrap(),
                    WorkerResponse::CompletedWithPending(crate::NativeObservedRequest::Cohort(request_cohort)),
                    "the socket receives the actual PCM response while the editor is still inside main"
                );
                assert_eq!(finished.load(Ordering::Relaxed), 0);
                release.send(()).unwrap();
                let poll = |socket: &mut TcpStream| {
                    command(CommandKind::PollEditorOpen, 0).write_to(socket).unwrap();
                    super::super::native_audio_object_wire::write_bind_request(socket, binding)
                        .unwrap();
                    editor_wire::read_deferred_open_reply(socket, binding).unwrap()
                };
                if !close_pending {
                    service_started.recv_timeout(Duration::from_secs(2)).unwrap();
                    assert!(
                        matches!(poll(&mut parent), EditorReply::Pending(actual) if actual == binding)
                    );
                    command(CommandKind::Process, 1).write_to(&mut parent).unwrap();
                    assert_eq!(
                        WorkerResponse::read_from(&mut parent).unwrap(),
                        WorkerResponse::CompletedWithPending(crate::NativeObservedRequest::Cohort(
                            request_cohort
                        )),
                        "PCM still proceeds during the first native window service",
                    );
                    service_done.send(()).unwrap();
                }
                let deadline = std::time::Instant::now() + Duration::from_secs(2);
                let terminal = loop {
                    let reply = poll(&mut parent);
                    if !matches!(reply, EditorReply::Pending(_)) {
                        break reply;
                    }
                    assert!(
                        std::time::Instant::now() < deadline,
                        "view result must become available"
                    );
                    std::thread::yield_now();
                };
                if close_pending {
                    assert!(matches!(terminal, EditorReply::Outcome(
                        crate::NativeAudioEditorOutcome::ClosePending { binding: actual, stage: crate::NativeAudioEditorCloseStage::ClearHostFrame },
                    ) if actual == binding));
                    assert_eq!(finished.load(Ordering::Relaxed), 1);
                } else {
                    assert!(matches!(terminal, EditorReply::Outcome(
                        crate::NativeAudioEditorOutcome::Opened { binding: actual, .. },
                    ) if actual == binding));
                }
                assert!(
                    matches!(
                        poll(&mut parent),
                        EditorReply::Outcome(crate::NativeAudioEditorOutcome::Refused(
                            crate::NativeAudioEditorRefusal::OwnerChanged
                        ),)
                    ),
                    "a terminal reply is delivered once"
                );
                if close_pending {
                    child.join().unwrap();
                    return;
                }
                if probe_steady_editor {
                    steady_armed.store(true, Ordering::Release);
                    steady_started
                        .recv_timeout(Duration::from_secs(2))
                        .expect("steady native main callback entered");
                    parent.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
                    let reply = (|| {
                        command(CommandKind::PollPending, 0).write_to(&mut parent)?;
                        let pending = WorkerResponse::read_from(&mut parent)?;
                        command(CommandKind::PollNativeObservations, 0).write_to(&mut parent)?;
                        write_observation_request(&mut parent, Consumption::Preserve)?;
                        let observation =
                            super::super::native_audio_object_wire::read_observation_reply(
                                &mut parent,
                            )?;
                        command(CommandKind::Process, 1).write_to(&mut parent)?;
                        let pcm = WorkerResponse::read_from(&mut parent)?;
                        Ok::<_, std::io::Error>((pending, observation, pcm))
                    })();
                    steady_done.send(()).unwrap();
                    parent.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                    if reply.is_err() {
                        let _ = parent.shutdown(std::net::Shutdown::Both);
                    }
                    let (pending, observation, pcm) =
                        reply.expect("PCM preflight and reply while native paint is still blocked");
                    assert_eq!(
                        pending,
                        WorkerResponse::CompletedWithPending(crate::NativeObservedRequest::Cohort(
                            request_cohort
                        ),)
                    );
                    assert_eq!(observation.object, Some(binding.expected_object));
                    assert_eq!(
                        pcm,
                        WorkerResponse::CompletedWithPending(crate::NativeObservedRequest::Cohort(
                            request_cohort
                        ),)
                    );
                }
                command(CommandKind::PollNativeObservations, 0).write_to(&mut parent).unwrap();
                write_observation_request(&mut parent, Consumption::DrainAuthor(requested))
                    .unwrap();
                assert_eq!(
                    WorkerResponse::read_from(&mut parent).unwrap(),
                    WorkerResponse::Failed("test joined owner boundary; no author reply".into())
                );
                child.join().unwrap();
            });
            let expected = usize::from(eligible && matching && !close_pending);
            assert_eq!(checks.load(Ordering::Relaxed), usize::from(!close_pending));
            assert_eq!(calls.load(Ordering::Relaxed), expected);
            assert_eq!(
                finished.load(Ordering::Relaxed),
                1,
                "the actual DSP thread joined"
            );
            assert_eq!(
                *pending.lock().unwrap(),
                if expected == 0 { vec![0.875] } else { vec![] }
            );
        }
    }
}

/// Synthetic ABI control: real ingress, DSP thread join and the original owner
/// dispatcher. It does not substitute for the separate owned COM query gate.
#[test]
fn explicit_parameter_query_returns_to_joined_full_owner_without_flush_process_or_ack() {
    use super::super::native_audio_parameter_query_wire::{self as wire, QueryReply};
    use super::super::native_worker_command::NativeCommand;
    use super::super::native_worker_ingress::{
        with_native_ingress, NativeCommandIngress, NativeReaderSlots,
    };
    use super::super::native_worker_processing::{
        with_processing_scope, NativeDspDispatch, NativeProcessingSlots,
    };
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    };
    struct JoinedQuery {
        binding: crate::NativeAudioObjectBindRequest,
        finished: Arc<AtomicUsize>,
        flushes: Arc<AtomicUsize>,
        queries: usize,
    }
    impl IsolatedAudioProcessorWorker for JoinedQuery {
        fn query_native_parameter(
            &mut self,
            binding: crate::NativeAudioObjectBindRequest,
            id: u32,
        ) -> Result<crate::NativeAudioParameterQueryResult, AudioProcessorHostError> {
            assert_eq!(
                self.finished.load(Ordering::Acquire),
                1,
                "real scope finished after DSP join before this full-owner getter"
            );
            assert_eq!(
                self.flushes.load(Ordering::Acquire),
                0,
                "query cannot use author flush"
            );
            assert_eq!(binding, self.binding);
            assert_eq!(id, 4095);
            self.queries += 1;
            Ok(Err(
                mondrian_core::NativeAudioParameterQueryRefusal::ParameterUnavailable,
            ))
        }
        fn execution_contract(&self) -> crate::AudioProcessorExecutionContract {
            crate::AudioProcessorExecutionContract::stateless()
        }
        fn auxiliary_input_contract(&self) -> crate::AudioProcessorAuxiliaryInputContract {
            Default::default()
        }
        fn enter_state(&mut self, _: i64) -> Result<(), AudioProcessorHostError> {
            panic!("query is not state entry")
        }
        fn process(
            &mut self,
            _: IsolatedAudioProcessorWorkerBlock<'_>,
        ) -> Result<(), AudioProcessorHostError> {
            panic!("query is not PCM")
        }
        fn poll_native_observations(
            &mut self,
            _: crate::NativeAudioObservationConsumption,
        ) -> Result<crate::NativeAudioObservations, AudioProcessorHostError> {
            panic!("query cannot Drain or Ack")
        }
    }
    let binding = crate::NativeAudioObjectBindRequest {
        binding: mondrian_core::AudioProcessorBindingId::new(),
        expected_object: crate::NativeAudioObjectObservation::new(
            std::num::NonZeroU32::new(std::process::id()).unwrap(),
            std::num::NonZeroU64::new(29).unwrap(),
        ),
    };
    let flushes = Arc::new(AtomicUsize::new(0));
    let checks = Arc::new(AtomicUsize::new(0));
    let finished = Arc::new(AtomicUsize::new(0));
    let pending = Arc::new(Mutex::new(vec![0.875]));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut parent = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (child, _) = listener.accept().unwrap();
    let mut child = ControlStream::worker_tcp(child);
    for socket in [&parent, child.tcp_for_test()] {
        socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        socket.set_write_timeout(Some(Duration::from_secs(2))).unwrap();
    }
    let owners = crate::NativeWorkerLaneOwnedLayouts {
        adapter_resident: dispatch_empty(),
        reader_slots: dispatch_layout(std::alloc::Layout::new::<NativeReaderSlots>()),
        processing_slots: dispatch_layout(std::alloc::Layout::new::<NativeProcessingSlots>()),
        main_inline: dispatch_layout(std::alloc::Layout::new::<(
            NativeCommandIngress<'static>,
            WorkerProcessContext<'static>,
            NativeDspDispatch<'static>,
        )>()),
        runtime_main_role: dispatch_layout(std::alloc::Layout::new::<DispatchMain>()),
        runtime_dsp_role: dispatch_layout(std::alloc::Layout::new::<DispatchDsp>()),
        sdk_main_role: dispatch_empty(),
        sdk_dsp_role: dispatch_empty(),
    };
    let bytes = super::super::protocol::MAX_CONTROL_FRAME_BYTES;
    let profile = crate::NativeWorkerLaneResourceProfile::scoped_main_dsp(
        owners,
        crate::NativeWorkerControlOverlapLayout {
            decoded_input: crate::NativeHostBufferLayout { bytes, alignment: align_of::<f64>() },
            reply_storage: crate::NativeHostBufferLayout { bytes, alignment: 1 },
            staged_seed: crate::NativeHostBufferLayout { bytes, alignment: 1 },
        },
    )
    .unwrap();
    let render_contract = AudioRenderContract {
        sample_rate: 48000,
        channel_layout: mondrian_core::AudioChannelLayout::Stereo,
        max_block_frames: 1,
        processing_mode: crate::AudioProcessingMode::Offline,
        processor_session_scratch_budget_bytes: 0,
        public_output_lookahead_budget_frames: 0,
        compensation_delay_scratch_budget_bytes: 0,
    };
    let auxiliary = crate::AudioProcessorAuxiliaryInputContract::default();
    let outputs = crate::AudioProcessorAuxiliaryOutputContract::default();
    let notes = crate::AudioProcessorNoteInputContract::default();
    let layout = SharedBlockLayout::uniform(2, 1, 0, 0).unwrap();
    let context = WorkerProcessContext {
        prepared_musical_timeline: None,
        layout,
        auxiliary_inputs: &auxiliary,
        auxiliary_outputs: &outputs,
        note_input_contract: &notes,
        parameter_ids: &[],
        render_contract,
    };
    let mut storage = vec![0_u64; layout.total_bytes.div_ceil(size_of::<u64>())];
    let shared = bytemuck::cast_slice_mut(&mut storage);
    std::thread::scope(|scope| {
        let child = scope.spawn(|| {
            with_native_ingress(&mut child, 0, Some(profile), |control, ingress| {
                let split = super::super::IsolatedAudioProcessorWorkerSplit {
                    main: Box::new(DispatchMain {
                        binding,
                        eligible: true,
                        checks: checks.clone(),
                        finished: finished.clone(),
                        view_gate: None,
                        close_pending: false,
                        first_service: None,
                        steady_service: None,
                        steady_attached: false,
                    }),
                    processing: Box::new(DispatchDsp {
                        snapshot: Arc::new(AtomicUsize::new(0)),
                        calls: flushes.clone(),
                        pending: pending.clone(),
                    }),
                };
                let result =
                    with_processing_scope(split, profile, shared, context, |main, dsp| {
                        service_native_main_scope(main, Some(dsp), ingress, control, None, false)
                    })?;
                let NativeScopeExit::OwnerCommand(actual @ NativeCommand::QueryParameter(_, _)) =
                    result.value
                else {
                    panic!("original query owner handoff");
                };
                assert_eq!(
                    checks.load(Ordering::Acquire),
                    0,
                    "no MainRole getter or author binding probe"
                );
                let mut owner = JoinedQuery {
                    binding,
                    finished: finished.clone(),
                    flushes: flushes.clone(),
                    queries: 0,
                };
                assert!(dispatch_native_owner_command(
                    &mut owner, actual, control, shared, context
                )?);
                assert_eq!(owner.queries, 1);
                ingress.acknowledge()?;
                Ok(())
            })
            .unwrap();
        });
        command(CommandKind::QueryParameter, 0).write_to(&mut parent).unwrap();
        wire::write_request(&mut parent, binding, 4095).unwrap();
        assert!(matches!(
            wire::read_reply(&mut parent, binding, 4095).unwrap(),
            QueryReply::Outcome(Err(
                mondrian_core::NativeAudioParameterQueryRefusal::ParameterUnavailable
            ))
        ));
        child.join().unwrap();
    });
    assert_eq!(finished.load(Ordering::Acquire), 1);
    assert_eq!(flushes.load(Ordering::Acquire), 0);
    assert_eq!(
        *pending.lock().unwrap(),
        [0.875],
        "query preserved pending author input"
    );
}
