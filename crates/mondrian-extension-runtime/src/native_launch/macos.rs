//! Seatbelt applies before the native image is executed. On systems without
//! this launcher the capability is unavailable. The parent's watchdog uses
//! the physical footprint because Darwin lacks an enforceable RLIMIT_AS.
use super::*;
use crate::launch::{group::Child, Launch};
use std::{ffi::OsString, process::ExitStatus};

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

pub(super) fn spawn(
    launch: &NativeLaunch<'_>,
    input: PipeReader,
    output: PipeWriter,
) -> io::Result<Confined> {
    let mut binding = OsString::from("WORKER=");
    binding.push(launch.image);
    let args = vec![
        "-c".into(),
        BOOTSTRAP.into(),
        "mondrian-native".into(),
        CPU_SECONDS.to_string().into(),
        "/usr/bin/sandbox-exec".into(),
        "-D".into(),
        binding,
        "-p".into(),
        POLICY.into(),
        launch.image.as_os_str().to_owned(),
    ];
    let bootstrap = Launch {
        program: Path::new("/bin/sh"),
        args,
        profile: Some(launch.directory),
        env: Vec::new(),
    };
    super::super::platform::spawn(&bootstrap, input, output).map(Confined)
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
