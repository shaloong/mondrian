use super::*;
use mondrian_core::ColorFrameAlpha;
use mondrian_effects::{
    EffectColorDomain, EffectFrameExtent, EffectValueFormat, EffectWorkingPrecision,
};

fn prepare_basic(width: u32, height: u32) -> OpenFxFilterSession {
    let helper = PathBuf::from(
        std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").expect("pinned current product worker"),
    );
    let binary = PathBuf::from(
        std::env::var_os("MONDRIAN_OPENFX_REFERENCE_BINARY").expect("pinned official Basic"),
    );
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary)
        .expect("actual independent inspection");
    let format = EffectValueFormat::new(
        EffectWorkingPrecision::Float32,
        EffectColorDomain::SceneLinearRgb,
        ColorFrameAlpha::StraightCoverage,
    );
    OpenFxFilterSession::prepare(
        &helper,
        &inspection,
        "uk.co.thefoundry.BasicGainPlugin",
        width,
        height,
        format,
        mondrian_effects::EffectProjectGeometry::new(
            width,
            height,
            mondrian_core::SampleAspectRatio::SQUARE,
        )
        .expect("explicit owner project geometry"),
        &mut || Ok(()),
    )
    .expect("actual isolated ready owner")
}

#[test]
#[ignore = "requires normal Product and SessionProbe set to single_instance"]
fn single_instance_admission_spans_resident_workers() {
    assert_eq!(
        std::env::var("MONDRIAN_OPENFX_SESSION_PROBE_MODE").ok().as_deref(),
        Some("single_instance")
    );
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_REFERENCE_BINARY").unwrap());
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let declared = crate::openfx_host::describe_openfx_filter(
        &helper,
        &inspection,
        "uk.co.thefoundry.BasicGainPlugin",
    )
    .unwrap()
    .instance_policy;
    assert!(declared.single);
    assert!(!declared.permits_concurrent_instances());
    let mut first = prepare_basic(2, 1);
    first.process.described_instance_policy = Some(declared);
    let pixels = [[0.25, 0.5, 0.75, 1.0], [0.5, 0.25, 0.0, 1.0]];
    let input = EffectFloatFrame::from_pixels(
        EffectFrameExtent::new(2, 1),
        first.input_format,
        mondrian_core::ImageSampling::UNIT_SQUARE,
        pixels.to_vec(),
    )
    .expect("valid input");
    let parameters = BTreeMap::from([(
        "scale".to_owned(),
        OpenFxParameterBinding::constant(OpenFxParameterValue::Double(1.0)),
    )]);
    let render = |session: &mut OpenFxFilterSession, frame| {
        session.render(
            &OpenFxRenderTiming {
                frame,
                frame_rate: 24.0,
                first_frame: 0.0,
                last_frame: 24.0,
            },
            &parameters,
            &input,
            &mut || Ok(()),
        )
    };
    let mut mismatch = prepare_basic(2, 1);
    mismatch.process.described_instance_policy = Some(InstancePolicy { single: false, ..declared });
    assert!(matches!(
        render(&mut mismatch, 0.0),
        Err(OpenFxHostError::InconsistentRenderSafety(identifier))
            if identifier == "uk.co.thefoundry.BasicGainPlugin"
    ));
    assert!(mismatch.process.instance_lease.is_none());
    assert_eq!(render(&mut first, 0.0).unwrap().pixels(), &pixels);
    let mut overlapping = prepare_basic(2, 1);
    assert_ne!(first.process_id, overlapping.process_id);
    assert!(matches!(
        render(&mut overlapping, 0.0),
        Err(OpenFxHostError::SingleInstanceBusy { identifier, .. })
            if identifier == "uk.co.thefoundry.BasicGainPlugin"
    ));
    assert_eq!(render(&mut first, 1.0).unwrap().pixels(), &pixels);
    first.shutdown().expect("retire the admitted worker");
    let mut replacement = prepare_basic(2, 1);
    assert_eq!(render(&mut replacement, 0.0).unwrap().pixels(), &pixels);
    replacement.shutdown().expect("retire the replacement");
}

