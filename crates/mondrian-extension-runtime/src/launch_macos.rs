//! Darwin can close every descriptor except those listed in spawn actions.
use super::*;
use std::{
    ffi::CString,
    os::unix::{ffi::OsStrExt, io::AsRawFd, process::ExitStatusExt},
    ptr,
};

pub(super) struct Child(Option<libc::pid_t>);

impl Process for Child {
    fn status(&mut self, blocking: bool) -> io::Result<Option<ExitStatus>> {
        let Some(pid) = self.0 else {
            return Err(io::ErrorKind::NotFound.into());
        };
        let mut status = 0;
        loop {
            // SAFETY: wait only for our own child and write to one local int.
            let rc = unsafe {
                libc::waitpid(pid, &mut status, if blocking { 0 } else { libc::WNOHANG })
            };
            if rc == 0 {
                return Ok(None);
            }
            if rc > 0 {
                self.0 = None;
                return Ok(Some(ExitStatus::from_raw(status)));
            }
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            if err.raw_os_error() == Some(libc::ECHILD) {
                self.0 = None;
            }
            return Err(err);
        }
    }

    fn kill(&mut self) -> io::Result<()> {
        // A rejected job can already have been reaped. Never signal a reused PID.
        if let Some(pid) = self.0 {
            // SAFETY: this launcher exclusively owns the unreaped child.
            if unsafe { libc::kill(pid, libc::SIGKILL) } != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }
}

fn check(code: i32) -> io::Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(code))
    }
}

pub(super) fn spawn(
    worker: &Path,
    mode: Option<&str>,
    input: PipeReader,
    output: PipeWriter,
) -> io::Result<Child> {
    let exe = CString::new(worker.as_os_str().as_bytes())?;
    let mode = mode.map(CString::new).transpose()?;
    let argv = [
        exe.as_ptr().cast_mut(),
        mode.as_ref().map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut()),
        ptr::null_mut(),
    ];
    let env = [ptr::null_mut()];
    let mut attr = ptr::null_mut();
    let mut actions = ptr::null_mut();
    let mut pid = 0;
    // SAFETY: Darwin copies the two file actions and arguments synchronously.
    // Each initialized object is destroyed on both success and error. All
    // strings, pointer arrays and pipe ends live through posix_spawn.
    unsafe {
        check(libc::posix_spawnattr_init(&mut attr))?;
        let result = check(libc::posix_spawn_file_actions_init(&mut actions)).and_then(|()| {
            let result = (|| {
                check(libc::posix_spawnattr_setflags(
                    &mut attr,
                    libc::POSIX_SPAWN_CLOEXEC_DEFAULT as _,
                ))?;
                for (src, dst) in [(input.as_raw_fd(), 0), (output.as_raw_fd(), 1)] {
                    check(libc::posix_spawn_file_actions_adddup2(
                        &mut actions,
                        src,
                        dst,
                    ))?;
                }
                check(libc::posix_spawn_file_actions_addopen(
                    &mut actions,
                    2,
                    c"/dev/null".as_ptr(),
                    libc::O_WRONLY,
                    0,
                ))?;
                check(libc::posix_spawn(
                    &mut pid,
                    exe.as_ptr(),
                    &actions,
                    &attr,
                    argv.as_ptr(),
                    env.as_ptr(),
                ))
            })();
            libc::posix_spawn_file_actions_destroy(&mut actions);
            result
        });
        libc::posix_spawnattr_destroy(&mut attr);
        result?;
    }
    Ok(Child(Some(pid)))
}
