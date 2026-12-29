//! Worker pipes are the entire IPC contract. Restrict inheritance at spawn,
//! before the loader or interpreter runs. Never change editor-wide defaults.
use super::{io, Interface, Path};

#[path = "native_launch.rs"]
mod native;
#[cfg(target_os = "macos")]
pub use native::run_native_guard;
pub use native::{
    await_provider_ready, read_provider_ready, recover_native_instance, retire_native_image,
    verify_provider_ready, NativeLaunch,
};
use std::{
    ffi::OsString,
    io::{PipeReader, PipeWriter},
    process::ExitStatus,
};

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[path = "launch_group.rs"]
mod group;
#[cfg(target_os = "macos")]
#[path = "launch_macos.rs"]
mod platform;
#[cfg(windows)]
#[path = "launch_windows.rs"]
mod platform;

/// The supervisor owns the process. The two endpoints can move to an I/O thread.
pub struct Worker<P> {
    pub process: P,
    pub input: PipeWriter,
    pub output: PipeReader,
}

// The same exchange and termination logic supervises all three launchers.
pub trait Process {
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

/// Coordinates this runtime's explicitly allowlisted child endpoints with
/// other launchers in the embedding process. Standalone interpreters need
/// no host callbacks. The guard is never held during protocol I/O.
#[derive(Clone, Copy, Default)]
pub struct WorkerLauncher {
    #[cfg(windows)]
    acquire: Option<fn() -> std::sync::RwLockWriteGuard<'static, ()>>,
}

impl WorkerLauncher {
    /// Use the host's exclusive handle-table guard during process creation.
    /// Ordinary child launchers must take shared access to the same lock.
    #[cfg(windows)]
    pub fn with_handle_guard(acquire: fn() -> std::sync::RwLockWriteGuard<'static, ()>) -> Self {
        Self { acquire: Some(acquire) }
    }

    fn create<T>(self, spawn: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
        #[cfg(windows)]
        let _guard = self.acquire.map(|acquire| acquire());
        // The closure owns the child endpoints. They must close even if
        // process creation fails after marking only some inheritable.
        spawn()
    }
}

#[cfg(all(windows, test))]
#[test]
fn private_endpoints_close_inside_launch_guard_even_on_failure() {
    use std::sync::{RwLock, TryLockError};
    static TABLE: RwLock<()> = RwLock::new(());
    struct Endpoint(PipeWriter);
    impl Drop for Endpoint {
        fn drop(&mut self) {
            assert!(matches!(TABLE.try_read(), Err(TryLockError::WouldBlock)));
        }
    }
    let launcher = WorkerLauncher::with_handle_guard(|| TABLE.write().unwrap());
    for fail in [false, true] {
        use std::io::{Read, Write};
        let (mut reader, writer) = io::pipe().unwrap();
        let mut end = Endpoint(writer);
        let result = launcher.create(move || {
            end.0.write_all(b"x")?;
            if fail {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            Ok(())
        });
        assert_eq!(result.is_err(), fail);
        let _ordinary = TABLE.try_read().unwrap();
        let mut reply = Vec::new();
        reader.read_to_end(&mut reply).unwrap();
        assert_eq!(reply, b"x");
    }
}

#[cfg(test)]
pub(super) fn launch(worker: &Path, check: Option<Interface>) -> io::Result<Worker<impl Process>> {
    WorkerLauncher::default().interpreter(worker, check)
}

impl WorkerLauncher {
    pub(super) fn interpreter(
        self,
        worker: &Path,
        check: Option<Interface>,
    ) -> io::Result<Worker<impl Process + use<>>> {
        let mode = check.map(|interface| match interface {
            Interface::Scalar => "--check-module",
            Interface::BatchV1 => "--check-batch-v1",
            Interface::TimedBatchV1 => "--check-timed-batch-v1",
        });
        Launch {
            program: worker,
            args: mode.into_iter().map(OsString::from).collect(),
            profile: None,
            env: Vec::new(),
            #[cfg(any(windows, target_os = "linux"))]
            browser: false,
        }
        .start_in(self)
    }
}

struct Launch<'a> {
    program: &'a Path,
    args: Vec<OsString>,
    profile: Option<&'a Path>,
    env: Vec<(&'static str, OsString)>,
    #[cfg(any(windows, target_os = "linux"))]
    browser: bool,
}

impl Launch<'_> {
    #[cfg(any(test, target_os = "macos"))]
    fn start(self) -> io::Result<Worker<platform::Child>> {
        self.start_in(WorkerLauncher::default())
    }

    fn start_in(self, launcher: WorkerLauncher) -> io::Result<Worker<platform::Child>> {
        with_pipes(|input, output| launcher.create(move || platform::spawn(&self, input, output)))
    }
}

#[cfg(target_os = "macos")]
const BROWSER_NETWORK_PROFILE: &str = "(version 1)(allow default)(deny network*)";

/// Host-owned browser bootstrap only. Extension data travels over the pipe.
/// The caller owns a fresh private profile until after the child exits.
pub struct WebLaunch<'a> {
    pub profile: &'a Path,
    #[cfg(any(windows, target_os = "macos"))]
    pub executable: &'a Path,
    #[cfg(any(windows, target_os = "linux"))]
    pub bootstrap: &'static str,
}