#[test]
#[ignore = "requires normal Product and SessionProbe with its private concurrency directory"]
fn render_thread_safety_spans_resident_workers() {
    let allow_overlap = match std::env::var("MONDRIAN_OPENFX_SESSION_PROBE_MODE").ok().as_deref() {
        Some("render_fully_safe") => true,
        Some("render_unsafe") => false,
        other => panic!("unsupported concurrency probe mode {other:?}"),
    };
    let helper = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").unwrap());
    let binary = PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_REFERENCE_BINARY").unwrap());
    let inspection = crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).unwrap();
    let declared = crate::openfx_host::describe_openfx_filter(
        &helper,
        &inspection,
        "uk.co.thefoundry.BasicGainPlugin",
    )
    .unwrap()
    .instance_policy;
    assert!(!declared.single);
    assert_eq!(declared.exclusive_render, !allow_overlap);
    assert_eq!(declared.permits_concurrent_instances(), allow_overlap);
    let directory = PathBuf::from(
        std::env::var_os("MONDRIAN_OPENFX_RENDER_CONCURRENCY_DIR")
            .expect("a fresh per-run rendezvous directory"),
    );
    let first_entered = directory.join("first-entered");
    let second_begin = directory.join("second-begin");
    let release_first = directory.join("release-first");
    let overlap = directory.join("overlap");
    assert!(
        !first_entered.exists()
            && !second_begin.exists()
            && !release_first.exists()
            && !overlap.exists()
    );

    let render = |session: &mut OpenFxFilterSession, frame| {
        let pixels = [[0.25, 0.5, 0.75, 1.0], [0.5, 0.25, 0.0, 1.0]];
        let input = EffectFloatFrame::from_pixels(
            EffectFrameExtent::new(2, 1),
            session.input_format,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            pixels.to_vec(),
        )
        .expect("valid input");
        let result = session.render(
            &OpenFxRenderTiming {
                frame,
                frame_rate: 24.0,
                first_frame: 0.0,
                last_frame: 24.0,
            },
            &BTreeMap::from([(
                "scale".to_owned(),
                OpenFxParameterBinding::constant(OpenFxParameterValue::Double(1.0)),
            )]),
            &input,
            &mut || Ok(()),
        );
        assert_eq!(result.expect("native output").pixels(), &pixels);
    };
    let wait_for = |path: &Path, limit| {
        let deadline = Instant::now() + limit;
        while !path.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        path.exists()
    };
    std::thread::scope(|scope| {
        let (ready, second_ready) = std::sync::mpsc::sync_channel(0);
        let (start_second, start) = std::sync::mpsc::sync_channel(0);
        let second = scope.spawn(move || {
            let mut session = prepare_basic(2, 1);
            ready.send(session.process_id).unwrap();
            if start.recv_timeout(Duration::from_secs(12)).is_ok() {
                render(&mut session, 1.0);
            }
            session.shutdown().expect("retire second worker");
        });
        let second_pid = second_ready
            .recv_timeout(Duration::from_secs(12))
            .expect("second worker prepared");
        let (report_pid, first_pid) = std::sync::mpsc::sync_channel(0);
        let first = scope.spawn(move || {
            let mut session = prepare_basic(2, 1);
            report_pid.send(session.process_id).unwrap();
            render(&mut session, 0.0);
            session.shutdown().expect("retire first worker");
        });
        assert_ne!(
            first_pid.recv_timeout(Duration::from_secs(12)).unwrap(),
            second_pid
        );
        let entered = wait_for(&first_entered, Duration::from_secs(6));
        let started = entered
            && start_second.send(()).is_ok()
            && wait_for(&second_begin, Duration::from_secs(6));
        let overlapped = started && wait_for(&overlap, Duration::from_secs(3));
        std::fs::write(&release_first, []).expect("release first native render");
        drop(start_second);
        first.join().expect("first native render completed");
        second.join().expect("second native render completed");
        assert!(started, "both real workers reached the overlap trial");
        assert_eq!(overlapped, allow_overlap, "native Render overlap");
    });
}

