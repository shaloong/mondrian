//! Main-owner registrations borrow plugin FDs; neither registration nor Drop
//! duplicates/closes them. A token invalidates readiness after modify/re-register.
use clack_extensions::posix_fd::FdFlags;
use clack_host::prelude::HostError;
use std::{cell::Cell, io, os::fd::RawFd};

pub(super) const MAX_FDS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Registration {
    pub(super) fd: RawFd,
    flags: FdFlags,
    serial: u64,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ReadyFd {
    pub(super) registration: Registration,
    pub(super) flags: FdFlags,
}

pub(super) struct PosixFds {
    slots: Cell<[Option<Registration>; MAX_FDS]>,
    serial: Cell<u64>,
}

impl PosixFds {
    pub(super) const fn new() -> Self {
        Self {
            slots: Cell::new([None; MAX_FDS]),
            serial: Cell::new(0),
        }
    }

    fn update(&self, fd: RawFd, flags: FdFlags, replace: bool) -> Result<(), HostError> {
        if fd < 0 || FdFlags::from_bits(flags.bits()).is_none() {
            return Err(HostError::Message("invalid CLAP POSIX FD registration"));
        }
        let mut slots = self.slots.get();
        let found = slots.iter().position(|slot| slot.is_some_and(|r| r.fd == fd));
        let index = match (replace, found) {
            (true, Some(index)) => index,
            (false, None) => slots
                .iter()
                .position(Option::is_none)
                .ok_or(HostError::Message("CLAP POSIX FD capacity exhausted"))?,
            _ => {
                return Err(HostError::Message(
                    "CLAP POSIX FD registration does not exist or is duplicated",
                ))
            }
        };
        let serial = self.serial.get().checked_add(1).ok_or(HostError::Message(
            "CLAP POSIX FD registration serial exhausted",
        ))?;
        slots[index] = Some(Registration { fd, flags, serial });
        self.serial.set(serial);
        self.slots.set(slots);
        Ok(())
    }

    pub(super) fn register(&self, fd: RawFd, flags: FdFlags) -> Result<(), HostError> {
        self.update(fd, flags, false)
    }

    pub(super) fn modify(&self, fd: RawFd, flags: FdFlags) -> Result<(), HostError> {
        self.update(fd, flags, true)
    }

    pub(super) fn unregister(&self, fd: RawFd) -> Result<(), HostError> {
        let mut slots = self.slots.get();
        let index = slots
            .iter()
            .position(|slot| slot.is_some_and(|r| r.fd == fd))
            .ok_or(HostError::Message("CLAP POSIX FD is not registered"))?;
        slots[index] = None;
        self.slots.set(slots);
        Ok(())
    }

    pub(super) fn contains(&self, registration: Registration) -> bool {
        self.slots.get().contains(&Some(registration))
    }

    pub(super) fn has_registrations(&self) -> bool {
        self.slots.get().iter().any(Option::is_some)
    }

    /// One nonblocking, level-triggered snapshot. EINTR defers work to the next
    /// main tick. Empty flags disable a registration without losing its identity.
    pub(super) fn ready(&self) -> io::Result<[Option<ReadyFd>; MAX_FDS]> {
        let mut slots = self.slots.get();
        let mut descriptors = [libc::pollfd { fd: -1, events: 0, revents: 0 }; MAX_FDS];
        let mut ready = [None; MAX_FDS];
        let mut count = 0;
        for index in 0..MAX_FDS {
            let Some(registration) = slots[index].filter(|r| !r.flags.is_empty()) else {
                continue;
            };
            // Compact this copied snapshot only. Empty/disabled slots must not
            // increase the kernel nfds count or mutate the actual registry.
            slots[count] = Some(registration);
            let descriptor = &mut descriptors[count];
            descriptor.fd = registration.fd;
            if registration.flags.contains(FdFlags::READ) {
                descriptor.events |= libc::POLLIN;
            }
            if registration.flags.contains(FdFlags::WRITE) {
                descriptor.events |= libc::POLLOUT;
            }
            count += 1;
        }
        if count == 0 {
            return Ok(ready);
        }
        // SAFETY: the fixed array is initialized, uniquely borrowed for this
        // synchronous call, and its bounded length fits nfds_t on supported Unix.
        let status = unsafe { libc::poll(descriptors.as_mut_ptr(), count as libc::nfds_t, 0) };
        if status < 0 {
            let error = io::Error::last_os_error();
            return if error.kind() == io::ErrorKind::Interrupted {
                Ok(ready)
            } else {
                Err(error)
            };
        }
        for ((result, descriptor), slot) in ready.iter_mut().zip(descriptors).zip(slots).take(count)
        {
            let Some(registration) = slot.filter(|r| !r.flags.is_empty()) else {
                continue;
            };
            let mut flags = FdFlags::empty();
            if descriptor.revents & libc::POLLIN != 0 {
                flags |= registration.flags & FdFlags::READ;
            }
            if descriptor.revents & libc::POLLOUT != 0 {
                flags |= registration.flags & FdFlags::WRITE;
            }
            // poll/epoll terminal conditions are not maskable by read/write
            // interest. Report them as ERROR so the plugin can retire its FD.
            if descriptor.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                flags |= FdFlags::ERROR;
            }
            if !flags.is_empty() {
                *result = Some(ReadyFd { registration, flags });
            }
        }
        Ok(ready)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        os::{fd::AsRawFd, unix::net::UnixStream},
    };

    #[test]
    fn level_readiness_disabled_interest_and_borrowed_ownership() {
        let (mut read, mut write) = UnixStream::pair().unwrap();
        let mut byte = [0];
        {
            let registry = PosixFds::new();
            registry.register(read.as_raw_fd(), FdFlags::READ).unwrap();
            assert!(registry.ready().unwrap().iter().all(Option::is_none));
            write.write_all(b"x").unwrap();
            for _ in 0..2 {
                let values = registry.ready().unwrap();
                let ready = values.into_iter().flatten().collect::<Vec<_>>();
                assert_eq!(ready.len(), 1);
                assert_eq!(ready[0].flags, FdFlags::READ);
                assert!(registry.contains(ready[0].registration));
            }
            registry.modify(read.as_raw_fd(), FdFlags::empty()).unwrap();
            assert!(registry.has_registrations());
            assert!(registry.ready().unwrap().iter().all(Option::is_none));
            registry.modify(read.as_raw_fd(), FdFlags::READ).unwrap();
            read.read_exact(&mut byte).unwrap();
            assert_eq!(&byte, b"x");
            assert!(registry.ready().unwrap().iter().all(Option::is_none));
            registry.unregister(read.as_raw_fd()).unwrap();
        }
        write.write_all(b"y").unwrap();
        read.read_exact(&mut byte).unwrap();
        assert_eq!(&byte, b"y", "host never closes the borrowed descriptor");
    }

    #[test]
    fn callbacks_cannot_reuse_readiness_after_modify_unregister_or_same_fd_reregistration() {
        let (read, mut write) = UnixStream::pair().unwrap();
        let registry = PosixFds::new();
        registry.register(read.as_raw_fd(), FdFlags::READ).unwrap();
        write.write_all(b"x").unwrap();
        let original = registry.ready().unwrap().into_iter().flatten().next().unwrap();
        registry.modify(read.as_raw_fd(), FdFlags::READ).unwrap();
        assert!(!registry.contains(original.registration));
        let modified = registry.ready().unwrap().into_iter().flatten().next().unwrap();
        registry.unregister(read.as_raw_fd()).unwrap();
        registry.register(read.as_raw_fd(), FdFlags::READ).unwrap();
        assert!(!registry.contains(modified.registration));
        assert!(registry
            .ready()
            .unwrap()
            .into_iter()
            .flatten()
            .any(|r| registry.contains(r.registration)));
    }

    #[test]
    fn refusal_is_atomic_and_capacity_is_reusable() {
        let registry = PosixFds::new();
        assert!(registry.register(-1, FdFlags::READ).is_err());
        assert!(registry.register(0, FdFlags::from_bits_retain(u32::MAX)).is_err());
        assert!(registry.modify(0, FdFlags::READ).is_err());
        assert!(registry.unregister(0).is_err());
        for fd in 0..MAX_FDS {
            registry.register(fd as RawFd, FdFlags::empty()).unwrap();
        }
        let before = registry.slots.get();
        assert!(registry.register(MAX_FDS as RawFd, FdFlags::READ).is_err());
        assert!(registry.register(0, FdFlags::WRITE).is_err());
        assert_eq!(registry.slots.get(), before);
        registry.unregister(0).unwrap();
        registry.register(MAX_FDS as RawFd, FdFlags::empty()).unwrap();
        registry.serial.set(u64::MAX);
        let before = registry.slots.get();
        assert!(registry.modify(1, FdFlags::READ).is_err());
        assert_eq!(registry.slots.get(), before);
    }

    #[test]
    fn disabled_slots_do_not_change_active_snapshot_identity() {
        let (read, mut write) = UnixStream::pair().unwrap();
        let registry = PosixFds::new();
        registry.register(write.as_raw_fd(), FdFlags::empty()).unwrap();
        registry.register(read.as_raw_fd(), FdFlags::READ).unwrap();
        write.write_all(b"x").unwrap();
        let ready = registry.ready().unwrap();
        let values = ready.into_iter().flatten().collect::<Vec<_>>();
        assert_eq!(values.len(), 1);
        assert_eq!(values[0].registration.fd, read.as_raw_fd());
        assert_eq!(values[0].flags, FdFlags::READ);
        assert!(registry.contains(values[0].registration));
    }

    #[test]
    fn write_interest_and_terminal_conditions_are_reported() {
        let (read, write) = UnixStream::pair().unwrap();
        let registry = PosixFds::new();
        registry.register(read.as_raw_fd(), FdFlags::WRITE).unwrap();
        assert_eq!(
            registry.ready().unwrap().into_iter().flatten().next().unwrap().flags,
            FdFlags::WRITE
        );
        registry.modify(read.as_raw_fd(), FdFlags::READ).unwrap();
        drop(write);
        assert!(registry
            .ready()
            .unwrap()
            .into_iter()
            .flatten()
            .next()
            .unwrap()
            .flags
            .contains(FdFlags::ERROR));
    }
}
