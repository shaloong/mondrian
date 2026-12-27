//! One ordered byte stream for the worker protocol. PCM stays in the
//! separately admitted shared block mapping.

use std::io::{self, BufReader, Read, Write};
use std::net::{Shutdown, TcpStream};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::os::unix::net::UnixStream;
use std::time::Duration;

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) mod unix;
#[cfg(windows)]
pub(super) mod windows;

pub(super) enum ControlStream {
    Tcp(BufReader<TcpStream>),
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    Unix(BufReader<UnixStream>),
    #[cfg(windows)]
    Pipe(windows::PipeStream),
}

impl ControlStream {
    // The supervisor owns all replies on its ordered byte stream. Match the
    // inline reply writer's capacity without changing request writes.
    #[cfg(any(test, not(any(windows, target_os = "linux", target_os = "macos"))))]
    pub(super) fn accept_tcp(stream: TcpStream) -> Self {
        Self::Tcp(BufReader::with_capacity(reply_read_capacity(), stream))
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(super) fn accept_unix(stream: UnixStream) -> Self {
        Self::Unix(BufReader::with_capacity(reply_read_capacity(), stream))
    }

    pub(super) fn worker_tcp(stream: TcpStream) -> Self {
        Self::Tcp(BufReader::with_capacity(0, stream))
    }

    pub(super) fn connect(endpoint: &str) -> io::Result<Self> {
        // A worker hands the read cursor to a separate ingress lane.
        // Keep its unread bytes in the transport for that handoff.
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(path) = endpoint.strip_prefix(unix::ENDPOINT_PREFIX) {
            return unix::connect_to_parent(path)
                .map(|stream| Self::Unix(BufReader::with_capacity(0, stream)));
        }
        #[cfg(windows)]
        if windows::is_pipe_endpoint(endpoint) {
            return windows::PipeStream::connect(endpoint).map(Self::Pipe);
        }
        let stream = TcpStream::connect(endpoint)?;
        stream.set_nodelay(true)?;
        Ok(Self::worker_tcp(stream))
    }

    pub(super) fn set_read_timeout(&self, timeout: Duration) -> io::Result<()> {
        match self {
            Self::Tcp(stream) => stream.get_ref().set_read_timeout(Some(timeout)),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            Self::Unix(stream) => stream.get_ref().set_read_timeout(Some(timeout)),
            #[cfg(windows)]
            Self::Pipe(stream) => {
                stream.set_read_timeout(timeout);
                Ok(())
            }
        }
    }

    pub(super) fn set_write_timeout(&self, timeout: Duration) -> io::Result<()> {
        match self {
            Self::Tcp(stream) => stream.get_ref().set_write_timeout(Some(timeout)),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            Self::Unix(stream) => stream.get_ref().set_write_timeout(Some(timeout)),
            #[cfg(windows)]
            Self::Pipe(stream) => {
                stream.set_write_timeout(timeout);
                Ok(())
            }
        }
    }

    pub(super) fn ingress_reader(
        &self,
        timeout: Duration,
    ) -> io::Result<(ControlReader, StopControlReader)> {
        match self {
            Self::Tcp(stream) => {
                ensure_worker_reader(stream)?;
                let reader = stream.get_ref().try_clone()?;
                reader.set_read_timeout(Some(timeout))?;
                Ok((ControlReader::Tcp(reader), StopControlReader::Socket))
            }
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            Self::Unix(stream) => {
                ensure_worker_reader(stream)?;
                let reader = stream.get_ref().try_clone()?;
                reader.set_read_timeout(Some(timeout))?;
                Ok((ControlReader::Unix(reader), StopControlReader::Socket))
            }
            #[cfg(windows)]
            Self::Pipe(stream) => {
                let (reader, stop) = stream.ingress_reader()?;
                Ok((ControlReader::Pipe(reader), StopControlReader::Pipe(stop)))
            }
        }
    }

    #[cfg(test)]
    pub(super) fn tcp_for_test(&self) -> &TcpStream {
        match self {
            Self::Tcp(stream) => stream.get_ref(),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            Self::Unix(_) => panic!("socket-specific test requires a TCP endpoint"),
            #[cfg(windows)]
            Self::Pipe(_) => panic!("socket-specific test requires a TCP endpoint"),
        }
    }
}

#[cfg(any(test, not(windows)))]
const fn reply_read_capacity() -> usize {
    super::native_audio_object_wire::INLINE_OBJECT_REPLY_BYTES
}

fn ensure_worker_reader(stream: &BufReader<impl Read>) -> io::Result<()> {
    if stream.capacity() == 0 {
        Ok(())
    } else {
        Err(io::Error::other(
            "only the worker can hand off socket reads",
        ))
    }
}

impl Read for ControlStream {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Tcp(stream) => stream.read(bytes),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            Self::Unix(stream) => stream.read(bytes),
            #[cfg(windows)]
            Self::Pipe(stream) => stream.read(bytes),
        }
    }
}

