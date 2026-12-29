//! One interpreter process per job. Call on a background thread with a trusted
//! absolute worker path. The caller owns authorization and validates the reply.
use std::{
    io::{self, Read, Write},
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        OnceLock,
    },
    thread,
    time::{Duration, Instant},
};

pub mod batch;
pub mod batch_frame;
mod launch;
pub mod provider_compute;
pub mod script;
#[cfg(target_os = "linux")]
mod seccomp;
#[cfg(test)]
use launch::launch;
#[cfg(target_os = "macos")]
pub use launch::run_native_guard;
pub use launch::{
    await_provider_ready, read_provider_ready, recover_native_instance, retire_native_image,
    verify_provider_ready, NativeLaunch, Process, WebLaunch, Worker, WorkerLauncher,
};

// First launch of a newly installed image can spend several seconds in
// platform checks, before the interpreter receives any input.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(6);
const WORKER_TIMEOUT: Duration = Duration::from_secs(3);
pub const MAX_VALUES: usize = 64;
pub const MAX_MODULE: usize = 16 * 1024;
pub const WORKER_NAME: &str = "mondrian-extension-worker";
pub const WEB_PROVIDER_PROTOCOL: u32 = 2;

/// Service protocol numbers are used by both manifest negotiation and the
/// executable's readiness frame. A stale helper must fail before receiving
/// any document or project data.
pub fn provider_service_protocol(service: &str) -> u32 {
    if service == "web-ui" {
        WEB_PROVIDER_PROTOCOL
    } else {
        1
    }
}
pub const MAGIC: &[u8; 4] = b"MXW5";
/// Reserved for an interpreter rejection. A generic exit (including a
/// Windows TerminateProcess with status 1) is not a guest decision.
pub const EXIT_REJECTED: u8 = 65;
/// The worker could not install its process policy before receiving input.
/// Treat this like a launch error so it cannot suspend the invoking package.
pub const EXIT_UNAVAILABLE: u8 = 69;
pub const PROTOCOL_VERSION: u32 = (MAGIC[3] - b'0') as u32;

#[derive(Debug)]
pub enum Failure {
    InvalidInput,
    Cancelled,
    Deadline,
    Rejected,
    /// Abnormal termination rather than a normal rejection by the interpreter.
    Exited,
    BadReply,
    Io(io::Error),
}
impl From<io::Error> for Failure {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// The header carries shape only. A guest cannot name a project, object or grant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    Scalar { width: u8 },
    BatchV1 { reads: u8, writes: u8 },
}

impl Layout {
    fn width(self) -> usize {
        match self {
            Self::Scalar { width } => width as usize,
            Self::BatchV1 { .. } => batch::WIDTH,
        }
    }

    pub fn count(self, rows: u8) -> Option<usize> {
        let count = self.width() * usize::from(rows);
        match self {
            Self::Scalar { .. } => (1..=MAX_VALUES).contains(&count).then_some(count),
            Self::BatchV1 { reads, writes } => ((1..=batch::MAX_ROWS).contains(&usize::from(rows))
                && reads != 0
                && writes != 0
                && writes & !batch::ALL == 0)
                .then_some(count),
        }
    }

    fn header(self, rows: u8) -> [u8; 4] {
        match self {
            Self::Scalar { width } => [0, rows, width, 0],
            Self::BatchV1 { reads, writes } => [1, rows, reads, writes],
        }
    }

    pub fn parse([mode, rows, a, b]: [u8; 4]) -> Option<(Self, u8)> {
        let layout = match (mode, b) {
            (0, 0) => Self::Scalar { width: a },
            (1, _) => Self::BatchV1 { reads: a, writes: b },
            _ => return None,
        };
        layout.count(rows)?;
        Some((layout, rows))
    }

    /// Exact-time columns are a separate, input-only block after the visual rows.
    pub fn time_mask(self) -> u8 {
        match self {
            Self::Scalar { .. } => 0,
            Self::BatchV1 { reads, .. } => reads & batch::TIMES,
        }
    }

