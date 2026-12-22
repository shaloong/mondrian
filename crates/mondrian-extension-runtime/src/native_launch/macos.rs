//! Seatbelt applies before the native image is executed. On systems without
//! this launcher the capability is unavailable. The parent's watchdog uses
//! the physical footprint because Darwin lacks an enforceable RLIMIT_AS.
use super::*;
use crate::launch::{group::Child, Launch};
use std::{
    ffi::OsString,
    os::fd::{AsFd, BorrowedFd},
    process::ExitStatus,
};

const POLICY: &str = r#"(version 1)
(deny default)
(allow process-exec (literal (param "WORKER")))
(allow file-read* (subpath "/System/Library") (subpath "/usr/lib")
    (subpath "/private/var/db/dyld") (literal (param "WORKER")) (literal "/") (literal "/dev/null"))
(allow file-map-executable (subpath "/System/Library") (subpath "/usr/lib")
    (subpath "/private/var/db/dyld") (literal (param "WORKER")))
(allow sysctl-read)
"#;

const BOOTSTRAP: &str = "ulimit -c 0 && ulimit -f 0 && ulimit -t \"$1\" && shift && exec \"$@\"";

pub(super) struct Confined(Child);
impl Process for Confined {
    fn status(&mut self, blocking: bool) -> io::Result<Option<ExitStatus>> {
        let status = self.0.status(blocking)?;
        if status.is_some() {
            return Ok(status);
        }
        let pid = self.0.pid().ok_or(io::ErrorKind::NotFound)?;
        // SAFETY: we own this unreaped process, and libproc writes only the
        // matching initialized RUSAGE_INFO_V0 record.
        let mut info: libc::rusage_info_v0 = unsafe { std::mem::zeroed() };
        if unsafe { libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V0, (&raw mut info).cast()) } != 0
        {
            let error = io::Error::last_os_error();
            return self.0.status(false)?.map_or(Err(error), |exit| Ok(Some(exit)));
        }
        if info.ri_phys_footprint > MEMORY_BYTES as u64 {
            self.0.kill_owned()?;
            return Err(io::ErrorKind::OutOfMemory.into());
        }
        Ok(None)
    }
    fn kill(&mut self) -> io::Result<()> {
        self.0.kill_owned()
    }
}

impl Drop for Confined {
    fn drop(&mut self) {
        let stopped = self.0.kill_owned().is_ok();
        let _ = self.0.status(stopped);
    }
}

// A dedicated trusted process owns the real native child. Only the host
// retains the lifetime writer. Closing it (including SIGKILL of the host)
// wakes the guardian, which kills and reaps its exact child before exiting.
pub(super) struct Guarded {
    guard: Child,
    control: Option<PipeWriter>,
}

impl Process for Guarded {
    fn status(&mut self, blocking: bool) -> io::Result<Option<ExitStatus>> {
        self.guard.status(blocking)
    }
    fn kill(&mut self) -> io::Result<()> {
        self.control.take();
        Ok(())
    }
}

impl Drop for Guarded {
    fn drop(&mut self) {
        self.control.take();
        let _ = self.guard.status(true);
    }
}

pub(super) fn spawn(
    launch: &NativeLaunch<'_>,
    input: PipeReader,
    output: PipeWriter,
) -> io::Result<Guarded> {
    if !launch.guardian.is_absolute() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let (read, write) = io::pipe()?;
    let mut args = vec!["--native-guard".into(), launch.image.as_os_str().to_owned()];
    if launch.payload.is_some() {
        args.push("--bundle".into());
    }
    let guard = Launch {
        program: launch.guardian,
        args,
        profile: Some(launch.directory),
        env: Vec::new(),
    };
    let child = super::super::platform::spawn_from_fds(
        &guard,
        input.as_fd(),
        output.as_fd(),
        Some(read.as_fd()),
    )?;
    Ok(Guarded { guard: child, control: Some(write) })
}

