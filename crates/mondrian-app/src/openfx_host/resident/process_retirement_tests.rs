use super::*;
use std::cell::RefCell;
use std::process::{Command, ExitStatus, Stdio};

const READY_ENV: &str = "MONDRIAN_OPENFX_RETIREMENT_FIXTURE_READY";
const EXIT_ENV: &str = "MONDRIAN_OPENFX_RETIREMENT_FIXTURE_EXIT";
const FIXTURE: &str =
    "openfx_host::resident::process_retirement_tests::owned_sleeping_child_fixture";

fn require_actual_job() {
    let mut inside = 0;
    // SAFETY: the current-process pseudo handle is valid; a null job asks
    // about any Job. `inside` is a live writable BOOL for this query only.
    // No handles are acquired or closed. The outer runner identifies the
    // actual owner Job; this local guard proves membership, not its identity.
    let ok = unsafe {
        windows_sys::Win32::System::JobObjects::IsProcessInJob(
            windows_sys::Win32::System::Threading::GetCurrentProcess(),
            std::ptr::null_mut(),
            &mut inside,
        )
    };
    assert_ne!(ok, 0, "Job query failed: {}", io::Error::last_os_error());
    assert_ne!(
        inside, 0,
        "requires an actual outer owner Job before spawning"
    );
}