    fn valid(self, values: &[f32], output: bool) -> bool {
        let Self::BatchV1 { reads, writes } = self else {
            return values.iter().all(|n| n.is_finite());
        };
        let mask = if output { writes } else { reads & batch::ALL };
        values
            .as_chunks::<{ batch::WIDTH }>()
            .0
            .iter()
            .all(|row| batch::Clip::checked(*row, mask).is_some())
    }
}

pub fn evaluate(
    worker: &Path,
    module: &[u8],
    width: u8,
    values: &[f32],
    cancel: &AtomicBool,
) -> Result<Vec<f32>, Failure> {
    run(
        worker,
        module,
        Layout::Scalar { width },
        values,
        &[],
        cancel,
    )
}

/// Run one bounded command. Supply one time row per visual row only when
/// requested. The worker never returns timing or accepts timeline edits.
pub fn run(
    worker: &Path,
    module: &[u8],
    layout: Layout,
    values: &[f32],
    timing: &[batch::Timing],
    cancel: &AtomicBool,
) -> Result<Vec<f32>, Failure> {
    WorkerLauncher::default().run(worker, module, layout, values, timing, cancel)
}

impl WorkerLauncher {
    /// Run one bounded command. Supply one time row per visual row only when
    /// requested. The worker never returns timing or accepts timeline edits.
    pub fn run(
        self,
        worker: &Path,
        module: &[u8],
        layout: Layout,
        values: &[f32],
        timing: &[batch::Timing],
        cancel: &AtomicBool,
    ) -> Result<Vec<f32>, Failure> {
        if !worker.is_absolute() || !module.starts_with(b"\0asm") || module.len() > MAX_MODULE {
            return Err(Failure::InvalidInput);
        }
        let frame = encode_frame(layout, values, timing, module, false)?;
        if cancel.load(Ordering::Acquire) {
            return Err(Failure::Cancelled);
        }
        let deadline = Instant::now() + STARTUP_TIMEOUT;
        let child = self.interpreter(worker, None)?;
        let reply = exchange(child, frame, values.len() * 4, cancel, deadline)?;
        let values = reply
            .chunks_exact(4)
            .map(|chunk| f32::from_le_bytes(chunk.try_into().unwrap()))
            .collect::<Vec<_>>();
        layout.valid(&values, true).then_some(values).ok_or(Failure::BadReply)
    }
}

// Both language adapters project the same checked input lanes. Only the
// private worker dispatch byte differs.
fn validate_batch_input(
    layout: Layout,
    values: &[f32],
    timing: &[batch::Timing],
) -> Result<u8, Failure> {
    let rows = values
        .len()
        .checked_div(layout.width())
        .and_then(|n| u8::try_from(n).ok())
        .ok_or(Failure::InvalidInput)?;
    let time_mask = layout.time_mask();
    let time_rows = if time_mask == 0 { 0 } else { usize::from(rows) };
    if layout.count(rows) != Some(values.len())
        || !layout.valid(values, false)
        || timing.len() != time_rows
        || timing.iter().any(|t| t.mask() != time_mask)
    {
        return Err(Failure::InvalidInput);
    }
    Ok(rows)
}

fn encode_frame(
    layout: Layout,
    values: &[f32],
    timing: &[batch::Timing],
    code: &[u8],
    script: bool,
) -> Result<Vec<u8>, Failure> {
    let rows = validate_batch_input(layout, values, timing)?;
    if script && !matches!(layout, Layout::BatchV1 { .. }) {
        return Err(Failure::InvalidInput);
    }
    let mut frame = Vec::with_capacity(
        8 + values.len() * 4 + timing.len() * batch::TIME_WORDS * 8 + code.len(),
    );
    frame.extend_from_slice(MAGIC);
    let mut header = layout.header(rows);
    if script {
        header[0] = script::MODE;
    }
    frame.extend(header);
    for n in values {
        frame.extend(n.to_le_bytes());
    }
    for row in timing {
        for word in row.pack() {
            frame.extend(word.to_le_bytes());
        }
    }
    frame.extend_from_slice(code);
    Ok(frame)
}

