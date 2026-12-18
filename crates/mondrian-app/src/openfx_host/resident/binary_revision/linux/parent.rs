//! The parent monitor releases only its own leases. Native instances and
//! process teardown remain with the resident worker and its original owner.
use super::{set_read_lease, LeaseSignals, ReadLease};
use crate::openfx_host::resident::OpenFxHostError;
use mio::{Events, Poll, Token};
use std::collections::BTreeMap;
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, RawFd};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::thread;

static MONITOR: OnceLock<Option<Arc<Monitor>>> = OnceLock::new();
const LEASE_NOTIFICATION: Token = Token(0);

#[derive(Debug)]
pub(in crate::openfx_host::resident) struct ParentLease {
    monitor: Arc<Monitor>,
    active: Arc<ActiveLease>,
}

impl ParentLease {
    pub(in crate::openfx_host::resident::binary_revision) fn initialize() {
        MONITOR.get_or_init(|| Monitor::start().ok());
    }

    pub(in crate::openfx_host::resident::binary_revision) fn try_acquire(
        file: &File,
    ) -> Option<Self> {
        Self::initialize();
        MONITOR.get()?.as_ref()?.try_acquire(file)
    }

    pub(in crate::openfx_host::resident::binary_revision) fn matches(
        &self,
        path: &Path,
    ) -> Result<bool, OpenFxHostError> {
        if self.active.revoked.load(Ordering::Acquire) {
            return Ok(false);
        }
        Ok(self.active.file.matches(path)? && !self.active.revoked.load(Ordering::Acquire))
    }
}

impl Drop for ParentLease {
    fn drop(&mut self) {
        let mut state = self.monitor.state.lock().unwrap_or_else(|error| error.into_inner());
        state.leases.remove(&self.active.file.0.as_raw_fd());
        self.active.revoke();
    }
}

#[derive(Debug)]
struct ActiveLease {
    file: ReadLease,
    revoked: AtomicBool,
}

impl ActiveLease {
    fn revoke(&self) {
        // Readers must stop using the proof before a waiting writer can proceed.
        if !self.revoked.swap(true, Ordering::AcqRel)
            && let Err(error) = self.file.unlock()
        {
            tracing::debug!(%error, "OpenFX parent lease already gone or could not be unlocked");
        }
    }
}

#[derive(Debug, Default)]
struct MonitorState {
    thread: Option<libc::pid_t>,
    leases: BTreeMap<RawFd, Weak<ActiveLease>>,
}

#[derive(Debug, Default)]
struct Monitor {
    state: Mutex<MonitorState>,
}

impl Monitor {
    fn start() -> io::Result<Arc<Self>> {
        let monitor = Arc::new(Self::default());
        let owner = Arc::clone(&monitor);
        thread::Builder::new()
            .name("mondrian-ofx-leases".to_owned())
            .stack_size(256 * 1024)
            .spawn(move || {
                let _revoke_on_exit = MonitorScope(&owner);
                if let Err(error) = owner.run() {
                    tracing::warn!(%error, "OpenFX parent lease monitor stopped");
                }
            })?;
        Ok(monitor)
    }

    fn try_acquire(self: &Arc<Self>, file: &File) -> Option<ParentLease> {
        let mut state = self.state.try_lock().ok()?;
        let thread = state.thread?;
        let file = file.try_clone().ok()?;
        set_read_lease(&file, thread).ok()?;
        let fd = file.as_raw_fd();
        let active = Arc::new(ActiveLease {
            file: ReadLease(file),
            revoked: AtomicBool::new(false),
        });
        // Registration and the first possible break are serialized by this
        // mutex. The registered number cannot be recycled until Drop removes it.
        state.leases.insert(fd, Arc::downgrade(&active));
        Some(ParentLease { monitor: Arc::clone(self), active })
    }

    fn run(&self) -> io::Result<()> {
        let mut poll = Poll::new()?;
        let signals = LeaseSignals::register(poll.registry(), LEASE_NOTIFICATION)?;
        // SAFETY: this is the thread which owns and polls the signalfd.
        let thread = unsafe { libc::gettid() };
        self.state
            .lock()
            .map_err(|_| io::Error::other("OpenFX lease monitor poisoned"))?
            .thread = Some(thread);
        let mut events = Events::with_capacity(1);
        loop {
            if let Err(error) = poll.poll(&mut events, None) {
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            if events.iter().any(|event| event.token() == LEASE_NOTIFICATION) {
                while signals.next()?.is_some() {}
                // Standard signals may coalesce, so inspect every original
                // lease. A stale notification cannot revoke a recycled fd.
                let state = self
                    .state
                    .lock()
                    .map_err(|_| io::Error::other("OpenFX lease monitor poisoned"))?;
                for lease in state.leases.values().filter_map(Weak::upgrade) {
                    if !lease.file.is_held().unwrap_or(false) {
                        lease.revoke();
                    }
                }
            }
        }
    }
}

struct MonitorScope<'a>(&'a Monitor);

impl Drop for MonitorScope<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap_or_else(|error| error.into_inner());
        state.thread = None;
        for lease in state.leases.values().filter_map(Weak::upgrade) {
            lease.revoke();
        }
        state.leases.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::OpenOptionsExt;
    use std::time::{Duration, Instant};

    #[test]
    #[ignore = "requires a Linux filesystem that grants an unprivileged read lease"]
    fn parent_monitor_revokes_both_leases_and_releases_a_conflicting_writer() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("selected.ofx");
        fs::write(&path, b"same binary").unwrap();
        ParentLease::initialize();
        let first_file = File::open(&path).unwrap();
        let second_file = File::open(&path).unwrap();
        let acquire = |file| {
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                if let Some(lease) = ParentLease::try_acquire(file) {
                    return lease;
                }
                assert!(Instant::now() < deadline, "test file must grant a lease");
                thread::sleep(Duration::from_millis(5));
            }
        };
        let first = acquire(&first_file);
        let second = acquire(&second_file);
        drop((first_file, second_file));
        assert!(first.matches(&path).unwrap());
        assert!(second.matches(&path).unwrap());
        let try_writer =
            || fs::OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(&path);
        assert_eq!(try_writer().unwrap_err().kind(), io::ErrorKind::WouldBlock);

        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            match try_writer() {
                Ok(_) => break,
                Err(error) => assert_eq!(error.kind(), io::ErrorKind::WouldBlock),
            }
            assert!(
                Instant::now() < deadline,
                "revocation must release both write conflicts"
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert!(!first.matches(&path).unwrap());
        assert!(!second.matches(&path).unwrap());
    }
}
