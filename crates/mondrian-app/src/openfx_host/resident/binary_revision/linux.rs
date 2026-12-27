//! Kernel protection for the exact file hashed by each Linux resident owner.
//! The worker's control pump keeps native teardown within its process.
//! The parent independently verifies the file and monitors its own lease.
use super::ResidentBinary;
use crate::openfx_adapter::{open_binary, BinaryContentRead, VerifiedBinaryContent};
use crate::openfx_host::resident::{control_error, invalid, OpenFxHostError};
use linux_raw_sys::general::{f_owner_ex, F_OWNER_TID, F_SETOWN_EX, F_SETSIG};
use mio::{unix::SourceFd, Interest, Registry, Token};
use std::fs::File;
use std::io;
use std::mem::{size_of, MaybeUninit};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::Instant;

mod parent;
pub(super) use parent::ParentLease;

#[derive(Debug)]
pub(super) enum ReadProof {
    Parent(ParentLease),
    Worker(ReadLease),
}

impl ReadProof {
    pub(super) fn matches(&self, path: &Path) -> Result<bool, OpenFxHostError> {
        match self {
            Self::Parent(lease) => lease.matches(path),
            Self::Worker(lease) => lease.matches(path),
        }
    }
}

pub(in crate::openfx_host::resident) struct WorkerSelection {
    pub path: PathBuf,
    pub expected: VerifiedBinaryContent,
    pub deadline: Instant,
}

impl WorkerSelection {
    pub(in crate::openfx_host::resident) fn verify(
        self,
        registry: &Registry,
        token: Token,
    ) -> Result<(ResidentBinary, Option<LeaseEvents>), OpenFxHostError> {
        let mut checkpoint = || {
            if Instant::now() >= self.deadline {
                return Err(OpenFxHostError::DeadlineExceeded);
            }
            Ok(())
        };
        checkpoint()?;
        let file = open_binary(&self.path)?;
        // A notification channel is required before taking a blocking lease.
        // The ordinary full-content path handles absent filesystem support,
        // existing writers, and files owned by another account.
        let events = LeaseEvents::register(registry, token, &file).ok();

        let mut reader = BinaryContentRead::from_file(file, self.expected)?;
        if reader.complete(&mut checkpoint)? != self.expected {
            return Err(invalid("selected OpenFX binary changed since discovery"));
        }
        let verified_len = reader.bytes_read();
        let lease = if events.is_some() {
            let lease = ReadLease(reader.into_file());
            if !lease.matches(&self.path)? {
                return Err(invalid(
                    "selected OpenFX binary lease was lost during verification",
                ));
            }
            Some(ReadProof::Worker(lease))
        } else {
            None
        };
        checkpoint()?;
        Ok((
            ResidentBinary {
                path: self.path,
                expected: self.expected,
                verified_len,
                lease,
            },
            events,
        ))
    }
}

#[derive(Debug)]
pub(super) struct ReadLease(File);

impl ReadLease {
    pub(super) fn matches(&self, path: &Path) -> Result<bool, OpenFxHostError> {
        let held = self.0.metadata().map_err(control_error)?;
        let current = open_binary(path)?.metadata().map_err(control_error)?;
        Ok(self.is_held().map_err(control_error)?
            && held.dev() == current.dev()
            && held.ino() == current.ino())
    }

    fn is_held(&self) -> io::Result<bool> {
        // SAFETY: the lease descriptor is open and F_GETLEASE takes no argument.
        let kind = unsafe { libc::fcntl(self.0.as_raw_fd(), libc::F_GETLEASE) };
        if kind < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(kind == libc::F_RDLCK)
    }

    fn unlock(&self) -> io::Result<()> {
        // SAFETY: this owner retains a valid descriptor to the leased file.
        if unsafe { libc::fcntl(self.0.as_raw_fd(), libc::F_SETLEASE, libc::F_UNLCK) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

fn set_read_lease(file: &File, thread: libc::pid_t) -> io::Result<()> {
    let fd = file.as_raw_fd();
    // SAFETY: fcntl copies the initialized owner from this stack address.
    // The caller keeps the file live and supplies a thread monitoring SIGIO.
    unsafe {
        let owner = f_owner_ex { type_: F_OWNER_TID as libc::c_int, pid: thread };
        if libc::fcntl(fd, F_SETOWN_EX as libc::c_int, &raw const owner) < 0
            || libc::fcntl(fd, F_SETSIG as libc::c_int, libc::SIGIO) < 0
            || libc::fcntl(fd, libc::F_SETLEASE, libc::F_RDLCK) < 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

struct LeaseSignals(OwnedFd);

impl LeaseSignals {
    fn register(registry: &Registry, token: Token) -> io::Result<Self> {
        // SAFETY: sigemptyset initializes the signal set before any read; the
        // mask then applies only to this dedicated control thread.
        let signals = unsafe {
            let mut mask = MaybeUninit::<libc::sigset_t>::uninit();
            if libc::sigemptyset(mask.as_mut_ptr()) != 0 {
                return Err(io::Error::last_os_error());
            }
            let mut mask = mask.assume_init();
            if libc::sigaddset(&mut mask, libc::SIGIO) != 0 {
                return Err(io::Error::last_os_error());
            }
            let result = libc::pthread_sigmask(libc::SIG_BLOCK, &mask, std::ptr::null_mut());
            if result != 0 {
                return Err(io::Error::from_raw_os_error(result));
            }
            let fd = libc::signalfd(-1, &mask, libc::SFD_CLOEXEC | libc::SFD_NONBLOCK);
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            OwnedFd::from_raw_fd(fd)
        };
        registry.register(
            &mut SourceFd(&signals.as_raw_fd()),
            token,
            Interest::READABLE,
        )?;

        Ok(Self(signals))
    }

    fn next(&self) -> io::Result<Option<RawFd>> {
        loop {
            let mut event = MaybeUninit::<libc::signalfd_siginfo>::uninit();
            // SAFETY: read has exactly one writable event and initializes it
            // before assume_init, which is reached only on an exact-size read.
            let bytes = unsafe {
                libc::read(
                    self.0.as_raw_fd(),
                    event.as_mut_ptr().cast(),
                    size_of::<libc::signalfd_siginfo>(),
                )
            };
            if bytes < 0 {
                match io::Error::last_os_error() {
                    error if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                    error if error.kind() == io::ErrorKind::Interrupted => continue,
                    error => return Err(error),
                }
            }
            if bytes as usize != size_of::<libc::signalfd_siginfo>() {
                return Err(io::Error::other("incomplete native lease notification"));
            }
            // SAFETY: the kernel wrote the entire event record.
            let event = unsafe { event.assume_init() };
            if event.ssi_signo == libc::SIGIO as u32 {
                return Ok(Some(event.ssi_fd));
            }
        }
    }
}

pub(in crate::openfx_host::resident) struct LeaseEvents {
    signals: LeaseSignals,
    leased_fd: RawFd,
}

impl LeaseEvents {
    fn register(registry: &Registry, token: Token, file: &File) -> io::Result<Self> {
        let signals = LeaseSignals::register(registry, token)?;
        // SAFETY: gettid returns the current, registered control thread.
        set_read_lease(file, unsafe { libc::gettid() })?;
        Ok(Self { signals, leased_fd: file.as_raw_fd() })
    }

    pub(in crate::openfx_host::resident) fn break_pending(&self) -> io::Result<bool> {
        while let Some(fd) = self.signals.next()? {
            if fd == self.leased_fd {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