/// The exported functions and memory required by one command.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Interface {
    Scalar,
    BatchV1,
    /// A batch with an appended input-only time block.
    TimedBatchV1,
}

/// Check a module in the same disposable interpreter used for execution.
/// This blocks the caller. No project data is sent and no guest export runs.
pub fn check_module(
    worker: &Path,
    module: &[u8],
    interface: Interface,
    cancel: &AtomicBool,
) -> Result<(), Failure> {
    WorkerLauncher::default().check_module(worker, module, interface, cancel)
}

impl WorkerLauncher {
    /// Check a module in the same disposable interpreter used for execution.
    /// This blocks the caller. No project data is sent and no guest export runs.
    pub fn check_module(
        self,
        worker: &Path,
        module: &[u8],
        interface: Interface,
        cancel: &AtomicBool,
    ) -> Result<(), Failure> {
        if !worker.is_absolute() || !module.starts_with(b"\0asm") || module.len() > MAX_MODULE {
            return Err(Failure::InvalidInput);
        }
        if cancel.load(Ordering::Acquire) {
            return Err(Failure::Cancelled);
        }
        let deadline = Instant::now() + STARTUP_TIMEOUT;
        let child = self.interpreter(worker, Some(interface))?;
        exchange(child, module.to_vec(), 0, cancel, deadline).map(|_| ())
    }
}

#[cfg(test)]
fn harness_child(name: &str, flag: &str) -> launch::Worker<std::process::Child> {
    launch::with_pipes(|input, output| {
        std::process::Command::new(std::env::current_exe()?)
            .args(["--exact", name])
            .env(flag, "1")
            .stdin(input)
            .stdout(output)
            .spawn()
    })
    .unwrap()
}

fn check_deadline(launch: Instant, job: Option<Instant>, now: Instant) -> Result<(), Failure> {
    match job {
        Some(end) if now >= end => Err(Failure::Deadline),
        None if now >= launch => Err(Failure::Io(io::Error::new(
            io::ErrorKind::TimedOut,
            "extension worker did not become ready",
        ))),
        _ => Ok(()),
    }
}

// Take ownership before starting the writer. Even a child that dies before
// reading the frame must be reaped and classified by its exit status.
fn exchange(
    child: launch::Worker<impl Process>,
    frame: Vec<u8>,
    expected: usize,
    cancel: &AtomicBool,
    launch_deadline: Instant,
) -> Result<Vec<u8>, Failure> {
    let reply = exchange_bounded(
        child,
        frame,
        expected,
        cancel,
        launch_deadline,
        Greeting::Interpreter,
        || true,
    )?;
    (reply.len() == expected).then_some(reply).ok_or(Failure::BadReply)
}

#[derive(Clone, Copy)]
enum Greeting<'a> {
    Interpreter,
    Provider(&'a str),
}