pub(super) enum StopAt {
    InputCopied(Instant),
    RequestStaged,
    DuringSubmission,
    SourceStaged(Instant),
    RequestCommitted(Option<Instant>),
    OutputAdmission(Option<Instant>),
}

pub(super) struct StopDuringRender<'a> {
    pub(super) reached: &'a std::cell::Cell<bool>,
    pub(super) at: StopAt,
}

impl ParentProbe for StopDuringRender<'_> {
    type Stamp = ();

    fn start(&mut self) {}
    fn measure_child(&self) -> bool {
        false
    }
    fn record_child(&mut self, _: child_diagnostic::OpenFxChildRenderDiagnostic) {}
    fn finish(&mut self, phase: OpenFxRenderPhase, _: ()) {
        if matches!(phase, OpenFxRenderPhase::OutputAdmission)
            && let StopAt::OutputAdmission(deadline) = self.at
        {
            self.reached.set(true);
            if let Some(deadline) = deadline {
                std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
            }
        }
    }
    fn event(&mut self, event: ProbeEvent) {
        if matches!(self.at, StopAt::DuringSubmission) {
            match event {
                ProbeEvent::RequestStaged(_) => self.reached.set(true),
                ProbeEvent::RequestCommitted => self.reached.set(false),
                _ => {}
            }
        }
        if matches!(event, ProbeEvent::RequestStaged(_)) && matches!(self.at, StopAt::RequestStaged)
        {
            self.reached.set(true);
        }
        if matches!(event, ProbeEvent::InputCopied(bytes) if bytes != 0)
            && let StopAt::InputCopied(deadline) = self.at
        {
            self.reached.set(true);
            std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
        }
        if matches!(event, ProbeEvent::RequestCommitted)
            && let StopAt::RequestCommitted(deadline) = self.at
        {
            self.reached.set(true);
            if let Some(deadline) = deadline {
                std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
            }
        }
        if matches!(event, ProbeEvent::RequestStaged(sources) if sources != 0)
            && let StopAt::SourceStaged(deadline) = self.at
        {
            self.reached.set(true);
            std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
        }
    }
    fn slept(&mut self, _: Duration, _: ()) {}
    fn prepared_output_pages(&mut self, _: usize, _: ()) {}
    fn output_admission_checkpoint(
        &mut self,
        checkpoint: &mut dyn FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<(), OpenFxHostError> {
        checkpoint()
    }
}

#[test]
#[ignore = "requires pinned Product worker and official Basic binary"]
fn resident_unstarted_frame_deadline_keeps_original_native_instance() {
    assert_unstarted_frame_deadline(StagedInput::Viewport);
}

#[test]
#[ignore = "requires pinned Product worker and official Basic binary"]
fn resident_unstarted_source_delivery_obeys_transfer_ownership() {
    assert_unstarted_frame_deadline(StagedInput::History);
}

#[test]
#[ignore = "requires pinned Product worker and official Basic binary"]
fn resident_unstarted_current_image_obeys_transfer_ownership() {
    assert_unstarted_frame_deadline(StagedInput::Current);
}

#[derive(Clone, Copy)]
enum StagedInput {
    Viewport,
    History,
    Current,
}

