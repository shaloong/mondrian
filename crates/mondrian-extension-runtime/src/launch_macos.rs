//! Darwin can close every descriptor except those listed in spawn actions.
use super::*;
use std::{
    ffi::CString,
    os::unix::{
        ffi::OsStrExt,
        io::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd},
    },
    ptr,
};

pub(super) use super::group::Child;

// waitid(WNOWAIT) still pins the exited leader. libproc can also list
// helpers awaiting reaping. Never signal an individual PID from this list.
pub(super) fn no_live_members(leader: libc::pid_t) -> bool {
    let mut members: [libc::pid_t; 256] = [0; 256];
    // SAFETY: the byte count describes the whole writable PID array.
    // proc_listpgrppids returns a count of PIDs, not bytes.
    let count = unsafe {
        libc::proc_listpgrppids(
            leader,
            members.as_mut_ptr().cast(),
            std::mem::size_of_val(&members) as libc::c_int,
        )
    };
    // Any error or possible truncation leaves the permission error intact.
    if count <= 0 || count as usize >= members.len() {
        return false;
    }
    let group = &members[..count as usize];
    group.contains(&leader)
        && group.iter().all(|&pid| {
            if pid == leader {
                return true;
            }
            // SAFETY: getpgid is read-only. Darwin returns ESRCH for
            // zombies as well as already reaped processes.
            pid > 1
                && unsafe { libc::getpgid(pid) } == -1
                && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
        })
}

fn check(code: i32) -> io::Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(code))
    }
}

pub(super) fn spawn(
    launch: &Launch<'_>,
    input: PipeReader,
    output: PipeWriter,
) -> io::Result<Child> {
    spawn_from_fds(launch, input.as_fd(), output.as_fd(), None)
}

// The guardian additionally receives its private lifetime pipe at fd 3.
// Move low-numbered sources out of the destination range before composing
// the actions. The same helper also passes the guardian's stdio to its child.
pub(super) fn spawn_from_fds(
    launch: &Launch<'_>,
    input: BorrowedFd<'_>,
    output: BorrowedFd<'_>,
    control: Option<BorrowedFd<'_>>,
) -> io::Result<Child> {
    fn duplicate_low(fd: BorrowedFd<'_>) -> io::Result<Option<OwnedFd>> {
        if fd.as_raw_fd() >= 4 {
            return Ok(None);
        }
        // SAFETY: duplicate the caller's live fd into a non-destination slot.
        let raw = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 4) };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Some(unsafe { OwnedFd::from_raw_fd(raw) }))
    }
    let input_owned = duplicate_low(input)?;
    let output_owned = duplicate_low(output)?;
    let control_owned = control.map(duplicate_low).transpose()?.flatten();
    let input = input_owned.as_ref().map_or(input, |fd| fd.as_fd());
    let output = output_owned.as_ref().map_or(output, |fd| fd.as_fd());
    let control = control.map(|fd| control_owned.as_ref().map_or(fd, |owned| owned.as_fd()));
    // The non-suffixed API requires macOS 26. Keep the deployment target.
    unsafe extern "C" {
        fn posix_spawn_file_actions_addchdir_np(
            actions: *mut libc::posix_spawn_file_actions_t,
            path: *const libc::c_char,
        ) -> libc::c_int;
    }
    let directory = launch.profile.map(|p| CString::new(p.as_os_str().as_bytes())).transpose()?;
    let args = std::iter::once(launch.program.as_os_str())
        .chain(launch.args.iter().map(|s| s.as_os_str()))
        .map(|arg| CString::new(arg.as_bytes()))
        .collect::<Result<Vec<_>, _>>()?;
    let vars = launch
        .env
        .iter()
        .map(|(key, value)| {
            let mut var = OsString::from(key);
            var.push("=");
            var.push(value);
            CString::new(var.as_bytes())
        })
        .collect::<Result<Vec<_>, _>>()?;
    let pointers = |strings: &[CString]| {
        strings
            .iter()
            .map(|s| s.as_ptr().cast_mut())
            .chain([ptr::null_mut()])
            .collect::<Vec<_>>()
    };
    let argv = pointers(&args);
    let env = pointers(&vars);
    let mut attr = ptr::null_mut();
    let mut actions = ptr::null_mut();
    let mut pid = 0;
    // SAFETY: Darwin copies the file actions and arguments synchronously.
    // Each initialized object is destroyed on both success and error. All
    // strings, pointer arrays and pipe ends live through posix_spawn.
    unsafe {
        check(libc::posix_spawnattr_init(&mut attr))?;
        let result = check(libc::posix_spawn_file_actions_init(&mut actions)).and_then(|()| {
            let result = (|| {
                check(libc::posix_spawnattr_setflags(
                    &mut attr,
                    (libc::POSIX_SPAWN_CLOEXEC_DEFAULT | libc::POSIX_SPAWN_SETPGROUP) as _,
                ))?;
                // A zero pgroup makes the child its own group leader.
                check(libc::posix_spawnattr_setpgroup(&mut attr, 0))?;
                if let Some(dir) = &directory {
                    check(posix_spawn_file_actions_addchdir_np(
                        &mut actions,
                        dir.as_ptr(),
                    ))?;
                }
                for (src, dst) in [(input.as_raw_fd(), 0), (output.as_raw_fd(), 1)] {
                    check(libc::posix_spawn_file_actions_adddup2(
                        &mut actions,
                        src,
                        dst,
                    ))?;
                }
                if let Some(control) = control {
                    check(libc::posix_spawn_file_actions_adddup2(
                        &mut actions,
                        control.as_raw_fd(),
                        3,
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
                    args[0].as_ptr(),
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
    Ok(Child::new(pid))
}

#[test]
fn reaps_a_lone_worker_without_losing_its_exit_status() {
    let mut child = Launch {
        program: Path::new("/bin/sh"),
        args: ["-c", "exit 23"].map(OsString::from).into(),
        profile: None,
        env: Vec::new(),
    }
    .start()
    .unwrap();
    assert_eq!(
        child.process.status(true).unwrap().unwrap().code(),
        Some(23)
    );
}

#[test]
fn distinguishes_a_live_helper_from_two_unreaped_children() {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let start = |group| {
        Command::new("/bin/cat")
            .process_group(group)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap()
    };
    let exit_without_reaping = |child: &mut std::process::Child| {
        drop(child.stdin.take());
        // SAFETY: wait only for our child, retaining its PID until wait().
        unsafe {
            let mut info = std::mem::zeroed();
            assert_eq!(
                libc::waitid(
                    libc::P_PID,
                    child.id() as _,
                    &mut info,
                    libc::WEXITED | libc::WNOWAIT
                ),
                0
            );
        }
    };
    let mut leader = start(0);
    let group = leader.id() as libc::pid_t;
    let mut helper = start(group);
    exit_without_reaping(&mut leader);
    let with_live_helper = no_live_members(group);
    exit_without_reaping(&mut helper);
    let all_exited = no_live_members(group);
    helper.wait().unwrap();
    leader.wait().unwrap();
    assert!(!with_live_helper);
    assert!(all_exited);
}