fn exchange_bounded(
    child: launch::Worker<impl Process>,
    frame: Vec<u8>,
    maximum: usize,
    cancel: &AtomicBool,
    launch_deadline: Instant,
    greeting: Greeting<'_>,
    authorize: impl Fn() -> bool + Sync,
) -> Result<Vec<u8>, Failure> {
    let launch::Worker { mut process, mut input, mut output } = child;
    // The interpreter consumes a complete frame before replying. Close its
    // input then read concurrently with process observation; diagnostics can
    // exceed pipe capacity. Cancellation still kills and reaps the worker.
    let job = OnceLock::new();
    let output = thread::scope(|scope| {
        let job = &job;
        let authorize = &authorize;
        let send = thread::Builder::new().name("extension-input".into()).spawn_scoped(
            scope,
            move || -> Result<_, Failure> {
                // The interpreter and public service have separate greetings.
                // No input crosses either boundary until it is verified.
                match greeting {
                    Greeting::Interpreter => {
                        let mut ready = [0; MAGIC.len()];
                        output.read_exact(&mut ready)?;
                        if &ready != MAGIC {
                            return Err(Failure::Io(io::Error::new(
                                io::ErrorKind::InvalidData,
                                "unexpected extension worker protocol",
                            )));
                        }
                    }
                    Greeting::Provider(service) => {
                        launch::read_provider_ready(&mut output, service)?
                    }
                }
                let now = Instant::now();
                check_deadline(launch_deadline, None, now)?;
                if cancel.load(Ordering::Acquire) || !authorize() {
                    return Err(Failure::Cancelled);
                }
                job.set(now + WORKER_TIMEOUT).expect("single input writer");
                input.write_all(&frame)?;
                drop(input);
                let mut reply = Vec::with_capacity(maximum.min(4096));
                output.take((maximum + 1) as u64).read_to_end(&mut reply)?;
                (reply.len() <= maximum).then_some(reply).ok_or(Failure::BadReply)
            },
        );
        let wait = || -> Result<(), Failure> {
            let mut check_authority_at = Instant::now();
            loop {
                if cancel.load(Ordering::Acquire) {
                    return Err(Failure::Cancelled);
                }
                let now = Instant::now();
                if now >= check_authority_at {
                    if !authorize() {
                        return Err(Failure::Cancelled);
                    }
                    check_authority_at = now + Duration::from_millis(100);
                }
                check_deadline(launch_deadline, job.get().copied(), now)?;
                if let Some(status) = process.status(false)? {
                    return if status.success() {
                        Ok(())
                    } else if matches!(greeting, Greeting::Interpreter)
                        && status.code() == Some(i32::from(EXIT_REJECTED))
                    {
                        if job.get().is_none() {
                            return Err(Failure::Io(io::Error::new(
                                io::ErrorKind::InvalidData,
                                "worker rejected the launch protocol",
                            )));
                        }
                        Err(Failure::Rejected)
                    } else if matches!(greeting, Greeting::Interpreter)
                        && status.code() == Some(i32::from(EXIT_UNAVAILABLE))
                    {
                        Err(Failure::Io(io::Error::new(
                            io::ErrorKind::Unsupported,
                            "could not enforce extension worker policy",
                        )))
                    } else {
                        Err(Failure::Exited)
                    };
                }
                thread::sleep(Duration::from_millis(2));
            }
        };
        let result = send.map_err(Failure::Io).and_then(|writer| {
            let mut wait = wait;
            wait()?;
            writer.join().map_err(|_| Failure::BadReply)?
        });
        if result.is_err() {
            let _ = process.kill();
            let _ = process.status(true);
        }
        result
    })?;
    Ok(output)
}

#[test]
#[ignore = "set MONDRIAN_EXTENSION_WORKER to the matching absolute worker path"]
fn worker_termination_is_distinct_from_guest_rejection() {
    let path = std::path::PathBuf::from(std::env::var_os("MONDRIAN_EXTENSION_WORKER").unwrap());
    assert!(path.is_absolute());
    let stop = AtomicBool::new(false);
    let mut child = launch(&path, None).unwrap();
    // Keep stdin open mid-header so even the fastest worker cannot finish.
    child.input.write_all(MAGIC).unwrap();
    child.process.kill().unwrap();
    assert!(matches!(
        exchange(
            child,
            vec![0; MAX_MODULE],
            4,
            &stop,
            Instant::now() + STARTUP_TIMEOUT
        ),
        Err(Failure::Exited)
    ));
    let run = |module: &[u8]| evaluate(&path, module, 1, &[2.], &stop);
    assert!(matches!(run(b"\0asm"), Err(Failure::Rejected)));
    // (func (export "transform") (param i32 f32) (result f32) local.get 1)
    let identity = b"\0asm\x01\0\0\0\x01\x07\x01\x60\x02\x7f\x7d\x01\x7d\x03\x02\x01\0\
        \x07\x0d\x01\x09transform\0\0\x0a\x06\x01\x04\0\x20\x01\x0b";
    assert_eq!(run(identity).unwrap(), [2.]);
}