fn assert_unstarted_frame_deadline(staged: StagedInput) {
    let mut session = prepare_basic(2, 1);
    let format = session.input_format;
    let input = |pixels: [[f32; 4]; 2]| {
        EffectFloatFrame::from_pixels(
            EffectFrameExtent::new(2, 1),
            format,
            mondrian_core::ImageSampling::UNIT_SQUARE,
            pixels.to_vec(),
        )
        .expect("valid input")
    };
    let original = input([[0.25, 0.5, 0.75, 1.0], [0.5, 0.25, 0.0, 1.0]]);
    let discarded = input([[0.75, 0.0, 0.25, 1.0], [0.25, 0.5, 0.75, 1.0]]);
    let next = input([[0.5, 0.75, 0.0, 1.0], [0.25, 0.0, 0.5, 1.0]]);
    let timing = OpenFxRenderTiming {
        frame: 0.0,
        frame_rate: 24.0,
        first_frame: 0.0,
        last_frame: 24.0,
    };
    let parameters = BTreeMap::from([(
        "scale".to_owned(),
        OpenFxParameterBinding::constant(OpenFxParameterValue::Double(1.0)),
    )]);
    let initial = session.render(&timing, &parameters, &original, &mut || Ok(())).unwrap();
    assert_eq!(initial.pixels(), original.pixels());
    let first = session.take_feedback().expect("first feedback").snapshot;
    let process_id = session.process_id;
    let sequence = session.sequence;
    let reached = std::cell::Cell::new(false);
    let deadline = Instant::now() + Duration::from_secs(2);
    let sources = [source_frames::SourceFrame {
        time: timing.frame,
        x: 0,
        y: 0,
        frame: original.view(),
        rod: source_input::InputBounds::from_extent(0, 0, original.extent()).unwrap(),
        canonical_rod: [0.0, 0.0, 2.0, 1.0],
    }];
    let current;
    let mut request = FrameRequest::image(&discarded);
    match staged {
        StagedInput::Viewport => {}
        StagedInput::History => request.sources = &sources,
        StagedInput::Current => {
            let support = mondrian_effects::EffectImageSupport::rectangular_raster(
                request.extent,
                [0, 0],
                request.extent,
                request.sampling,
            )
            .unwrap();
            current = mondrian_effects::EffectFloatImage::from_frame(discarded.clone(), [0, 0])
                .unwrap()
                .with_support(support)
                .unwrap();
            request.input = Some(EffectFloatImageInput::Complete(current.view()));
        }
    }
    let with_source = !matches!(staged, StagedInput::Viewport);
    #[cfg(target_os = "macos")]
    let transferred = with_source && session.source_transfer.is_some();
    #[cfg(target_os = "windows")]
    let transferred = matches!(staged, StagedInput::Current);
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let transferred = false;
    let result = session.render_owned(
        &OpenFxRenderTiming { frame: 1.0, ..timing },
        &parameters,
        request,
        Some(deadline),
        RenderObservation {
            owner: &mut source_input::ClosureOwner {
                observe: &mut |_| Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable),
                memory: &mut |_| Ok(true),
            },
            gui: mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
            probe: &mut StopDuringRender {
                reached: &reached,
                at: if with_source {
                    StopAt::SourceStaged(deadline)
                } else {
                    StopAt::InputCopied(deadline)
                },
            },
        },
        reserve_native_output,
    );
    assert!(
        reached.get(),
        "input staging reached the selected stop boundary"
    );
    assert!(
        matches!(result, Err(OpenFxHostError::DeadlineExceeded)),
        "{result:?}"
    );
    assert_eq!(
        session.sequence, sequence,
        "no Render control bytes were sent"
    );
    assert_eq!(session.last_invocation, first.invocation());
    assert!(session.take_feedback().is_none());
    assert!(
        session.pending_inputs.is_empty(),
        "parent backing is released"
    );
    if transferred {
        assert_eq!(session.process.state, ProcessState::Settled);
        return;
    }
    assert_eq!(session.idle_reuse_sequence(), Some(sequence));
    let output = session
        .render(
            &OpenFxRenderTiming { frame: 2.0, ..timing },
            &parameters,
            &next,
            &mut || Ok(()),
        )
        .expect("next frame uses the original worker");
    assert_eq!(output.pixels(), next.pixels());
    let feedback = session.take_feedback().expect("next feedback").snapshot;
    assert_eq!(session.process_id, process_id);
    assert_eq!(feedback.native_owner(), first.native_owner());
    assert_eq!(feedback.invocation(), first.invocation() + 1);
    assert_eq!(session.sequence, sequence + 1);
    session.shutdown().expect("reused native worker settles");
}

#[test]
#[ignore = "requires pinned Product worker and official Basic binary"]
fn resident_final_publication_deadline_discards_admitted_frame_feedback() {
    actual_late_render(false);
}

