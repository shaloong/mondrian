//! Darwin can close every descriptor except those listed in spawn actions.
use super::*;
use std::{
    ffi::CString,
    os::unix::{ffi::OsStrExt, io::AsRawFd},
    ptr,
};

pub(super) use super::group::Child;

// Called while waitid(WNOWAIT) still pins the exited leader. Two slots
// suffice to disprove that it is alone. Fail closed on a libproc error.
pub(super) fn only_member(leader: libc::pid_t) -> bool {
    let mut members: [libc::pid_t; 2] = [0; 2];
    // SAFETY: the byte count describes the whole writable PID array.
    // proc_listpgrppids returns a count of PIDs, not bytes.
    let count = unsafe {
        libc::proc_listpgrppids(
            leader,
            members.as_mut_ptr().cast(),
            std::mem::size_of_val(&members) as libc::c_int,
        )
    };
    count == 1 && members[0] == leader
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
