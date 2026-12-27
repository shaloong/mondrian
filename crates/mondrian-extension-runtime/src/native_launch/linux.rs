//! Namespaces hold native code away from the user's filesystem and network.
//! seccomp is installed by bubblewrap before exec, including the loader.
use super::*;
use crate::launch::group::Child;
use crate::seccomp::{action, audit_arch, equal, load};
use std::{
    fs::File,
    io::{Seek, SeekFrom, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::process::CommandExt,
    },
    process::{Command, Stdio},
};

fn filter() -> io::Result<File> {
    let allow = action(libc::SECCOMP_RET_ALLOW);
    let deny = action(libc::SECCOMP_RET_ERRNO | libc::EPERM as u32);
    let absent = action(libc::SECCOMP_RET_ERRNO | libc::ENOSYS as u32);
    let mut rules = vec![
        load(4),
        equal(audit_arch()?, 1, 0),
        action(libc::SECCOMP_RET_KILL_PROCESS),
        load(0),
    ];
    // x32 shares AUDIT_ARCH_X86_64 but uses a separate syscall number space.
    #[cfg(target_arch = "x86_64")]
    rules.extend([
        libc::sock_filter {
            code: (libc::BPF_JMP | libc::BPF_JSET | libc::BPF_K) as u16,
            jt: 0,
            jf: 1,
            k: 0x4000_0000,
        },
        action(libc::SECCOMP_RET_KILL_PROCESS),
    ]);
    // The mount and PID namespaces are the primary protection. Close
    // additional network, namespace and asynchronous syscall escape paths.
    for nr in [
        libc::SYS_socket,
        libc::SYS_unshare,
        libc::SYS_setns,
        libc::SYS_io_uring_setup,
    ] {
        rules.extend([equal(nr as u32, 0, 1), deny]);
    }
    #[cfg(target_arch = "x86_64")]
    for nr in [libc::SYS_fork, libc::SYS_vfork] {
        rules.extend([equal(nr as u32, 0, 1), deny]);
    }
    // glibc falls back to clone if clone3 is unavailable. Permit threads
    // sharing the same address space, never a new process.
    let required = (libc::CLONE_THREAD | libc::CLONE_VM | libc::CLONE_SIGHAND) as u32;
    rules.extend([
        equal(libc::SYS_clone3 as u32, 0, 1),
        absent,
        equal(libc::SYS_clone as u32, 1, 0),
        allow,
        load(16),
        libc::sock_filter {
            code: (libc::BPF_ALU | libc::BPF_AND | libc::BPF_K) as u16,
            jt: 0,
            jf: 0,
            k: required,
        },
        equal(required, 0, 1),
        allow,
        deny,
    ]);
    // SAFETY: the returned anonymous fd is owned, and the fixed BPF records
    // are serialized with the native layout expected by bubblewrap.
    let raw = unsafe { libc::memfd_create(c"mondrian-native-policy".as_ptr(), libc::MFD_CLOEXEC) };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut file = unsafe { File::from_raw_fd(raw) };
    if raw < 3 {
        let duplicate = unsafe { libc::fcntl(raw, libc::F_DUPFD_CLOEXEC, 3) };
        if duplicate < 0 {
            return Err(io::Error::last_os_error());
        }
        file = unsafe { File::from_raw_fd(duplicate) };
    }
    for rule in rules {
        file.write_all(&rule.code.to_ne_bytes())?;
        file.write_all(&[rule.jt, rule.jf])?;
        file.write_all(&rule.k.to_ne_bytes())?;
    }
    file.seek(SeekFrom::Start(0))?;
    Ok(file)
}

pub(super) fn spawn(
    launch: &NativeLaunch<'_>,
    input: PipeReader,
    output: PipeWriter,
) -> io::Result<Child> {
    let policy = filter()?;
    let fd = policy.as_raw_fd();
    let mut cmd = Command::new("/usr/bin/bwrap");
    cmd.args([
        "--unshare-all",
        "--unshare-user",
        "--disable-userns",
        "--die-with-parent",
        "--new-session",
        "--cap-drop",
        "ALL",
    ]);
    // The OS libraries and the verified runtime payload are read-only.
    // A single-image worker sees no instance directory or lease file.
    for path in ["/usr/lib", "/usr/lib64", "/lib", "/lib64"] {
        if Path::new(path).is_dir() {
            cmd.args(["--ro-bind", path, path]);
        }
    }
    let executable = if let Some(payload) = launch.payload {
        cmd.arg("--ro-bind").arg(payload).arg("/runtime");
        Path::new("/runtime").join(launch.image.file_name().ok_or(io::ErrorKind::InvalidInput)?)
    } else {
        cmd.arg("--ro-bind").arg(launch.image).arg("/worker");
        Path::new("/worker").to_owned()
    };
    cmd.args([
        "--proc",
        "/proc",
        "--dev",
        "/dev",
        "--size",
        "16777216",
        "--tmpfs",
        "/tmp",
        "--chdir",
        "/tmp",
        "--clearenv",
        "--seccomp",
    ])
    .arg(fd.to_string())
    .arg(executable)
    .process_group(0)
    .env_clear()
    .stdin(input)
    .stdout(output)
    .stderr(Stdio::null());
    // SAFETY: raw async-signal-safe syscalls only after fork. Preserve the
    // seccomp fd explicitly; bubblewrap consumes and closes it before exec.
    unsafe {
        cmd.pre_exec(move || {
            for (resource, ceiling) in [
                (libc::RLIMIT_AS, MEMORY_BYTES as libc::rlim_t),
                (libc::RLIMIT_CPU, CPU_SECONDS as libc::rlim_t),
                (libc::RLIMIT_CORE, 0),
                (libc::RLIMIT_FSIZE, 0),
            ] {
                let limits = libc::rlimit { rlim_cur: ceiling, rlim_max: ceiling };
                if libc::setrlimit(resource, &limits) != 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            if libc::syscall(
                libc::SYS_close_range,
                3u32,
                u32::MAX,
                libc::CLOSE_RANGE_CLOEXEC,
            ) != 0
                || libc::fcntl(fd, libc::F_SETFD, 0) != 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = cmd.spawn()?;
    Ok(Child::new(child.id() as libc::pid_t))
}