impl WebLaunch<'_> {
    pub fn spawn(
        self,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> io::Result<Worker<impl Process + use<>>> {
        self.spawn_in(WorkerLauncher::default(), cancelled)
    }

    /// Start the browser under the host's launch policy, releasing the
    /// handle guard before reading the readiness greeting.
    pub fn spawn_in(
        self,
        launcher: WorkerLauncher,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> io::Result<Worker<impl Process + use<>>> {
        let profile = std::path::absolute(self.profile)?;
        #[cfg(any(windows, target_os = "macos"))]
        if !self.executable.is_absolute() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        #[cfg(windows)]
        let program = self.executable;
        #[cfg(target_os = "macos")]
        let program = Path::new("/usr/bin/sandbox-exec");
        #[cfg(not(any(windows, target_os = "macos")))]
        let program = Path::new("/usr/bin/python3");
        if !program.is_absolute() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        #[cfg(windows)]
        let args = {
            use std::io::Write;
            let script = profile.join("worker.cjs");
            std::fs::File::create_new(&script)?.write_all(self.bootstrap.as_bytes())?;
            let mut data = OsString::from("--user-data-dir=");
            data.push(profile.join("profile"));
            vec![data, script.into_os_string()]
        };
        #[cfg(target_os = "linux")]
        let args = ["-I", "-B", "-c", self.bootstrap].into_iter().map(OsString::from).collect();
        #[cfg(target_os = "macos")]
        let args = vec![
            "-p".into(),
            BROWSER_NETWORK_PROFILE.into(),
            self.executable.as_os_str().to_owned(),
        ];
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        let args = Vec::new();
        let worker = Launch {
            program,
            args,
            profile: Some(&profile),
            env: browser_environment(),
            #[cfg(any(windows, target_os = "linux"))]
            browser: true,
        }
        .start_in(launcher)?;
        native::await_provider_ready_with(worker, read_web_ready, cancelled)
    }
}

// The shipped Windows GUI executable can emit one initial CRLF when
// attaching stdio. Normalize it here, before the common greeting parser;
// the public native provider protocol and subsequent frames stay strict.
fn read_web_ready(output: &mut impl io::Read) -> io::Result<()> {
    if cfg!(windows) {
        let mut prefix = [0; 2];
        output.read_exact(&mut prefix)?;
        if prefix == *b"\r\n" {
            return read_provider_ready(output, "web-ui");
        }
        return read_provider_ready(&mut io::Read::chain(prefix.as_slice(), output), "web-ui");
    }
    read_provider_ready(output, "web-ui")
}

#[cfg(test)]
#[test]
fn shipped_web_greeting_uses_public_service_and_only_known_preamble() {
    assert!(read_web_ready(&mut &b"MXP2\x06web-ui"[..]).is_ok());
    assert!(read_web_ready(&mut &b"MXP1\x06web-ui"[..]).is_err());
    assert!(read_web_ready(&mut &b"MXP2\x06python"[..]).is_err());
    assert!(read_web_ready(&mut &b"junkMXP2\x06web-ui"[..]).is_err());
    let mut prefixed = &b"\r\nMXP2\x06web-ui"[..];
    assert_eq!(read_web_ready(&mut prefixed).is_ok(), cfg!(windows));
    assert!(read_provider_ready(&mut &b"\r\nMXP2\x06web-ui"[..], "web-ui").is_err());
}

// Browser engines need the desktop session. Never forward arbitrary editor
// variables or apply these exceptions to compute workers.
fn browser_environment() -> Vec<(&'static str, OsString)> {
    let names = [
        "APPDATA",
        "DBUS_SESSION_BUS_ADDRESS",
        "DISPLAY",
        "HOME",
        "LANG",
        "LOCALAPPDATA",
        "LOGNAME",
        "PATH",
        "SystemRoot",
        "TEMP",
        "TMP",
        "TMPDIR",
        "USER",
        "USERPROFILE",
        "WAYLAND_DISPLAY",
        "XAUTHORITY",
        "XDG_RUNTIME_DIR",
        "XDG_SESSION_TYPE",
    ];
    let env = names.into_iter().filter_map(|key| std::env::var_os(key).map(|v| (key, v)));
    #[cfg(target_os = "linux")]
    let env = env.chain([("GDK_SCALE", "1".into()), ("GDK_DPI_SCALE", "1".into())]);
    env.collect()
}

#[cfg(any(test, not(any(windows, target_os = "macos", target_os = "linux"))))]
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
    #[cfg(target_os = "linux")]
    pub(super) use super::group::Child;
    use super::*;
    #[cfg(not(target_os = "linux"))]
    pub(super) use std::process::Child;

    #[cfg(target_os = "linux")]
    /// Trusted desktop browser processes may need Unix IPC and routing netlink
    /// to establish their own renderer sandbox. Deny Internet/packet sockets and
    /// io_uring before exec; the kernel inherits this restriction across exec
    /// and fork, including the browser networking subprocess.
    fn browser_network_rules() -> io::Result<Vec<libc::sock_filter>> {
        use crate::seccomp::{action, audit_arch, equal, load};
        use libc::sock_filter;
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

    #[cfg(target_os = "linux")]
    pub(super) fn spawn(
        launch: &Launch<'_>,
        input: PipeReader,
        output: PipeWriter,
    ) -> io::Result<Child> {
        use std::{
            os::unix::process::CommandExt,
            process::{Command, Stdio},
        };
        let filter = launch.browser.then(browser_network_rules).transpose()?;
        let mut cmd = Command::new(launch.program);
        if let Some(dir) = launch.profile {
            cmd.current_dir(dir);
        }
        cmd.process_group(0)
            .args(&launch.args)
            .env_clear()
            .envs(launch.env.iter().map(|(k, v)| (*k, v)))
            .stdin(input)
            .stdout(output)
            .stderr(Stdio::null());
        // SAFETY: between fork and exec use a raw syscall only. Mark, don't
        // close, so std's own exec-error pipe can still report launch failure.
        unsafe {
            cmd.pre_exec(move || {
                if let Some(rules) = &filter {
                    let program = libc::sock_fprog {
                        len: rules.len() as u16,
                        filter: rules.as_ptr().cast_mut(),
                    };
                    if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0
                        || libc::prctl(
                            libc::PR_SET_SECCOMP,
                            libc::SECCOMP_MODE_FILTER,
                            &raw const program,
                        ) != 0
                    {
                        return Err(io::Error::last_os_error());
                    }
                }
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
        // The group owner takes over waiting for this child. Stdio already
        // belongs to the pipe supervisor; no std::process::Child handles escape.
        let child = cmd.spawn()?;
        Ok(Child::new(child.id() as libc::pid_t))
    }

    #[cfg(not(target_os = "linux"))]
    pub(super) fn spawn(_: &Launch<'_>, _: PipeReader, _: PipeWriter) -> io::Result<Child> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[cfg(all(test, any(windows, target_os = "linux", target_os = "macos")))]
#[path = "launch_tree_tests.rs"]
mod tree_tests;