impl Write for ControlStream {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match self {
            Self::Tcp(stream) => stream.get_mut().write(bytes),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            Self::Unix(stream) => stream.get_mut().write(bytes),
            #[cfg(windows)]
            Self::Pipe(stream) => stream.write(bytes),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        // Control writes have no user-space buffer. FlushFileBuffers
        // would wait for the peer to consume the pipe and change the protocol.
        Ok(())
    }
}

pub(super) enum ControlReader {
    Tcp(TcpStream),
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    Unix(UnixStream),
    #[cfg(windows)]
    Pipe(windows::PipeReader),
}

impl Read for ControlReader {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Tcp(stream) => stream.read(bytes),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            Self::Unix(stream) => stream.read(bytes),
            #[cfg(windows)]
            Self::Pipe(reader) => reader.read(bytes),
        }
    }
}

pub(super) enum StopControlReader {
    Socket,
    #[cfg(windows)]
    Pipe(windows::StopPipeReader),
}

impl StopControlReader {
    pub(super) fn stop(self, control: &ControlStream) -> io::Result<()> {
        match (self, control) {
            (Self::Socket, ControlStream::Tcp(stream)) => stream.get_ref().shutdown(Shutdown::Read),
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            (Self::Socket, ControlStream::Unix(stream)) => {
                stream.get_ref().shutdown(Shutdown::Read)
            }
            #[cfg(windows)]
            (Self::Socket, ControlStream::Pipe(_)) => {
                unreachable!("only a socket can create a socket reader")
            }
            #[cfg(windows)]
            (Self::Pipe(stop), _) => stop.stop(),
        }
    }
}

#[cfg(test)]
#[test]
fn accepted_socket_keeps_one_reply_cursor_across_request_writes() -> io::Result<()> {
    let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
    let deadline = Duration::from_secs(2);
    let mut peer = TcpStream::connect_timeout(&listener.local_addr()?, deadline)?;
    let (socket, _) = listener.accept()?;
    let mut control = ControlStream::accept_tcp(socket);
    control.set_read_timeout(deadline)?;
    control.set_write_timeout(deadline)?;
    peer.set_read_timeout(Some(deadline))?;
    peer.set_write_timeout(Some(deadline))?;

    assert!(control.ingress_reader(deadline).is_err());
    peer.write_all(b"headerbody")?;
    let mut header = [0; 6];
    control.read_exact(&mut header)?;
    assert_eq!(&header, b"header");
    control.write_all(b"request")?;
    let mut body = [0; 4];
    control.read_exact(&mut body)?;
    assert_eq!(&body, b"body");
    let mut request = [0; 7];
    peer.read_exact(&mut request)?;
    assert_eq!(&request, b"request");
    Ok(())
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
#[test]
fn stop_unix_ingress_keeps_the_original_stream_writable() -> io::Result<()> {
    let (stream, mut peer) = UnixStream::pair()?;
    let mut control = ControlStream::Unix(BufReader::with_capacity(0, stream));
    let (mut reader, stop) = control.ingress_reader(Duration::from_secs(2))?;
    let waiting = std::thread::spawn(move || reader.read(&mut [0]));
    stop.stop(&control)?;
    assert_eq!(
        waiting.join().expect("local control reader must settle")?,
        0
    );
    control.write_all(b"ready")?;
    let mut reply = [0; 5];
    peer.read_exact(&mut reply)?;
    assert_eq!(&reply, b"ready");
    Ok(())
}
