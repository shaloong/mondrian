//! macOS channel for raster descriptors. The resident TCP protocol owns
//! render identity, memory admission, publication and retirement.

use super::*;
use std::os::fd::{AsRawFd, FromRawFd};

unsafe extern "C" {
    fn mondrian_ofx_source_listen(name: *const c_char, listener: *mut u32) -> c_int;
    fn mondrian_ofx_source_accept(
        listener: u32,
        parent: c_int,
        ms: u32,
        queue_limit: u32,
        out: *mut u32,
    ) -> c_int;
    fn mondrian_ofx_source_connect_begin(name: *const c_char, reply: *mut u32) -> c_int;
    fn mondrian_ofx_source_connect_poll(reply: u32, child: c_int, ms: u32, out: *mut u32) -> c_int;
    fn mondrian_ofx_source_drop_receive(receive: u32);
    fn mondrian_ofx_source_drop_send(send: u32);
    fn mondrian_ofx_source_send(peer: u32, fd: c_int, ticket: u64) -> c_int;
    fn mondrian_ofx_source_receive(peer: u32, parent: c_int, ticket: u64, out: *mut c_int)
        -> c_int;
    fn mondrian_ofx_output_surface_send(peer: u32, surface: *mut c_void, ticket: u64) -> c_int;
    fn mondrian_ofx_output_surface_receive(
        peer: u32,
        parent: c_int,
        ticket: u64,
        out: *mut *mut c_void,
    ) -> c_int;
}

fn check(status: c_int) -> Result<(), OpenFxHostError> {
    if status == 0 {
        Ok(())
    } else {
        Err(unavailable(format!(
            "native frame descriptor channel failed ({status:#x})"
        )))
    }
}

fn service(nonce: &str) -> Result<CString, OpenFxHostError> {
    let id = uuid::Uuid::parse_str(nonce).map_err(|_| invalid("invalid Source channel nonce"))?;
    CString::new(format!("org.mondrian.openfx.source.{}", id.simple()))
        .map_err(|_| invalid("invalid Source rendezvous name"))
}

fn millis(deadline: Instant) -> Result<u32, OpenFxHostError> {
    let remaining = deadline
        .checked_duration_since(Instant::now())
        .ok_or(OpenFxHostError::DeadlineExceeded)?;
    Ok(remaining.as_millis().min(u32::MAX as u128) as u32)
}

#[derive(Debug)]
struct ReceiveRight(u32);

impl Drop for ReceiveRight {
    fn drop(&mut self) {
        // SAFETY: exactly one owned receive right and any unconsumed messages.
        unsafe { mondrian_ofx_source_drop_receive(self.0) };
    }
}

#[derive(Debug)]
pub(super) struct Rendezvous {
    receive: ReceiveRight,
}

impl Rendezvous {
    pub(super) fn listen(nonce: &str) -> Result<Self, OpenFxHostError> {
        let mut port = 0;
        let service = service(nonce)?;
        // SAFETY: unique NUL-terminated name and writable port storage.
        check(unsafe { mondrian_ofx_source_listen(service.as_ptr(), &mut port) })?;
        Ok(Self { receive: ReceiveRight(port) })
    }

    pub(super) fn accept(
        self,
        parent: c_int,
        deadline: Instant,
    ) -> Result<Receiver, OpenFxHostError> {
        let mut port = 0;
        let ms = millis(deadline)?;
        // SAFETY: self owns the bootstrap receive right for this worker.
        // The eager render envelope carries at most one history group and
        // the admitted input layout groups, plus one Bytes attachment.
        let queue_limit = (OpenFxInputLayout::MAX_NAMED_INPUTS + 2) as u32;
        check(unsafe {
            mondrian_ofx_source_accept(self.receive.0, parent, ms, queue_limit, &mut port)
        })?;
        Ok(Receiver { port: ReceiveRight(port), parent })
    }
}

#[derive(Debug)]
pub(super) struct Sender {
    port: u32,
    ticket: u64,
}

/// Owns the reply right created for the one Source Hello sent to this peer.
pub(super) struct PendingConnection {
    reply: ReceiveRight,
    child: c_int,
}

impl PendingConnection {
    pub(super) fn begin(nonce: &str, child: u32) -> Result<Self, OpenFxHostError> {
        let child =
            c_int::try_from(child).map_err(|_| invalid("invalid native Source peer PID"))?;
        let service = service(nonce)?;
        let mut reply = 0;
        // SAFETY: NUL-terminated service name, valid out cell. Success
        // transfers the reply right for the single Hello sent by the bridge.
        check(unsafe { mondrian_ofx_source_connect_begin(service.as_ptr(), &mut reply) })?;
        Ok(Self { reply: ReceiveRight(reply), child })
    }

    pub(super) fn poll(&self, deadline: Instant) -> Result<Option<Sender>, OpenFxHostError> {
        let timeout = millis(deadline)?.clamp(1, POLL.as_millis() as u32);
        let mut port = 0;
        // SAFETY: the reply right is owned here. The bridge authenticates
        // the child's PID before returning a send right.
        let status = unsafe {
            mondrian_ofx_source_connect_poll(self.reply.0, self.child, timeout, &mut port)
        };
        let sender = (port != 0).then(|| Sender { port, ticket: 0 });
        check(status)?;
        Ok(sender)
    }
}

