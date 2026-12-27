//! Linux descriptors accompany exact replies on the resident control connection.

use super::{control_error, invalid, OpenFxHostError};
use rustix::{
    cmsg_space,
    fs::{fcntl_getfl, OFlags},
    io::retry_on_intr,
    net::{
        recvmsg, sendmsg, socketpair, sockopt, AddressFamily, RecvAncillaryBuffer,
        RecvAncillaryMessage, RecvFlags, ReturnFlags, SendAncillaryBuffer, SendAncillaryMessage,
        SendFlags, SocketFlags, SocketType,
    },
};
use std::{
    fs::File,
    io::{IoSlice, IoSliceMut},
    mem::MaybeUninit,
    os::fd::{AsFd, BorrowedFd, OwnedFd},
    process::{Command, Stdio},
};

#[derive(Clone, Copy)]
pub(super) struct InputReply {
    pub sequence: u64,
    pub service: u64,
}

impl InputReply {
    fn bytes(self) -> [u8; 16] {
        let mut bytes = [0; 16];
        bytes[..8].copy_from_slice(&self.sequence.to_le_bytes());
        bytes[8..].copy_from_slice(&self.service.to_le_bytes());
        bytes
    }
}

// Input service IDs start at one. Zero identifies the invocation's sole OutputReply.
fn output_key(sequence: u64) -> [u8; 16] {
    InputReply { sequence, service: 0 }.bytes()
}

#[derive(Debug)]
pub(super) struct Sender(OwnedFd);

impl Sender {
    pub(super) fn attach(command: &mut Command) -> Result<Self, OpenFxHostError> {
        let (send, receive) = socketpair(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
            None,
        )
        .map_err(|e| control_error(e.into()))?;
        // Only the selected child inherits the receive end. Both original
        // descriptors were created with close-on-exec already set.
        command.stdin(Stdio::from(receive));
        Ok(Self(send))
    }

    pub(super) fn send(&self, reply: InputReply, file: &File) -> Result<(), OpenFxHostError> {
        self.send_descriptors(reply.bytes(), &[file.as_fd()])
    }

    pub(super) fn send_output(
        &self,
        sequence: u64,
        handles: &[OwnedFd; 2],
    ) -> Result<(), OpenFxHostError> {
        self.send_descriptors(
            output_key(sequence),
            &[handles[0].as_fd(), handles[1].as_fd()],
        )
    }

    fn send_descriptors(
        &self,
        bytes: [u8; 16],
        descriptors: &[BorrowedFd<'_>],
    ) -> Result<(), OpenFxHostError> {
        let mut space = [MaybeUninit::uninit(); cmsg_space!(ScmRights(2))];
        let mut ancillary = SendAncillaryBuffer::new(&mut space);
        if !ancillary.push(SendAncillaryMessage::ScmRights(descriptors)) {
            return Err(invalid("cannot encode native descriptor reply"));
        }
        let sent = retry_on_intr(|| {
            sendmsg(
                &self.0,
                &[IoSlice::new(&bytes)],
                &mut ancillary,
                SendFlags::NOSIGNAL,
            )
        })
        .map_err(|e| control_error(e.into()))?;
        if sent != bytes.len() {
            return Err(invalid("incomplete native descriptor reply"));
        }
        Ok(())
    }
}

#[derive(Debug)]
pub(super) struct Receiver(OwnedFd);

impl Receiver {
    pub(super) fn from_worker_stdin() -> Result<Self, OpenFxHostError> {
        let socket = std::io::stdin().as_fd().try_clone_to_owned().map_err(control_error)?;
        if sockopt::socket_type(&socket).map_err(|e| control_error(e.into()))?
            != SocketType::SEQPACKET
            || sockopt::socket_domain(&socket).map_err(|e| control_error(e.into()))?
                != AddressFamily::UNIX
        {
            return Err(invalid(
                "resident worker has no private reply descriptor channel",
            ));
        }
        // The inherited slot is only for bootstrap. Native code continues
        // to see null stdio and the private duplicate is close-on-exec.
        let null = File::open("/dev/null").map_err(control_error)?;
        rustix::stdio::dup2_stdin(&null).map_err(|e| control_error(e.into()))?;
        Ok(Self(socket))
    }

    pub(super) fn receive(&self, reply: InputReply) -> Result<File, OpenFxHostError> {
        receive_file(&self.0, reply)
    }

    #[cfg(test)]
    pub(super) fn test_channel() -> (Sender, Self) {
        let (send, receive) = socketpair(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
            None,
        )
        .unwrap();
        (Sender(send), Self(receive))
    }

