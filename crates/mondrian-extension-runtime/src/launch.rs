//! Worker pipes are the entire IPC contract. Restrict inheritance at spawn,
//! before the loader or interpreter runs. Never change editor-wide defaults.
use super::{io, Interface, Path};
use std::{
    io::{PipeReader, PipeWriter},
    process::ExitStatus,
};

#[cfg(target_os = "macos")]
#[path = "launch_macos.rs"]
mod platform;
#[cfg(windows)]
#[path = "launch_windows.rs"]
mod platform;

pub(super) struct Worker<P> {
    pub process: P,
    pub input: PipeWriter,
    pub output: PipeReader,
}

// The same exchange and termination logic supervises all three launchers.
pub(super) trait Process {
    fn status(&mut self, blocking: bool) -> io::Result<Option<ExitStatus>>;
    fn kill(&mut self) -> io::Result<()>;
}

pub(super) fn with_pipes<P>(
    spawn: impl FnOnce(PipeReader, PipeWriter) -> io::Result<P>,
) -> io::Result<Worker<P>> {
    let (read, input) = io::pipe()?;
    let (output, write) = io::pipe()?;
    let process = spawn(read, write)?;
    Ok(Worker { process, input, output })
}

pub(super) fn launch(worker: &Path, check: Option<Interface>) -> io::Result<Worker<impl Process>> {
    let mode = check.map(|interface| match interface {
        Interface::Scalar => "--check-module",
        Interface::BatchV1 => "--check-batch-v1",
        Interface::TimedBatchV1 => "--check-timed-batch-v1",
    });
    with_pipes(|input, output| platform::spawn(worker, mode, input, output))
}

#[cfg(any(test, not(any(windows, target_os = "macos"))))]
impl Process for std::process::Child {
    fn status(&mut self, blocking: bool) -> io::Result<Option<ExitStatus>> {
        if blocking {
            self.wait().map(Some)
        } else {
            self.try_wait()
        }
    }
    fn kill(&mut self) -> io::Result<()> {
        std::process::Child::kill(self)
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod platform {
    use super::*;
    use std::process::Child;

    #[cfg(target_os = "linux")]
    pub(super) fn spawn(
        worker: &Path,
        mode: Option<&str>,
        input: PipeReader,
        output: PipeWriter,
    ) -> io::Result<Child> {
        use std::{
            os::unix::process::CommandExt,
            process::{Command, Stdio},
        };
        let mut cmd = Command::new(worker);
        cmd.args(mode).env_clear().stdin(input).stdout(output).stderr(Stdio::null());
        // SAFETY: between fork and exec use a raw syscall only. Mark, don't
        // close, so std's own exec-error pipe can still report launch failure.
        unsafe {
            cmd.pre_exec(|| {
                if libc::syscall(
                    libc::SYS_close_range,
                    3u32,
                    u32::MAX,
                    libc::CLOSE_RANGE_CLOEXEC,
                ) != 0
                {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        cmd.spawn()
    }

    #[cfg(not(target_os = "linux"))]
    pub(super) fn spawn(
        _: &Path,
        _: Option<&str>,
        _: PipeReader,
        _: PipeWriter,
    ) -> io::Result<Child> {
        Err(io::ErrorKind::Unsupported.into())
    }
}