impl Sender {
    #[cfg(test)]
    pub(super) fn connect(
        nonce: &str,
        child: u32,
        deadline: Instant,
        mut checkpoint: impl FnMut() -> Result<(), OpenFxHostError>,
    ) -> Result<Self, OpenFxHostError> {
        check_owner(&mut checkpoint, deadline)?;
        let pending = PendingConnection::begin(nonce, child)?;
        loop {
            check_owner(&mut checkpoint, deadline)?;
            let sender = pending.poll(deadline)?;
            check_owner(&mut checkpoint, deadline)?;
            if let Some(sender) = sender {
                return Ok(sender);
            }
        }
    }

    pub(super) fn reserve(&mut self) -> Result<u64, OpenFxHostError> {
        let ticket = self.ticket.checked_add(1).ok_or_else(|| invalid("Source ticket overflow"))?;
        self.ticket = ticket;
        Ok(ticket)
    }

    pub(super) fn send(&self, file: &fs::File, ticket: u64) -> Result<(), OpenFxHostError> {
        // SAFETY: the file and private send right are live for the syscall.
        check(unsafe { mondrian_ofx_source_send(self.port, file.as_raw_fd(), ticket) })
    }

    pub(super) fn send_surface(
        &mut self,
        surface: &metal_surface::Surface,
    ) -> Result<u64, OpenFxHostError> {
        let ticket = self.reserve()?;
        // SAFETY: the owning surface and the authenticated peer are live.
        check(unsafe { mondrian_ofx_output_surface_send(self.port, surface.as_ptr(), ticket) })?;
        Ok(ticket)
    }
}

impl Drop for Sender {
    fn drop(&mut self) {
        // SAFETY: exactly one owned send right.
        unsafe { mondrian_ofx_source_drop_send(self.port) };
    }
}

#[derive(Debug)]
pub(super) struct Receiver {
    port: ReceiveRight,
    parent: c_int,
}

pub(super) enum Access {
    ReadOnly,
    ReadWrite,
}

impl Receiver {
    pub(super) fn receive(&self, ticket: u64, access: Access) -> Result<fs::File, OpenFxHostError> {
        let mut fd = -1;
        // SAFETY: an owned receive right, authenticated peer identity, and
        // valid out cell. Native code converts exactly one fileport on success.
        check(unsafe { mondrian_ofx_source_receive(self.port.0, self.parent, ticket, &mut fd) })?;
        // SAFETY: successful fileport conversion transfers a fresh owned FD.
        let file = unsafe { fs::File::from_raw_fd(fd) };
        // SAFETY: F_GETFL queries the access mode of the owned descriptor.
        let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) };
        let expected_mode = match access {
            Access::ReadOnly => libc::O_RDONLY,
            Access::ReadWrite => libc::O_RDWR,
        };
        if flags < 0 || flags & libc::O_ACCMODE != expected_mode {
            return Err(invalid(
                "native frame descriptor access does not match its grant",
            ));
        }
        Ok(file)
    }

    pub(super) fn receive_surface(
        &self,
        ticket: u64,
    ) -> Result<metal_surface::Surface, OpenFxHostError> {
        let mut raw = std::ptr::null_mut();
        // SAFETY: the bridge checks the sender, message kind and ticket before
        // transferring one retained IOSurface into this out cell.
        check(unsafe {
            mondrian_ofx_output_surface_receive(self.port.0, self.parent, ticket, &mut raw)
        })?;
        // SAFETY: a successful non-null result owns one retain.
        unsafe { metal_surface::Surface::from_retained(raw) }
            .ok_or_else(|| unavailable("native surface grant returned no retained object"))
    }
}

#[cfg(test)]
pub(super) fn test_pair() -> (Sender, Receiver) {
    let nonce = uuid::Uuid::new_v4().to_string();
    let deadline = Instant::now() + DEADLINE;
    let rendezvous = Rendezvous::listen(&nonce).unwrap();
    let pid = std::process::id();
    let accept = thread::spawn(move || rendezvous.accept(pid.try_into().unwrap(), deadline));
    let sender = Sender::connect(&nonce, pid, deadline, || Ok(())).unwrap();
    let receiver = accept.join().unwrap().unwrap();
    (sender, receiver)
}

#[cfg(test)]
#[test]
fn source_rendezvous_checks_cancel_while_reply_is_pending() {
    let nonce = uuid::Uuid::new_v4().to_string();
    let _rendezvous = Rendezvous::listen(&nonce).unwrap();
    let mut checkpoints = 0;
    let result = Sender::connect(
        &nonce,
        std::process::id(),
        Instant::now() + DEADLINE,
        || {
            checkpoints += 1;
            if checkpoints < 3 {
                Ok(())
            } else {
                Err(OpenFxHostError::Canceled)
            }
        },
    );
    assert!(matches!(result, Err(OpenFxHostError::Canceled)));
    assert_eq!(checkpoints, 3);
}

#[cfg(test)]
#[test]
fn source_rendezvous_retains_the_original_reply_right_after_a_deadline() {
    let nonce = uuid::Uuid::new_v4().to_string();
    let rendezvous = Rendezvous::listen(&nonce).unwrap();
    let pid = std::process::id();
    let pending = PendingConnection::begin(&nonce, pid).unwrap();
    assert!(matches!(
        pending.poll(Instant::now() - Duration::from_millis(1)),
        Err(OpenFxHostError::DeadlineExceeded)
    ));

    let deadline = Instant::now() + DEADLINE;
    let accept = thread::spawn(move || rendezvous.accept(pid.try_into().unwrap(), deadline));
    let sender = loop {
        if let Some(sender) = pending.poll(deadline).unwrap() {
            break sender;
        }
    };
    let receiver = accept.join().unwrap().unwrap();
    assert_ne!(sender.port, 0);
    assert_ne!(receiver.port.0, 0);
}