#[test]
#[ignore = "requires pinned Product worker and official Basic binary"]
fn resident_settled_frame_reuses_owner_after_publication_deadline() {
    actual_late_render(true);
}

fn actual_late_render(scheduler_deadline: bool) {
    let mut session = prepare_basic(2, 1);
    let samples = [[0.25, 0.5, 0.75, 1.0], [0.5, 0.25, 0.0, 1.0]];
    let input = EffectFloatFrame::from_pixels(
        EffectFrameExtent::new(2, 1),
        session.input_format,
        mondrian_core::ImageSampling::UNIT_SQUARE,
        samples.to_vec(),
    )
    .expect("valid input");
    let timing = OpenFxRenderTiming {
        frame: 0.0,
        frame_rate: 24.0,
        first_frame: 0.0,
        last_frame: 24.0,
    };
    let parameters = BTreeMap::from([(
        "scale".to_owned(),
        OpenFxParameterBinding::constant(OpenFxParameterValue::Double(1.0)),
    )]);
    let output = session.render(&timing, &parameters, &input, &mut || Ok(())).unwrap();
    assert_eq!(output.pixels(), &samples);
    let first = session.take_feedback().expect("published frame feedback").snapshot;

    let process_id = session.process_id;
    let admitted = std::cell::Cell::new(false);
    let deadline = scheduler_deadline.then(|| Instant::now() + Duration::from_secs(2));
    let result = session.render_owned(
        &OpenFxRenderTiming { frame: 1.0, ..timing },
        &parameters,
        FrameRequest::image(&input),
        deadline,
        RenderObservation {
            owner: &mut source_input::ClosureOwner {
                observe: &mut |_| {
                    if admitted.get() && deadline.is_none() {
                        Err(OpenFxHostError::DeadlineExceeded)
                    } else {
                        Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable)
                    }
                },
                memory: &mut |_| Ok(true),
            },
            gui: mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
            probe: &mut StopDuringRender {
                reached: &admitted,
                at: StopAt::OutputAdmission(deadline),
            },
        },
        reserve_native_output,
    );
    assert!(admitted.get(), "native pixels reached output admission");
    assert!(
        matches!(result, Err(OpenFxHostError::DeadlineExceeded)),
        "{result:?}"
    );
    assert_eq!(session.native_owner, Some(first.native_owner()));
    assert_eq!(session.last_invocation, first.invocation() + 1);
    assert!(
        session.take_feedback().is_none(),
        "expired frame exposed successful feedback"
    );
    if scheduler_deadline {
        assert_eq!(
            session.settled_frame_stop_reuse_sequence(),
            Some(session.sequence)
        );
        assert_eq!(session.process.state, ProcessState::Running);
        assert!(session.pending_inputs.is_empty() && session.process.pending_output.is_none());
        let next = session
            .render(
                &OpenFxRenderTiming { frame: 2.0, ..timing },
                &parameters,
                &input,
                &mut || Ok(()),
            )
            .unwrap();
        assert_eq!(next.pixels(), &samples);
        let next = session.take_feedback().expect("next frame feedback").snapshot;
        assert_eq!(session.process_id, process_id);
        assert_eq!(next.native_owner(), first.native_owner());
        assert_eq!(next.invocation(), first.invocation() + 2);
        assert!(session.settled_frame_stop_reuse_sequence().is_none());
        session.shutdown().expect("same process settles after reuse");
    }
    assert_eq!(session.process.state, ProcessState::Settled);
}

#[test]
#[ignore = "requires pinned Product and Basic to supervise the controlled terminal fixture"]
fn canceled_terminal_releases_source_backing_before_os_exit_confirmation() {
    assert_stopped_source_backing(true, SubmissionStop::Cancel);
    assert_stopped_source_backing(false, SubmissionStop::Cancel);
}

#[test]
#[ignore = "requires pinned Product and Basic to supervise the controlled terminal fixture"]
fn submitted_expiry_transfers_the_original_source_backing_for_retirement() {
    assert_stopped_source_backing(true, SubmissionStop::ExpireInWriter);
    assert_stopped_source_backing(true, SubmissionStop::ExpireWaiting);
}

