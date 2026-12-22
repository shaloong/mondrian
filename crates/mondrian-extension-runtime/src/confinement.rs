//! Additional process limits for the disposable interpreter. Never install
//! these in the client. Interpreters expose no unrestricted host imports.
use std::io;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub(super) use linux::enter;

#[cfg(target_os = "macos")]
pub(super) fn enter() -> io::Result<()> {
    // Existing pipes remain usable with NOFILE=0. Prevent new descriptors
    // even if a standard stream is closed. These are resource ceilings,
    // not a filesystem namespace or a restriction on Mach services.
    let zero = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    for resource in [
        libc::RLIMIT_CORE,
        libc::RLIMIT_FSIZE,
        libc::RLIMIT_NPROC,
        libc::RLIMIT_NOFILE,
    ] {
        // SAFETY: valid resource and initialized limits, copied synchronously.
        if unsafe { libc::setrlimit(resource, &zero) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

#[cfg(windows)]
use windows_sys::Win32::System::Threading as win;

#[cfg(windows)]
const POLICIES: [win::PROCESS_MITIGATION_POLICY; 4] = [
    win::ProcessDynamicCodePolicy,
    win::ProcessChildProcessPolicy,
    win::ProcessSystemCallDisablePolicy,
    win::ProcessExtensionPointDisablePolicy,
];

#[cfg(windows)]
fn policy_flags(policy: win::PROCESS_MITIGATION_POLICY) -> io::Result<u32> {
    let mut flags = 0u32;
    // SAFETY: Each policy selected above has a DWORD payload, written
    // synchronously to this initialized value.
    if unsafe {
        win::GetProcessMitigationPolicy(
            win::GetCurrentProcess(),
            policy,
            (&raw mut flags).cast(),
            size_of_val(&flags),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(flags)
}

#[cfg(windows)]
pub(super) fn enter() -> io::Result<()> {
    for policy in POLICIES {
        // Bit zero respectively prohibits dynamic code, children, Win32k
        // calls and legacy hooks. Preserve creation-time and OS restrictions,
        // including the LPAC filesystem-control restriction on the Win32k policy.
        let existing = policy_flags(policy)?;
        let flags = existing | 1;
        if flags != existing {
            // SAFETY: this matching DWORD is read only during the call.
            if unsafe {
                win::SetProcessMitigationPolicy(
                    policy,
                    (&raw const flags).cast(),
                    size_of_val(&flags),
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        if policy_flags(policy)? & flags != flags {
            return Err(io::Error::other("incomplete worker mitigation policy"));
        }
    }
    Ok(())
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
pub(super) fn enter() -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(all(test, any(windows, target_os = "macos", target_os = "linux")))]
mod tests {
    use super::*;

    #[test]
    fn policy_takes_effect_only_in_worker() {
        const CHILD: &str = "MONDRIAN_TEST_LIMITS_CHILD";
        if std::env::var_os(CHILD).is_some() {
            enter().expect("install worker policy");
            let ok = enforced();
            // Avoid test harness teardown under irreversible process limits.
            std::process::exit(if ok { 42 } else { 43 });
        }
        let name = std::thread::current().name().unwrap().to_owned();
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert_eq!(child.status.code(), Some(42), "{child:?}");
    }

    #[cfg(unix)]
    fn enforced() -> bool {
        #[cfg(target_os = "linux")]
        let denied = Some(libc::EPERM);
        #[cfg(target_os = "macos")]
        let denied = Some(libc::EMFILE);
        // No network traffic. Even *creating* a socket must fail.
        std::fs::File::open("/dev/null").unwrap_err().raw_os_error() == denied
            // SAFETY: valid socket domain/type, no pointer arguments.
            && unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0) } == -1
            && io::Error::last_os_error().raw_os_error() == denied
    }

    #[cfg(windows)]
    fn enforced() -> bool {
        POLICIES.into_iter().all(|policy| {
            let mut flags = 0u32;
            // SAFETY: process pseudo-handle, matching writable DWORD.
            let ok = unsafe {
                win::GetProcessMitigationPolicy(
                    win::GetCurrentProcess(),
                    policy,
                    (&raw mut flags).cast(),
                    size_of_val(&flags),
                )
            };
            ok != 0 && flags & 1 != 0
        })
    }
}
