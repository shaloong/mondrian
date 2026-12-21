//! Shared classic BPF encoding and Linux audit ABI detection.
use libc::sock_filter;
use std::io;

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

/// Trusted desktop browser processes may need Unix IPC and routing netlink
/// to establish their own renderer sandbox. Deny Internet/packet sockets and
/// io_uring before exec; the kernel inherits this restriction across exec
/// and fork, including the browser networking subprocess.
pub(crate) fn browser_network_rules() -> io::Result<Vec<sock_filter>> {
    let allow = action(libc::SECCOMP_RET_ALLOW);
    let deny = action(libc::SECCOMP_RET_ERRNO | libc::EPERM as u32);
    let mut rules = vec![
        load(4),
        equal(audit_arch()?, 1, 0),
        action(libc::SECCOMP_RET_KILL_PROCESS),
        load(0),
    ];
    #[cfg(target_arch = "x86_64")]
    rules.extend([
        sock_filter {
            code: (libc::BPF_JMP | libc::BPF_JSET | libc::BPF_K) as u16,
            jt: 0,
            jf: 1,
            k: 0x4000_0000,
        },
        action(libc::SECCOMP_RET_KILL_PROCESS),
    ]);
    rules.extend([
        equal(libc::SYS_io_uring_setup as u32, 0, 1),
        deny,
        equal(libc::SYS_socketpair as u32, 0, 4),
        load(16),
        equal(libc::AF_UNIX as u32, 1, 0),
        deny,
        allow,
        equal(libc::SYS_socket as u32, 1, 0),
        allow,
        load(16),
        equal(libc::AF_UNIX as u32, 4, 0),
        equal(libc::AF_NETLINK as u32, 0, 2),
        // bubblewrap configures the loopback device in its own namespace.
        // NETLINK_ROUTE cannot establish an IP transport connection.
        load(32),
        equal(libc::NETLINK_ROUTE as u32, 1, 0),
        deny,
        allow,
    ]);
    Ok(rules)
}
