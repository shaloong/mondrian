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