#[test]
fn policy_failure_before_stdin_is_a_host_error() {
    const CHILD: &str = "MONDRIAN_TEST_POLICY_UNAVAILABLE";
    if std::env::var_os(CHILD).is_some() {
        std::process::exit(EXIT_UNAVAILABLE.into());
    }
    let name = thread::current().name().unwrap().to_owned();
    let child = harness_child(&name, CHILD);
    // Even if the pipe breaks mid-write, the launch failure takes priority.
    let result = exchange(
        child,
        vec![0; MAX_MODULE],
        4,
        &AtomicBool::new(false),
        Instant::now() + STARTUP_TIMEOUT,
    );
    assert!(matches!(result, Err(Failure::Io(e)) if e.kind() == io::ErrorKind::Unsupported));
}

#[test]
fn worker_launch_deadline_is_not_a_guest_execution_failure() {
    let launch = Instant::now() + STARTUP_TIMEOUT;
    assert!(matches!(check_deadline(launch,None,launch),
        Err(Failure::Io(e)) if e.kind() == io::ErrorKind::TimedOut));
    let ready = launch - WORKER_TIMEOUT / 2;
    let job = ready + WORKER_TIMEOUT;
    assert!(check_deadline(launch, Some(job), launch).is_ok());
    assert!(matches!(
        check_deadline(launch, Some(job), job),
        Err(Failure::Deadline)
    ));
}

#[test]
fn worker_wrong_handshake_receives_no_payload() {
    const CHILD: &str = "MONDRIAN_TEST_WRONG_HANDSHAKE";
    if std::env::var_os(CHILD).is_some() {
        let _ = std::io::stdout().write_all(b"NOPE");
        let _ = std::io::stdout().flush();
        let mut data = [0u8; 1];
        std::process::exit(if matches!(std::io::stdin().read(&mut data), Ok(0)) {
            0
        } else {
            1
        });
    }
    let name = thread::current().name().unwrap().to_owned();
    let child = harness_child(&name, CHILD);
    let result = exchange(
        child,
        vec![1; MAX_MODULE],
        0,
        &AtomicBool::new(false),
        Instant::now() + STARTUP_TIMEOUT,
    );
    assert!(matches!(result, Err(Failure::Io(e)) if e.kind()==io::ErrorKind::InvalidData));
}

#[test]
#[ignore = "requires the matching Worker, run this case alone to isolate inheritance"]
fn worker_does_not_keep_unrelated_pipes_open() {
    // Do not expose the deliberately inheritable test endpoint to other
    // tests spawning children in parallel.
    const ISOLATED: &str = "MONDRIAN_TEST_WORKER_PIPE";
    if std::env::var_os(ISOLATED).is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--ignored",
                "--nocapture",
            ])
            .env(ISOLATED, "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let path = std::path::PathBuf::from(std::env::var_os("MONDRIAN_EXTENSION_WORKER").unwrap());
    let (reader, mut writer) = std::io::pipe().unwrap();
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        // SAFETY: change only this test's live reader, leaving the writer private.
        assert_eq!(
            unsafe { libc::fcntl(reader.as_raw_fd(), libc::F_SETFD, 0) },
            0
        );
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::{SetHandleInformation, HANDLE_FLAG_INHERIT};
        // SAFETY: the test exclusively owns the handle through launch.
        let ok = unsafe {
            SetHandleInformation(
                reader.as_raw_handle(),
                HANDLE_FLAG_INHERIT,
                HANDLE_FLAG_INHERIT,
            )
        };
        assert_ne!(ok, 0);
    }
    let mut child = launch(&path, None).unwrap();
    drop(reader);
    let mut magic = [0; 4];
    let ready = child.output.read_exact(&mut magic);
    let result = writer.write(&[1]);
    let running = child.process.status(false).unwrap().is_none();
    let _ = child.process.kill();
    assert!(child.process.status(true).unwrap().is_some());
    ready.unwrap();
    assert_eq!(&magic, MAGIC);
    assert!(running);
    assert!(
        matches!(&result,Err(e) if e.kind()==io::ErrorKind::BrokenPipe),
        "unrelated writer: {result:?}"
    );
}