#[derive(Clone, Copy)]
enum SubmissionStop {
    Cancel,
    ExpireInWriter,
    ExpireWaiting,
}

fn assert_stopped_source_backing(matches_serial: bool, stop: SubmissionStop) {
    let mut session = prepare_basic(2, 1);
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let control = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (mut peer, _) = listener.accept().unwrap();
    configure(&peer, POLL).unwrap();
    configure(&control, POLL).unwrap();
    // Keep the actual process alive. Only its frame transport is replaced
    // so terminal order and serial are independent of native render timing.
    let _original_control = std::mem::replace(&mut session.control, control);
    let (sent, received) = std::sync::mpsc::channel();
    let responder = std::thread::spawn(move || {
        let deadline = Instant::now() + DEADLINE;
        let mut checkpoint = || check_owner(&mut || Ok(()), deadline);
        let render = read_packet::<Request>(&mut peer, &mut checkpoint).unwrap();
        let Request::Render { owner, sequence, sources: Some(sources), .. } = render else {
            panic!("expected committed Render with actual Source backing");
        };
        assert_eq!(sources.count(), 1);
        assert!(sources.bytes() > 0);
        sent.send(()).unwrap();
        let cancel = read_packet::<Request>(&mut peer, &mut checkpoint).unwrap();
        assert!(
            matches!(cancel, Request::Cancel { owner: current, sequence: serial }
                if current == owner && serial == sequence)
        );
        let sequence = if matches_serial {
            sequence
        } else {
            sequence - 1
        };
        write_packet(
            &mut peer,
            &Response::Canceled { owner, sequence, actions_closed: false },
            &mut checkpoint,
        )
        .unwrap();
    });
    let extent = EffectFrameExtent::new(2, 1);
    let input = EffectFloatFrame::from_pixels(
        extent,
        session.input_format,
        mondrian_core::ImageSampling::UNIT_SQUARE,
        vec![[0.25, 0.5, 0.75, 1.0]; 2],
    )
    .expect("valid current and supplied historical Source image");
    let source = source_frames::SourceFrame {
        time: 0.0,
        x: 0,
        y: 0,
        frame: input.view(),
        rod: source_input::InputBounds::from_extent(0, 0, extent).unwrap(),
        canonical_rod: [0.0, 0.0, 2.0, 1.0],
    };
    let reached = std::cell::Cell::new(false);
    let expire = !matches!(stop, SubmissionStop::Cancel);
    let deadline = expire.then(|| Instant::now() + Duration::from_secs(2));
    struct FixtureOwner<'a> {
        reached: &'a std::cell::Cell<bool>,
        stop: SubmissionStop,
        deadline: Option<Instant>,
        received: &'a std::sync::mpsc::Receiver<()>,
        expired_in_writer: bool,
    }
    impl source_input::RenderOwner for FixtureOwner<'_> {
        fn observe(
            &mut self,
            _: OpenFxRenderObservation<'_>,
        ) -> Result<mondrian_effects::EffectProcessorQuestionState, OpenFxHostError> {
            if self.reached.get() {
                match self.stop {
                    SubmissionStop::Cancel => return Err(OpenFxHostError::Canceled),
                    SubmissionStop::ExpireInWriter => {
                        // The peer must have decoded the complete request while
                        // the writer still owns its final checkpoint.
                        if self.received.recv_timeout(Duration::from_millis(100)).is_ok() {
                            self.expired_in_writer = true;
                            std::thread::sleep(
                                self.deadline.unwrap().saturating_duration_since(Instant::now()),
                            );
                        }
                    }
                    SubmissionStop::ExpireWaiting => {}
                }
            }
            Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable)
        }
        fn acquire_memory(&mut self, _: usize) -> Result<bool, OpenFxHostError> {
            Ok(true)
        }
        fn allows_expired_retirement(&self) -> bool {
            !matches!(self.stop, SubmissionStop::Cancel)
        }
    }
    session.process.cleanup_hooks = Some(CleanupHooks::default());
    let mut owner = FixtureOwner {
        reached: &reached,
        stop,
        deadline,
        received: &received,
        expired_in_writer: false,
    };
    let result = session.render_owned(
        &OpenFxRenderTiming {
            frame: 1.0,
            frame_rate: 24.0,
            first_frame: 0.0,
            last_frame: 24.0,
        },
        &BTreeMap::new(),
        FrameRequest { sources: &[source], ..FrameRequest::image(&input) },
        deadline,
        RenderObservation {
            owner: &mut owner,
            gui: mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
            probe: &mut StopDuringRender {
                reached: &reached,
                at: match stop {
                    SubmissionStop::ExpireInWriter => StopAt::DuringSubmission,
                    _ => StopAt::RequestCommitted(deadline),
                },
            },
        },
        reserve_native_output,
    );
    let hooks = session.process.cleanup_hooks.take().expect("injected OS refusal");
    let state_at_return = session.process.state;
    if expire {
        assert_eq!(session.pending_inputs.len(), 1);
        assert!(session
            .stopped_retirement_backing(
                mondrian_effects::EffectProcessorStopReason::DeadlineExpired
            )
            .is_some_and(|bytes| bytes >= 32));
        session.settle_stopped_invocation();
        assert!(
            matches!(result, Err(OpenFxHostError::DeadlineExceeded)),
            "{result:?}"
        );
    } else {
        assert!(
            matches!(result, Err(OpenFxHostError::Canceled)),
            "{result:?}"
        );
    }
    let sources_at_return = session.pending_inputs.len();
    session.process.terminate().expect("settle the same real child");
    responder.join().expect("controlled terminal exchanged");
    match stop {
        SubmissionStop::ExpireInWriter => assert!(owner.expired_in_writer && !reached.get()),
        _ => assert!(reached.get()),
    }
    assert_eq!(state_at_return, ProcessState::Retiring);
    assert_eq!(hooks.kills.get(), usize::from(!expire));
    assert_eq!(
        sources_at_return,
        usize::from(!matches_serial),
        "only the matching terminal ended the Source loan"
    );
    assert!(session.take_feedback().is_none());
}