#[test]
#[ignore = "direct child fixture; invoke only through a Job-contained retirement test"]
fn owned_sleeping_child_fixture() {
    require_actual_job();
    let ready = PathBuf::from(std::env::var_os(READY_ENV).expect("exclusive ready path"));
    let exit = PathBuf::from(std::env::var_os(EXIT_ENV).expect("exclusive exit path"));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(ready)
        .expect("create-only readiness marker");
    writeln!(file, "{}", std::process::id()).expect("complete readiness marker");
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if exit.exists() {
            std::process::exit(7);
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("outer owner failed to settle its sleeping child");
}

pub(super) fn sleeping_owner() -> (ProcessOwner, tempfile::TempDir) {
    require_actual_job();
    let directory = tempfile::tempdir().expect("exclusive child markers");
    let ready = directory.path().join("ready");
    let child = Command::new(std::env::current_exe().expect("current libtest executable"))
        .args([
            "--exact",
            FIXTURE,
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(READY_ENV, &ready)
        .env(EXIT_ENV, directory.path().join("exit"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn actual inherited-Job child");
    // Wrap immediately: all later assertion/unwind paths use the same
    // production cleanup, never ignored kill followed by unconditional wait.
    let mut owner = ProcessOwner {
        child,
        binary: None,
        instance_lease: None,
        described_instance_policy: None,
        render_lease: None,
        pending_output: None,
        state: ProcessState::Running,
        close_trace: close_observation::Trace::default(),
        cleanup_hooks: None,
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(Instant::now() < deadline, "child readiness deadline");
        assert!(owner.child.try_wait().expect("observe startup").is_none());
        if let Ok(marker) = std::fs::read_to_string(&ready)
            && let Ok(pid) = marker.trim().parse::<u32>()
        {
            assert_eq!(
                pid,
                owner.child.id(),
                "marker belongs to exact retained Child"
            );
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    (owner, directory)
}

fn await_exit(child: &mut Child) -> ExitStatus {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(
            Instant::now() < deadline,
            "actual exit observation deadline"
        );
        if let Some(status) = child.try_wait().expect("nonblocking exit observation") {
            return status;
        }
        thread::sleep(Duration::from_millis(5));
    }
}

pub(super) fn request_natural_exit(directory: &tempfile::TempDir) {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(directory.path().join("exit"))
        .expect("create-only natural exit request");
}

fn refusal_text(result: Result<(), OpenFxHostError>, pid: u32) -> String {
    let Err(OpenFxHostError::Unavailable(text)) = result else {
        panic!("expected exact typed unconfirmed cleanup refusal: {result:?}");
    };
    assert!(text.contains(&format!("pid={pid}")), "{text}");
    text
}

pub(super) fn assert_settled_idempotent(owner: &mut ProcessOwner) {
    assert_eq!(owner.state, ProcessState::Settled);
    owner
        .terminate_with(
            |_| panic!("settled owner must not observe again"),
            |_| panic!("settled owner must not kill again"),
            |_| panic!("settled owner must not wait again"),
        )
        .expect("idempotent settlement");
    assert!(owner.child.try_wait().expect("actual child exit retained").is_some());
}

#[test]
#[ignore = "requires actual outer owner Job; existing held-child fixture only"]
fn resident_event_wait_keeps_held_child_then_observes_same_natural_exit() {
    let (mut owner, directory) = sleeping_owner();
    let pid = owner.child.id();
    let mut queries = close_observation::ExitQueryProbe::default();
    assert!(
        retirement_wait::wait_for_exit(&mut owner.child, Duration::ZERO, Some(&mut queries))
            .expect("finite held-child timeout")
            .is_none()
    );
    assert_eq!(owner.state, ProcessState::Running);
    assert_eq!(owner.child.id(), pid);
    assert!(owner.child.try_wait().expect("timeout did not kill the child").is_none());
    request_natural_exit(&directory);
    // The existing fixture uses this five-second exit boundary; this is not
    // a new product shutdown budget or an exit-performance qualification.
    let deadline = Instant::now() + Duration::from_secs(5);
    let observed = loop {
        if let Some(observed) = observe_retirement_exit(deadline, Instant::now, || {
            retirement_wait::wait_for_exit(
                &mut owner.child,
                deadline.saturating_duration_since(Instant::now()),
                Some(&mut queries),
            )
        })
        .expect("same borrowed handle waits only until the original fixture deadline")
        {
            break observed;
        }
    };
    assert_eq!(owner.child.id(), pid);
    assert_eq!(observed.status.code(), Some(7));
    owner.confirmed_exit();
    assert!(
        matches!(observed.graceful, Err(OpenFxHostError::WorkerFailed(detail))
        if detail == observed.status.to_string())
    );
    assert_settled_idempotent(&mut owner);
}

#[test]
#[ignore = "requires actual outer owner Job; spawns one owned native OS child"]
fn resident_process_initial_exit_settles_without_kill_or_wait() {
    let (mut owner, directory) = sleeping_owner();
    request_natural_exit(&directory);
    assert_eq!(await_exit(&mut owner.child).code(), Some(7));
    let trace = RefCell::new(Vec::new());
    let mut cleanup_probe = close_observation::CleanupProbe::new(true);
    owner
        .terminate_with_probe(
            |child| {
                trace.borrow_mut().push("observe");
                child.try_wait()
            },
            |_| panic!("initial exit must not kill"),
            |_| panic!("initial exit must not wait"),
            &mut cleanup_probe,
        )
        .expect("actual initially exited child");
    assert_eq!(trace.into_inner(), ["observe"]);
    let (result, flags, value) =
        cleanup_probe.operation(close_observation::CleanupStep::InitialObservation);
    assert_eq!((result, flags & !1, value), (2, 2, 7));
    for step in [
        close_observation::CleanupStep::Kill,
        close_observation::CleanupStep::FinalObservation,
        close_observation::CleanupStep::Wait,
    ] {
        assert_eq!(cleanup_probe.operation(step), (0, 0, 0));
    }
    assert_settled_idempotent(&mut owner);
}

#[test]
#[ignore = "requires actual outer owner Job; refusal injection with actual live retained child"]
fn resident_process_refused_live_kill_retains_child_and_retry_settles() {
    let (mut owner, _directory) = sleeping_owner();
    let pid = owner.child.id();
    let trace = RefCell::new(Vec::new());
    let result = owner.terminate_with(
        |child| {
            trace.borrow_mut().push("observe");
            child.try_wait()
        },
        |_| {
            trace.borrow_mut().push("kill");
            Err(io::Error::from_raw_os_error(5))
        },
        |_| panic!("unconfirmed failed kill must never wait"),
    );
    let text = refusal_text(result, pid);
    assert!(
        text.contains("raw_os=Some(5)") && text.contains("child still running"),
        "{text}"
    );
    assert_eq!(trace.into_inner(), ["observe", "kill", "observe"]);
    assert_eq!(owner.state, ProcessState::Retiring);
    assert_eq!(owner.child.id(), pid);
    assert!(owner.child.try_wait().expect("actual refusal retained live child").is_none());
    assert!(matches!(
        owner.check_liveness(),
        Err(OpenFxHostError::Unavailable(_))
    ));
    assert_eq!(owner.state, ProcessState::Retiring, "no re-admission");
    owner.terminate().expect("real kill/reap retry");
    assert_settled_idempotent(&mut owner);
}

#[test]
#[ignore = "requires actual outer owner Job; actual natural exit after controlled kill refusal"]
fn resident_process_refused_kill_exit_race_observes_settlement_without_wait() {
    let (mut owner, directory) = sleeping_owner();
    let trace = RefCell::new(Vec::new());
    owner
        .terminate_with(
            |child| {
                trace.borrow_mut().push("observe");
                child.try_wait()
            },
            |child| {
                trace.borrow_mut().push("kill");
                request_natural_exit(&directory);
                assert_eq!(await_exit(child).code(), Some(7));
                Err(io::Error::from_raw_os_error(5))
            },
            |_| panic!("refused kill with confirmed exit must not wait"),
        )
        .expect("same actual child exited naturally before post-kill observation");
    assert_eq!(trace.into_inner(), ["observe", "kill", "observe"]);
    assert_settled_idempotent(&mut owner);
}

#[test]
#[ignore = "requires actual outer owner Job; observation/kill failure injection"]
fn resident_process_observation_and_kill_errors_preserve_stages_and_retirement() {
    let (mut owner, _directory) = sleeping_owner();
    let trace = RefCell::new(Vec::new());
    let mut cleanup_probe = close_observation::CleanupProbe::new(true);
    let mut observations = 0;
    let result = owner.terminate_with_probe(
        |_| {
            trace.borrow_mut().push("observe");
            observations += 1;
            Err(io::Error::from_raw_os_error(if observations == 1 {
                87
            } else {
                6
            }))
        },
        |_| {
            trace.borrow_mut().push("kill");
            Err(io::Error::from_raw_os_error(5))
        },
        |_| panic!("failed observations/refused kill must not wait"),
        &mut cleanup_probe,
    );
    let text = refusal_text(result, owner.child.id());
    for evidence in [
        "initial try_wait=failed",
        "post-kill try_wait failed",
        "raw_os=Some(87)",
        "raw_os=Some(6)",
        "raw_os=Some(5)",
    ] {
        assert!(text.contains(evidence), "missing {evidence}: {text}");
    }
    assert_eq!(trace.into_inner(), ["observe", "kill", "observe"]);
    for (step, raw_os) in [
        (close_observation::CleanupStep::InitialObservation, 87),
        (close_observation::CleanupStep::Kill, 5),
        (close_observation::CleanupStep::FinalObservation, 6),
    ] {
        let (result, flags, value) = cleanup_probe.operation(step);
        assert_eq!((result, flags & !1, value), (4, 8, raw_os));
    }
    assert_eq!(
        cleanup_probe.operation(close_observation::CleanupStep::Wait),
        (0, 0, 0)
    );
    assert_eq!(owner.state, ProcessState::Retiring);
    assert!(owner.child.try_wait().expect("injection retained actual live child").is_none());
    assert!(matches!(
        owner.check_liveness(),
        Err(OpenFxHostError::Unavailable(_))
    ));
    owner.terminate().expect("real cleanup after controlled OS errors");
    assert_settled_idempotent(&mut owner);
}

#[test]
#[ignore = "requires actual outer owner Job; real kill with controlled reap failure"]
fn resident_process_successful_kill_failed_wait_retains_then_observes_exit() {
    let (mut owner, _directory) = sleeping_owner();
    let trace = RefCell::new(Vec::new());
    let mut cleanup_probe = close_observation::CleanupProbe::new(true);
    let result = owner.terminate_with_probe(
        |child| {
            trace.borrow_mut().push("observe");
            child.try_wait()
        },
        |child| {
            trace.borrow_mut().push("kill");
            child.kill()
        },
        |_| {
            trace.borrow_mut().push("wait");
            Err(io::Error::from_raw_os_error(6))
        },
        &mut cleanup_probe,
    );
    let text = refusal_text(result, owner.child.id());
    assert!(
        text.contains("reap failed") && text.contains("raw_os=Some(6)"),
        "{text}"
    );
    assert_eq!(trace.into_inner(), ["observe", "kill", "wait"]);
    let (result, flags, value) = cleanup_probe.operation(close_observation::CleanupStep::Wait);
    assert_eq!((result, flags & !1, value), (4, 8, 6));
    assert_eq!(
        cleanup_probe.operation(close_observation::CleanupStep::FinalObservation),
        (0, 0, 0)
    );
    assert_eq!(owner.state, ProcessState::Retiring);
    await_exit(&mut owner.child);
    owner
        .terminate_with(
            Child::try_wait,
            |_| panic!("exit retry must not kill"),
            |_| panic!("exit retry must not wait"),
        )
        .expect("actual exit observation settles failed reap");
    assert_settled_idempotent(&mut owner);
}

#[test]
#[ignore = "requires actual outer owner Job; accepted-but-pending kill with real retained Child"]
fn resident_termination_wait_deadline_retains_child_and_records_cleanup_failure() {
    let (mut owner, directory) = sleeping_owner();
    let pid = owner.child.id();
    let mut probe = close_observation::CleanupProbe::new(true);
    // Accepted kill is injected; the real Child remains held on its original
    // marker. The production cleanup wait must return without claiming exit.
    let result = owner.terminate_with_probe(
        Child::try_wait,
        |_| Ok(()),
        ProcessOwner::wait_after_kill,
        &mut probe,
    );
    let text = refusal_text(result, pid);
    assert!(
        text.contains("reap failed") && text.contains("TimedOut"),
        "{text}"
    );
    assert_eq!(owner.state, ProcessState::Retiring);
    assert_eq!(owner.child.id(), pid);
    assert!(owner.child.try_wait().expect("same Child remains live").is_none());
    assert!(directory.path().is_dir());
    assert!(matches!(
        owner.check_liveness(),
        Err(OpenFxHostError::Unavailable(_))
    ));
    let (result, flags, value) = probe.operation(close_observation::CleanupStep::Wait);
    assert_eq!((result, flags & !1, value), (4, 0, 0));
    assert_eq!(probe.operation(close_observation::CleanupStep::Kill).0, 3);
    assert_eq!(
        probe.operation(close_observation::CleanupStep::FinalObservation),
        (0, 0, 0)
    );
    owner.terminate().expect("actual kill and bounded reap on the original owner");
    assert_eq!(owner.child.id(), pid);
    assert_settled_idempotent(&mut owner);
}

#[test]
#[ignore = "requires actual outer owner Job; real kill and real reap"]
fn resident_process_successful_kill_and_wait_settles_once() {
    let (mut owner, _directory) = sleeping_owner();
    let trace = RefCell::new(Vec::new());
    let mut cleanup_probe = close_observation::CleanupProbe::new(true);
    owner
        .terminate_with_probe(
            |child| {
                trace.borrow_mut().push("observe");
                child.try_wait()
            },
            |child| {
                trace.borrow_mut().push("kill");
                child.kill()
            },
            |child| {
                trace.borrow_mut().push("wait");
                child.wait()
            },
            &mut cleanup_probe,
        )
        .expect("real actual child kill and reap");
    assert_eq!(trace.into_inner(), ["observe", "kill", "wait"]);
    assert_eq!(
        cleanup_probe.operation(close_observation::CleanupStep::InitialObservation).0,
        1
    );
    assert_eq!(
        cleanup_probe.operation(close_observation::CleanupStep::Kill).0,
        3
    );
    assert_eq!(
        cleanup_probe.operation(close_observation::CleanupStep::Wait).0,
        2
    );
    assert_eq!(
        cleanup_probe.operation(close_observation::CleanupStep::FinalObservation),
        (0, 0, 0)
    );
    assert_settled_idempotent(&mut owner);
}

// Real shutdown transport/mapping and an actual retained Child. This does
// not claim native OFX Ready/Render for the controlled TCP session.
fn shutdown_primary_after_cleanup_refusal(wrong_response: bool) {
    let (process, _directory) = sleeping_owner();
    let pid = process.child.id();
    let listener =
        TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).expect("exclusive shutdown endpoint");
    let control = TcpStream::connect(listener.local_addr().expect("endpoint"))
        .expect("real shutdown control");
    let (mut peer, _) = listener.accept().expect("real shutdown peer");
    configure(&control, POLL).expect("bounded session control");
    configure(&peer, POLL).expect("bounded peer control");
    let file = tempfile::NamedTempFile::new().expect("retained frame file");
    file.as_file().set_len(32).expect("one input and output pixel");
    // SAFETY: this same exact-sized file remains owned by the session.
    let mut shared =
        unsafe { MmapOptions::new().len(32).map_mut(file.as_file()) }.expect("real shared mapping");
    shared.fill(0xa5);
    let mut session = OpenFxFilterSession {
        process,
        pending_inputs: Vec::new(),
        #[cfg(target_os = "macos")]
        source_transfer: None,
        control,
        viewport: Some(ViewportBacking { mapping: shared, file }),
        plugin_identifier: "org.mondrian.test.process-owner".into(),
        width: 1,
        height: 1,
        frame_bytes: 16,
        sequence: 0,
        input_format: mondrian_effects::EffectValueFormat::new(
            mondrian_effects::EffectWorkingPrecision::Float32,
            mondrian_effects::EffectColorDomain::SceneLinearRgb,
            mondrian_core::ColorFrameAlpha::StraightFloat,
        ),
        render_mode: OpenFxRenderMode::Independent,
        backend: OpenFxRenderBackend::Cpu,
        viewer_overlay: OpenFxOverlayMode::Disabled,
        callback_capacity: 1,
        parameter_bytes_support: OpenFxBytesSupport::Disabled,
        worker_residency: WorkerResidency::default(),
        confirmed_bytes: parameter_bytes::Confirmed::default(),
        interaction_frame: None,
        legacy_overlay_prepared: false,
        next_viewer_edit_sequence: None,
        context: OpenFxContext::Filter,
        owner: mondrian_core::EffectProcessorOwnerId::new(),
        input_layout: OpenFxInputLayout::Source,
        process_id: std::num::NonZeroU32::new(pid).expect("actual child PID"),
        native_owner: None,
        last_invocation: 0,
        settled_late_sequence: None,
        stopped_retirement: None,
        persistent_revision: 0,
        progress_generation: 0,
        feedback: None,
        response_reader: pump::PacketReader::acquire().expect("original response reader"),
        request_writer: pump::PacketWriter::acquire().expect("original request writer"),
    };
    if wrong_response {
        write_packet(
            &mut peer,
            &Response::Connected { version: VERSION, nonce: "not-closed".to_owned() },
            &mut || Ok(()),
        )
        .expect("real wrong response packet");
    }
    session.process.cleanup_hooks = Some(CleanupHooks::default());
    let result = session.shutdown();
    let hooks = session.process.cleanup_hooks.take().expect("cleanup refusal installed");
    let state_after_failure = session.process.state;
    let pid_after_failure = session.process.child.id();
    let live_after_failure = session.process.child.try_wait().expect("observe exact child");
    let refused_readmission = session.process.check_liveness();
    // Before the intentional baseline assertion, reap this same original
    // owner for real. A target RED must not create a second Job/outlive RED.
    session.process.terminate().expect("same owner actual kill/reap retry");
    assert_settled_idempotent(&mut session.process);
    let read_deadline = Instant::now() + Duration::from_secs(5);
    let request: Request = read_packet(&mut peer, &mut || {
        check_owner(&mut || Ok(()), read_deadline)
    })
    .expect("original Shutdown actually crossed TCP");
    assert!(matches!(request, Request::Shutdown {}));
    assert_eq!(state_after_failure, ProcessState::Retiring);
    assert_eq!(pid_after_failure, pid);
    assert!(
        live_after_failure.is_none(),
        "refusal retained the same live child"
    );
    assert!(matches!(
        refused_readmission,
        Err(OpenFxHostError::Unavailable(_))
    ));
    assert_eq!(hooks.observations.get(), 2);
    assert_eq!(hooks.kills.get(), 1);
    assert_eq!(session.sequence, 0);
    assert_eq!(session.native_owner, None);
    assert_eq!(session.last_invocation, 0);
    assert!(session.viewport.as_ref().unwrap().mapping.iter().all(|byte| *byte == 0xa5));
    if wrong_response {
        assert!(
            matches!(result, Err(OpenFxHostError::Unavailable(ref detail))
                if detail == "native session did not close"),
            "OFX shutdown primary response detail must survive cleanup refusal: {result:?}"
        );
    } else {
        assert!(
            matches!(result, Err(OpenFxHostError::DeadlineExceeded)),
            "OFX shutdown primary DeadlineExceeded must survive cleanup refusal: {result:?}"
        );
    }
    session.shutdown().expect("settled shutdown remains idempotent");
}

#[test]
#[ignore = "requires actual outer owner Job; real TCP shutdown deadline plus OS cleanup refusal"]
fn resident_shutdown_deadline_preserves_primary_after_cleanup_refusal() {
    shutdown_primary_after_cleanup_refusal(false);
}

#[test]
#[ignore = "requires actual outer owner Job; real wrong shutdown response plus OS cleanup refusal"]
fn resident_shutdown_wrong_response_preserves_primary_after_cleanup_refusal() {
    shutdown_primary_after_cleanup_refusal(true);
}

#[test]
#[ignore = "requires actual outer owner Job, pinned product worker and official Basic"]
fn resident_render_cancel_preserves_primary_after_cleanup_refusal() {
    require_actual_job();
    let helper =
        PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").expect("pinned product"));
    let binary = PathBuf::from(
        std::env::var_os("MONDRIAN_OPENFX_REFERENCE_BINARY").expect("official Basic"),
    );
    let inspection =
        crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).expect("actual inspection");
    let format = mondrian_effects::EffectValueFormat::new(
        mondrian_effects::EffectWorkingPrecision::Float32,
        mondrian_effects::EffectColorDomain::SceneLinearRgb,
        mondrian_core::ColorFrameAlpha::StraightFloat,
    );
    let input = EffectFloatFrame::from_pixels(
        mondrian_effects::EffectFrameExtent::new(1, 1),
        format,
        mondrian_core::ImageSampling::UNIT_SQUARE,
        vec![[0.25, 0.5, 0.75, 0.5]],
    )
    .expect("authored frame");
    let mut session = OpenFxFilterSession::prepare(
        &helper,
        &inspection,
        "uk.co.thefoundry.BasicGainPlugin",
        1,
        1,
        format,
        mondrian_effects::EffectProjectGeometry::new(
            1,
            1,
            mondrian_core::SampleAspectRatio::SQUARE,
        )
        .expect("explicit owner project geometry"),
        &mut || Ok(()),
    )
    .expect("actual native Ready");
    let pid = session.process.child.id();
    session.viewport.as_mut().unwrap().mapping.fill(0xa5);
    session.process.cleanup_hooks = Some(CleanupHooks::default());
    let result = session.render(
        &OpenFxRenderTiming {
            frame: 0.0,
            frame_rate: 24.0,
            first_frame: 0.0,
            last_frame: 24.0,
        },
        &BTreeMap::new(),
        &input,
        &mut || Err(OpenFxHostError::Canceled),
    );
    let hooks = session.process.cleanup_hooks.take().expect("cleanup refusal installed");
    let state_after_failure = session.process.state;
    let pid_after_failure = session.process.child.id();
    let live_after_failure = session.process.child.try_wait().expect("observe exact child");
    let refused_readmission = session.process.check_liveness();
    session.process.terminate().expect("same owner actual native kill/reap retry");
    assert_settled_idempotent(&mut session.process);
    assert_eq!(state_after_failure, ProcessState::Retiring);
    assert_eq!(pid_after_failure, pid);
    assert!(live_after_failure.is_none());
    assert!(matches!(
        refused_readmission,
        Err(OpenFxHostError::Unavailable(_))
    ));
    assert_eq!(hooks.observations.get(), 2);
    assert_eq!(hooks.kills.get(), 1);
    assert_eq!(session.sequence, 0);
    assert_eq!(session.native_owner, None);
    assert_eq!(session.last_invocation, 0);
    assert!(session.viewport.as_ref().unwrap().mapping.iter().all(|byte| *byte == 0xa5));
    assert_eq!(input.pixels(), &[[0.25, 0.5, 0.75, 0.5]]);
    assert!(
        matches!(result, Err(OpenFxHostError::Canceled)),
        "OFX render admission primary Canceled must survive cleanup refusal: {result:?}"
    );
    session.shutdown().expect("settled shutdown remains idempotent");
}

#[test]
#[ignore = "requires actual outer owner Job, pinned product worker and official Basic"]
fn resident_retiring_session_refuses_render_and_shutdown_skips_control_packet() {
    require_actual_job();
    let helper =
        PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_TEST_HELPER").expect("pinned product"));
    let binary = PathBuf::from(
        std::env::var_os("MONDRIAN_OPENFX_REFERENCE_BINARY").expect("official Basic"),
    );
    let inspection =
        crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).expect("actual inspection");
    let format = mondrian_effects::EffectValueFormat::new(
        mondrian_effects::EffectWorkingPrecision::Float32,
        mondrian_effects::EffectColorDomain::SceneLinearRgb,
        mondrian_core::ColorFrameAlpha::StraightFloat,
    );
    let input = EffectFloatFrame::from_pixels(
        mondrian_effects::EffectFrameExtent::new(1, 1),
        format,
        mondrian_core::ImageSampling::UNIT_SQUARE,
        vec![[0.25, 0.5, 0.75, 0.5]],
    )
    .expect("authored frame");
    let mut session = OpenFxFilterSession::prepare(
        &helper,
        &inspection,
        "uk.co.thefoundry.BasicGainPlugin",
        1,
        1,
        format,
        mondrian_effects::EffectProjectGeometry::new(
            1,
            1,
            mondrian_core::SampleAspectRatio::SQUARE,
        )
        .expect("explicit owner project geometry"),
        &mut || Ok(()),
    )
    .expect("actual native session");
    let pid = session.process.child.id();
    let native_owner = session.native_owner;
    let last_invocation = session.last_invocation;
    session.viewport.as_mut().unwrap().mapping.fill(0xa5);
    let result = session.process.terminate_with(
        Child::try_wait,
        |_| Err(io::Error::from_raw_os_error(5)),
        |_| panic!("refused live kill must not wait"),
    );
    refusal_text(result, pid);
    assert_eq!(session.process.state, ProcessState::Retiring);
    assert!(session
        .process
        .child
        .try_wait()
        .expect("actual retained native child")
        .is_none());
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
    let output = session.render(&timing, &parameters, &input, &mut || Ok(()));
    assert!(
        matches!(output, Err(OpenFxHostError::Unavailable(_))),
        "retired work refused: {output:?}"
    );
    assert_eq!(session.sequence, 0);
    assert_eq!(session.process.child.id(), pid);
    assert_eq!(session.native_owner, native_owner);
    assert_eq!(session.last_invocation, last_invocation);
    assert!(
        session.viewport.as_ref().unwrap().mapping.iter().all(|byte| *byte == 0xa5),
        "no native/shared frame mutation"
    );
    // Closing this write half makes a mistakenly submitted Shutdown packet
    // fail. Retiring cleanup must go straight to its retained Child instead.
    session
        .control
        .shutdown(std::net::Shutdown::Write)
        .expect("close local control writer");
    session.shutdown().expect("retiring cleanup sends no control packet");
    assert_settled_idempotent(&mut session.process);
    session.shutdown().expect("session shutdown is idempotent");
}