fn retired(timeout_ms: i32) -> io::Result<bool> {
    let mut control = libc::pollfd { fd: 3, events: libc::POLLIN, revents: 0 };
    loop {
        // SAFETY: fd 3 is the dedicated lifetime channel; poll does not read
        // or relay any data. Any event (including EOF) retires this instance.
        let result = unsafe { libc::poll(&mut control, 1, timeout_ms) };
        if result >= 0 {
            return Ok(result != 0);
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

/// Private mode of the shipped worker binary. Only the host supplies fd 3,
/// a pipe with one host-owned writer, and the verified image path. The
/// guardian never handles provider messages or loads provider code itself.
pub fn run_native_guard(image: &Path, bundled: bool) -> io::Result<u8> {
    let parent = image.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let directory = if bundled {
        parent.parent().ok_or(io::ErrorKind::InvalidInput)?
    } else {
        parent
    };
    if !image.is_absolute() || retired(0)? {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let mut binding = OsString::from("WORKER=");
    binding.push(image);
    let mut args = vec![
        "-c".into(),
        BOOTSTRAP.into(),
        "mondrian-native".into(),
        CPU_SECONDS.to_string().into(),
        "/usr/bin/sandbox-exec".into(),
        "-D".into(),
        binding,
    ];
    let mut policy = POLICY.to_owned();
    if bundled {
        let mut payload = OsString::from("PAYLOAD=");
        payload.push(parent);
        args.extend(["-D".into(), payload]);
        policy.push_str(
            r#"(allow file-read* (subpath (param "PAYLOAD")))
(allow file-map-executable (subpath (param "PAYLOAD")))
"#,
        );
    }
    args.extend(["-p".into(), policy.into(), image.as_os_str().to_owned()]);
    let bootstrap = Launch {
        program: Path::new("/bin/sh"),
        args,
        profile: Some(directory),
        env: Vec::new(),
    };
    // SAFETY: the dedicated guardian has host-provided standard pipe ends.
    // Darwin CLOEXEC_DEFAULT prevents fd 3 from entering the native image.
    let mut child = Confined(super::super::platform::spawn_from_fds(
        &bootstrap,
        unsafe { BorrowedFd::borrow_raw(0) },
        unsafe { BorrowedFd::borrow_raw(1) },
        None,
    )?);
    // SAFETY: the guardian exclusively owns its copies; the child has its
    // own descriptors. EOF now reflects actual native process retirement.
    unsafe {
        libc::close(0);
        libc::close(1);
    }
    loop {
        if retired(20)? {
            child.kill()?;
            child.status(true)?;
            return Ok(0);
        }
        if let Some(status) = child.status(false)? {
            return Ok(status.code().and_then(|code| u8::try_from(code).ok()).unwrap_or(1));
        }
    }
}

#[cfg(test)]
#[test]
fn cancellation_reaps_the_native_child_after_it_changes_process_group() {
    use std::io::{BufRead, BufReader, Write};
    const TARGET: &str = "MONDRIAN_TEST_JOIN_GROUP";
    if let Some(target) = std::env::var_os(TARGET) {
        let group: libc::pid_t = target.to_str().unwrap().parse().unwrap();
        // SAFETY: only move our own test child to the test parent's group.
        assert_eq!(unsafe { libc::setpgid(0, group) }, 0);
        println!("\njoined group {group}");
        std::io::stdout().flush().unwrap();
        std::thread::sleep(Duration::from_secs(20));
        return;
    }
    // SAFETY: a read-only query of the current process group.
    let group = unsafe { libc::getpgrp() };
    assert!(group > 1);
    let executable = std::env::current_exe().unwrap();
    let name = std::thread::current().name().unwrap().to_owned();
    let launch = Launch {
        program: &executable,
        args: ["--exact", &name, "--nocapture"].map(OsString::from).into(),
        profile: None,
        env: vec![(TARGET, group.to_string().into())],
    };
    let Worker { process, input, output } = launch.start().unwrap();
    let mut process = Confined(process);
    let mut reader = BufReader::new(output);
    let joined = format!("joined group {group}");
    assert!(reader.by_ref().lines().any(|line| line.unwrap() == joined));
    let start = Instant::now();
    process.kill().unwrap();
    assert!(!process.status(true).unwrap().unwrap().success());
    drop(input);
    reader.read_to_end(&mut Vec::new()).unwrap();
    assert!(start.elapsed() < Duration::from_secs(5));
}