fn actual_ingress_stop(reason: bool, stop_at: usize) {
    let (width, height) = (256, 257);
    let mut session = prepare_basic(width, height);
    let mut frame = EffectFloatFrame::from_pixels(
        EffectFrameExtent::new(width, height),
        session.input_format,
        mondrian_core::ImageSampling::UNIT_SQUARE,
        vec![[0.25, -0.5, 1.5, 0.25]; (width * height) as usize],
    )
    .expect("initial valid complete image");
    let last = frame.len() - 1;
    frame.pixels_mut()[last][0] = f32::NAN;
    session.viewport.as_mut().unwrap().mapping[..session.frame_bytes].fill(0xa5);
    let timing = OpenFxRenderTiming {
        frame: 0.0,
        frame_rate: 24.0,
        first_frame: 0.0,
        last_frame: 24.0,
    };
    let parameters = BTreeMap::from([(
        "scale".to_owned(),
        OpenFxParameterBinding::constant(OpenFxParameterValue::Double(1.0)),
    )]);
    let mut polls = 0;
    let mut reserved = false;
    let result = session.render_with_output_reservation(
        &timing,
        &parameters,
        &frame,
        &mut || {
            polls += 1;
            if polls == stop_at {
                if reason {
                    Err(OpenFxHostError::DeadlineExceeded)
                } else {
                    Err(OpenFxHostError::Canceled)
                }
            } else {
                Ok(())
            }
        },
        |pixels, count| {
            reserved = true;
            reserve_native_output(pixels, count)
        },
    );
    if reason {
        assert!(
            matches!(result, Err(OpenFxHostError::DeadlineExceeded)),
            "current deadline must precede invalid tail: {result:?}"
        );
    } else {
        assert!(
            matches!(result, Err(OpenFxHostError::Canceled)),
            "current cancel must precede invalid tail: {result:?}"
        );
    }
    assert_eq!(polls, stop_at);
    assert!(!reserved, "stopped ingress must precede output allocation");
    assert_eq!(
        session.sequence, 0,
        "no request/native invocation may advance"
    );
    assert!(
        session.viewport.as_ref().unwrap().mapping[..session.frame_bytes]
            .iter()
            .all(|byte| *byte == 0xa5),
        "no native source/image mutation"
    );
    session.shutdown().expect("join the sole ready worker");
}
#[test]
#[ignore = "requires a matching fresh pinned product/helper and official Basic; no sleeps"]
fn resident_ingress_current_cancel_wins_before_invalid_raster_scan() {
    const TEST: &str = "openfx_host::resident::ingress_owner_boundary_tests::resident_ingress_current_cancel_wins_before_invalid_raster_scan";
    if !super::super::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    actual_ingress_stop(false, 1);
}
#[test]
#[ignore = "requires a matching fresh pinned product/helper and official Basic; no sleeps"]
fn resident_ingress_deadline_polls_before_nonfinite_second_block() {
    const TEST: &str = "openfx_host::resident::ingress_owner_boundary_tests::resident_ingress_deadline_polls_before_nonfinite_second_block";
    if !super::super::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    actual_ingress_stop(true, 4);
}