    pub(super) fn receive_output(&self, sequence: u64) -> Result<[OwnedFd; 2], OpenFxHostError> {
        receive_descriptors(&self.0, output_key(sequence))
    }
}

fn receive_descriptors<const N: usize>(
    socket: &impl AsFd,
    key: [u8; 16],
) -> Result<[OwnedFd; N], OpenFxHostError> {
    let mut bytes = [0; 16];
    let mut space = [MaybeUninit::uninit(); cmsg_space!(ScmRights(2))];
    let mut ancillary = RecvAncillaryBuffer::new(&mut space);
    // The parent sends descriptors before publishing the control reply.
    // A missing message therefore fails immediately, even with the pump gate held.
    let received = retry_on_intr(|| {
        recvmsg(
            socket,
            &mut [IoSliceMut::new(&mut bytes)],
            &mut ancillary,
            RecvFlags::CMSG_CLOEXEC | RecvFlags::DONTWAIT,
        )
    })
    .map_err(|e| control_error(e.into()))?;
    if received.bytes != bytes.len()
        || received.flags.intersects(ReturnFlags::TRUNC | ReturnFlags::CTRUNC)
        || bytes != key
    {
        return Err(invalid(
            "native descriptors do not identify the current reply",
        ));
    }
    // Rustix owns any descriptors left in the buffer or in the rights iterator.
    let mut messages = ancillary.drain();
    let Some(RecvAncillaryMessage::ScmRights(mut descriptors)) = messages.next() else {
        return Err(invalid("native descriptor rights are missing"));
    };
    let handles: [Option<OwnedFd>; N] = std::array::from_fn(|_| descriptors.next());
    if handles.iter().any(Option::is_none)
        || descriptors.next().is_some()
        || messages.next().is_some()
    {
        return Err(invalid(
            "native reply supplied the wrong number of descriptors",
        ));
    }
    Ok(handles.map(|handle| handle.expect("checked descriptor count")))
}

fn receive_file(socket: &impl AsFd, reply: InputReply) -> Result<File, OpenFxHostError> {
    let [fd] = receive_descriptors(socket, reply.bytes())?;
    let flags = fcntl_getfl(&fd).map_err(|e| control_error(e.into()))?;
    let file = File::from(fd);
    if flags.intersects(OFlags::ACCMODE | OFlags::PATH)
        || !file.metadata().map_err(control_error)?.is_file()
    {
        return Err(invalid("Source reply requires a read-only regular file"));
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustix::io::{fcntl_getfd, FdFlags};
    use std::io::{Read, Write};

    fn pair() -> (Sender, OwnedFd) {
        let (send, receive) = Receiver::test_channel();
        (send, receive.0)
    }

    #[test]
    fn admits_only_the_current_reply_and_sets_close_on_exec() {
        let (send, receive) = pair();
        let reply = InputReply { sequence: 4, service: 3 };
        let next = InputReply { service: reply.service + 1, ..reply };
        let mut source = tempfile::NamedTempFile::new().unwrap();
        source.write_all(b"source").unwrap();
        let file = File::open(source.path()).unwrap();

        assert!(receive_file(&receive, reply).is_err());
        send.send(next, &file).unwrap();
        assert!(receive_file(&receive, reply).is_err());
        send.send(reply, source.as_file()).unwrap();
        assert!(receive_file(&receive, reply).is_err());
        send.send(reply, &file).unwrap();
        let mut received = receive_file(&receive, reply).unwrap();
        assert!(fcntl_getfd(&received).unwrap().contains(FdFlags::CLOEXEC));
        let mut pixels = [0; 6];
        received.read_exact(&mut pixels).unwrap();
        assert_eq!(&pixels, b"source");
    }

    #[test]
    fn binds_both_output_descriptors_to_the_exact_reply() {
        let (send, receive) = pair();
        let memory = tempfile::NamedTempFile::new().unwrap();
        let semaphore = tempfile::NamedTempFile::new().unwrap();
        let handles = [memory.as_file(), semaphore.as_file()]
            .map(|file| file.as_fd().try_clone_to_owned().unwrap());
        send.send_output(7, &handles).unwrap();
        assert!(receive_descriptors::<2>(&receive, output_key(8)).is_err());
        send.send_output(7, &handles).unwrap();
        assert!(receive_file(&receive, InputReply { sequence: 7, service: 1 }).is_err());
        send.send_output(7, &handles).unwrap();
        let [first, second] = receive_descriptors::<2>(&receive, output_key(7)).unwrap();
        use std::os::unix::fs::MetadataExt;
        let inode = |file: File| file.metadata().unwrap().ino();
        assert_eq!(
            inode(File::from(first)),
            memory.as_file().metadata().unwrap().ino()
        );
        assert_eq!(
            inode(File::from(second)),
            semaphore.as_file().metadata().unwrap().ino()
        );
    }

    #[test]
    fn refuses_truncated_descriptor_lists() {
        let (send, receive) = pair();
        let reply = InputReply { sequence: 1, service: 1 };
        let source = tempfile::NamedTempFile::new().unwrap();
        let file = File::open(source.path()).unwrap();
        let descriptors = [file.as_fd(); 8];
        let mut space = [MaybeUninit::uninit(); cmsg_space!(ScmRights(8))];
        let mut ancillary = SendAncillaryBuffer::new(&mut space);
        assert!(ancillary.push(SendAncillaryMessage::ScmRights(&descriptors)));
        sendmsg(
            &send.0,
            &[IoSlice::new(&reply.bytes())],
            &mut ancillary,
            SendFlags::NOSIGNAL,
        )
        .unwrap();
        assert!(receive_file(&receive, reply).is_err());
        send.send(reply, &file).unwrap();
        assert!(receive_file(&receive, reply).is_ok());
    }
}
