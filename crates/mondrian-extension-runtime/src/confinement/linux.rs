//! seccomp_data uses native syscall numbers. Accept only known little-endian
//! 64-bit ABIs. All tests of int arguments use their low word.
use super::io;
use libc::{sock_filter, sock_fprog};

pub(crate) fn audit_arch() -> io::Result<u32> {
    if !cfg!(all(target_pointer_width = "64", target_endian = "little")) {
        return Err(io::ErrorKind::Unsupported.into());
    }
    // linux/audit.h: __AUDIT_ARCH_64BIT | __AUDIT_ARCH_LE | EM_*
    match std::env::consts::ARCH {
        "x86_64" => Ok(0xc000_003e),
        "aarch64" => Ok(0xc000_00b7),
        "riscv64" => Ok(0xc000_00f3),
        _ => Err(io::ErrorKind::Unsupported.into()),
    }
}

pub(crate) fn load(offset: u32) -> sock_filter {
    sock_filter {
        code: (libc::BPF_LD | libc::BPF_W | libc::BPF_ABS) as u16,
        jt: 0,
        jf: 0,
        k: offset,
    }
}

pub(crate) fn equal(value: u32, yes: u8, no: u8) -> sock_filter {
    sock_filter {
        code: (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16,
        jt: yes,
        jf: no,
        k: value,
    }
}

pub(crate) fn action(k: u32) -> sock_filter {
    sock_filter {
        code: (libc::BPF_RET | libc::BPF_K) as u16,
        jt: 0,
        jf: 0,
        k,
    }
}

pub(crate) fn enter() -> io::Result<()> {
    // Offsets in struct seccomp_data (linux/seccomp.h).
    const NR: u32 = 0;
    const ARCH: u32 = 4;
    const ARG0: u32 = 16;
    const ARG2: u32 = ARG0 + 16;
    const ARG3: u32 = ARG0 + 24;

    let allow = action(libc::SECCOMP_RET_ALLOW);
    let deny = action(libc::SECCOMP_RET_ERRNO | libc::EPERM as u32);
    let mut rules = vec![
        load(ARCH),
        equal(audit_arch()?, 1, 0),
        action(libc::SECCOMP_RET_KILL_PROCESS),
        load(NR),
    ];
    for nr in [
        libc::SYS_exit,
        libc::SYS_exit_group,
        libc::SYS_rt_sigreturn,
        libc::SYS_rt_sigprocmask,
        libc::SYS_sigaltstack,
        libc::SYS_futex,
        libc::SYS_getrandom,
        libc::SYS_clock_gettime,
        libc::SYS_brk,
        libc::SYS_munmap,
    ] {
        rules.extend([equal(nr as u32, 0, 1), allow]);
    }
    for (nr, fd) in [
        (libc::SYS_read, libc::STDIN_FILENO),
        (libc::SYS_write, libc::STDOUT_FILENO),
    ] {
        rules.extend([
            equal(nr as u32, 0, 4),
            load(ARG0),
            equal(fd as u32, 0, 1),
            allow,
            deny,
        ]);
    }
    // Heap allocations only. No files, shared mappings or executable pages.
    rules.extend([
        equal(libc::SYS_mmap as u32, 1, 0),
        deny,
        load(ARG2),
        equal((libc::PROT_READ | libc::PROT_WRITE) as u32, 1, 0),
        deny,
        load(ARG3),
        equal((libc::MAP_PRIVATE | libc::MAP_ANONYMOUS) as u32, 0, 1),
        allow,
        deny,
    ]);
    let program = sock_fprog {
        len: rules.len() as u16,
        filter: rules.as_mut_ptr(),
    };
    // SAFETY: all prctl padding arguments are zero. The kernel copies both
    // program and rules during seccomp. TSYNC may return a positive offending
    // thread ID, which is also failure. Never continue with a partial policy.
    unsafe {
        if libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) != 0
            || libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0
        {
            return Err(io::Error::last_os_error());
        }
        match libc::syscall(
            libc::SYS_seccomp,
            libc::SECCOMP_SET_MODE_FILTER,
            libc::SECCOMP_FILTER_FLAG_TSYNC,
            &program,
        ) {
            0 => Ok(()),
            -1 => Err(io::Error::last_os_error()),
            _ => Err(io::Error::other("could not synchronize worker policy")),
        }
    }
}