#[test]
#[ignore = "requires a matching Product worker and official Basic"]
fn resident_cancel_precedes_worker_exit_at_render_checkpoint() {
    const TEST: &str = "openfx_host::resident::ingress_owner_boundary_tests::resident_cancel_precedes_worker_exit_at_render_checkpoint";
    if !super::super::shared_frame_tests::qualification_child(TEST, &[]) {
        return;
    }
    for canceled in [false, true] {
        let mut session = prepare_basic(1, 1);
        session.process.child.kill().expect("inject exit of this worker only");
        let deadline = Instant::now() + Duration::from_secs(5);
        while session.process.child.try_wait().unwrap().is_none() {
            assert!(
                Instant::now() < deadline,
                "worker exited within its test deadline"
            );
            thread::sleep(POLL);
        }
        // Reap the Child without updating the ProcessOwner state. At the
        // loop boundary the checkpoint and child exit are both observable.
        let when = OpenFxRenderTiming {
            frame: 0.0,
            frame_rate: 24.0,
            first_frame: 0.0,
            last_frame: 1.0,
        };
        let mut budget =
            question_budget::QuestionExecutionBudget::new(Instant::now() + DEADLINE, None);
        let result = session.await_render(
            RenderObservation {
                owner: &mut source_input::ClosureOwner {
                    observe: &mut |_| {
                        if canceled {
                            Err(OpenFxHostError::Canceled)
                        } else {
                            Ok(mondrian_effects::EffectProcessorQuestionState::Unavailable)
                        }
                    },
                    memory: &mut |_| panic!("the dead worker cannot request memory"),
                },
                gui: mondrian_effects::EffectProcessorGuiAdmission::CLOSED,
                probe: &mut (),
            },
            &mut budget,
            None,
            ExchangeInputs {
                timing: &when,
                sampling: mondrian_core::ImageSampling::UNIT_SQUARE,
                initial_source_count: 0,
                action: FrameAction::Pixels,
                named_inputs: None,
                borrowed_current: None,
                borrowed_history: &[],
            },
            RenderResources {
                held_input_bytes: &mut 0,
                input_metadata_bytes: 0,
                memory_admission: &mut None,
                suite_grant: &mut 0,
                target_refusal: &mut None,
                output_owner: None,
            },
        );

        assert!(session.process.state == ProcessState::Settled);
        match (canceled, result) {
            (true, Err(OpenFxHostError::Canceled)) => {}
            (false, Err(OpenFxHostError::WorkerFailed(reason)))
                if reason.contains("native session exited") => {}
            (_, Err(error)) => panic!("unexpected render wait failure: {error}"),
            (_, Ok(_)) => panic!("an exited worker cannot publish a render result"),
        }
        session.shutdown().expect("the original process is settled");
    }
}
