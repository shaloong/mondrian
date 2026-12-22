//! A separate process group for each trusted helper, including its ordinary
//! descendants. This is cleanup, not confinement of arbitrary native code.
use super::{io, ExitStatus, Process};
use std::os::unix::process::ExitStatusExt;

pub(super) struct Child(Option<libc::pid_t>);

impl Child {
    // Only for a child atomically placed in its own group by spawn. We
    // exclusively own wait/reap. Never address the group after reaping.
    pub(super) fn new(pid: libc::pid_t) -> Self {
        Self(Some(pid))
    }

    #[cfg(target_os = "macos")]
    pub(super) fn pid(&self) -> Option<libc::pid_t> {
        self.0
    }

    // Native Darwin code may move to another process group even inside its
    // sandbox. The unreaped child PID remains the identity we own.
    #[cfg(target_os = "macos")]
    pub(super) fn kill_owned(&mut self) -> io::Result<()> {
        if let Some(pid) = self.0 {
            if pid <= 1 {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            // SAFETY: no other caller reaps the child or releases its PID.
            if unsafe { libc::kill(pid, libc::SIGKILL) } != 0 {
                let error = io::Error::last_os_error();
                if !matches!(error.raw_os_error(), Some(libc::ESRCH | libc::EPERM))
                    || !self.exited(pid, false)?
                {
                    return Err(error);
                }
            }
        }
        self.kill()
    }

    fn exited(&mut self, pid: libc::pid_t, blocking: bool) -> io::Result<bool> {
        // WNOWAIT reserves the leader's PID until we have stopped any
        // helpers still holding the worker's input or output pipe.
        let options = libc::WEXITED | libc::WNOWAIT | if blocking { 0 } else { libc::WNOHANG };
        loop {
            // SAFETY: siginfo_t is a C output record. A zero PID also
            // handles systems leaving the record untouched on WNOHANG.
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            // SAFETY: P_PID selects only the child owned by this handle.
            if unsafe { libc::waitid(libc::P_PID, pid as _, &mut info, options) } == 0 {
                // SAFETY: waitid reports child status; si_pid is initialized above.
                return Ok(unsafe { info.si_pid() } == pid);
            }
            let err = io::Error::last_os_error();
            match err.raw_os_error() {
                Some(libc::EINTR) => continue,
                Some(libc::ECHILD) => self.0 = None,
                _ => {}
            }
            return Err(err);
        }
    }
}

impl Process for Child {
    fn status(&mut self, blocking: bool) -> io::Result<Option<ExitStatus>> {
        let pid = self.0.ok_or(io::ErrorKind::NotFound)?;
        if !self.exited(pid, blocking)? {
            return Ok(None);
        }
        let stopped = self.kill();
        let mut status = 0;
        loop {
            // SAFETY: waitid observed the exit without reaping. Consume
            // precisely this child's status, including on cleanup errors.
            if unsafe { libc::waitpid(pid, &mut status, 0) } == pid {
                self.0 = None;
                stopped?;
                return Ok(Some(ExitStatus::from_raw(status)));
            }
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                self.0 = None;
                return Err(err);
            }
        }
    }

    fn kill(&mut self) -> io::Result<()> {
        if let Some(pid) = self.0 {
            if pid <= 1 {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            // SAFETY: the unreaped group leader pins the ID. Never use
            // zero (the host group) or -1 (all accessible processes).
            if unsafe { libc::kill(-pid, libc::SIGKILL) } != 0 {
                let err = io::Error::last_os_error();
                // Darwin excludes zombies from group signalling. Distinguish
                // an all-zombie group from an actual permission failure.
                #[cfg(target_os = "macos")]
                if err.raw_os_error() == Some(libc::EPERM)
                    && self.exited(pid, false)?
                    && super::platform::no_live_members(pid)
                {
                    return Ok(());
                }
                if err.raw_os_error() != Some(libc::ESRCH) {
                    return Err(err);
                }
            }
        }
        Ok(())
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        if self.0.is_some() {
            // Even on a signalling error, reap an already exited child.
            let stopped = self.kill().is_ok();
            let _ = self.status(stopped);
        }
    }
}

#[cfg(test)]
impl Child {
    pub(super) fn assert_helper_group(&self, pid: u32) {
        // SAFETY: read only the group of the test helper that reported its PID.
        let group = unsafe { libc::getpgid(pid as libc::pid_t) };
        assert!(group > 1);
        assert_eq!(Some(group), self.0);
        // POSIX only allows the direct parent to wait for a child. The
        // shared test checks that the helper's pipe closes on retirement.
    }
}
