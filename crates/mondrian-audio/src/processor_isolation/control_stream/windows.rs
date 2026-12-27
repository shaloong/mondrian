//! Local byte pipe with one overlapped operation per owning lane.

use std::cell::Cell;
use std::io::{self, BufReader, Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::process::Child;
use std::ptr::{null, null_mut};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{
    ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_OPERATION_ABORTED,
    ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED, HANDLE, INVALID_HANDLE_VALUE, WAIT_FAILED,
    WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED,
    OPEN_EXISTING, PIPE_ACCESS_DUPLEX, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, GetNamedPipeServerProcessId,
    PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, ResetEvent, SetEvent, WaitForMultipleObjects, WaitForSingleObject, INFINITE,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

const PIPE_PREFIX: &str = r"\\.\pipe\mondrian-audio-";
const PIPE_BUFFER_BYTES: u32 = 4096;

pub(super) fn is_pipe_endpoint(endpoint: &str) -> bool {
    endpoint.starts_with(PIPE_PREFIX)
}

pub(in crate::processor_isolation) struct PipeListener {
    handle: OwnedHandle,
    endpoint: String,
}

impl PipeListener {
    pub(in crate::processor_isolation) fn bind() -> io::Result<Self> {
        Self::bind_id(uuid::Uuid::new_v4())
    }

    fn bind_id(id: uuid::Uuid) -> io::Result<Self> {
        let endpoint = format!("{PIPE_PREFIX}{}-{id}", std::process::id());
        let name = wide(&endpoint);
        // SAFETY: name is NUL-terminated. No security descriptor is borrowed.
        // The first-instance flag prevents joining an existing pipe name.
        let raw = unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                PIPE_BUFFER_BYTES,
                PIPE_BUFFER_BYTES,
                0,
                null(),
            )
        };
        Ok(Self { handle: owned_file(raw)?, endpoint })
    }

    pub(in crate::processor_isolation) fn endpoint(&self) -> &str {
        &self.endpoint
    }

    pub(in crate::processor_isolation) fn accept(
        self,
        child: &Child,
        deadline: Instant,
    ) -> io::Result<PipeStream> {
        self.accept_peer(child.id(), Some(child.as_raw_handle()), deadline)
    }

    fn accept_peer(
        self,
        expected_pid: u32,
        process: Option<HANDLE>,
        deadline: Instant,
    ) -> io::Result<PipeStream> {
        let completion = Event::new()?;
        let mut state = completion.operation()?;
        let operation = &raw mut state;
        let pipe = self.handle.as_raw_handle();
        let timeout = deadline.saturating_duration_since(Instant::now());
        if timeout.is_zero() {
            return Err(timed_out());
        }
        // SAFETY: the operation stays at this address until it completes.
        // The listener and optional child process remain owned throughout.
        if unsafe { ConnectNamedPipe(pipe, operation) } == 0 {
            let error = io::Error::last_os_error();
            match code(&error) {
                Some(ERROR_PIPE_CONNECTED) => {}
                Some(ERROR_IO_PENDING) => {
                    // SAFETY: state, completion and any child stay live through the wait.
                    unsafe {
                        wait_pending(
                            pipe,
                            operation,
                            completion.raw(),
                            process,
                            Some(timeout),
                            WaitPeer::Exit,
                        )
                    }?;
                }
                _ => return Err(error),
            }
        }
        let mut pid = 0;
        // SAFETY: this is the connected server handle and pid is writable.
        check(unsafe { GetNamedPipeClientProcessId(pipe, &mut pid) })?;
        check_peer(pid, expected_pid)?;
        // A reply is transmitted in small frames and decoded field by field.
        // Retain prefetched bytes here across decoder calls and write exchanges.
        Ok(PipeStream::new(
            self.handle,
            completion,
            super::super::native_audio_object_wire::INLINE_OBJECT_REPLY_BYTES,
        ))
    }
}

pub(in crate::processor_isolation) struct PipeStream {
    io: BufReader<PipeIo>,
}

struct PipeIo {
    // A dedicated read lane shares only the connected handle. Its completion
    // and stop events are separate from the main lane's completion event.
    pipe: Arc<OwnedHandle>,
    completion: Event,
    read_timeout: Cell<Option<Duration>>,
    write_timeout: Cell<Option<Duration>>,
}

impl PipeStream {
    fn new(pipe: OwnedHandle, completion: Event, read_capacity: usize) -> Self {
        let io = PipeIo {
            pipe: Arc::new(pipe),
            completion,
            read_timeout: Cell::new(None),
            write_timeout: Cell::new(None),
        };
        Self { io: BufReader::with_capacity(read_capacity, io) }
    }

    pub(super) fn connect(endpoint: &str) -> io::Result<Self> {
        let suffix = endpoint.strip_prefix(PIPE_PREFIX).ok_or_else(bad_endpoint)?;
        let (pid, nonce) = suffix.split_once('-').ok_or_else(bad_endpoint)?;
        let pid = pid.parse::<u32>().ok().filter(|pid| *pid != 0).ok_or_else(bad_endpoint)?;
        uuid::Uuid::parse_str(nonce).map_err(|_| bad_endpoint())?;
        let name = wide(endpoint);
        // SAFETY: the name is valid for this call. No security attributes or
        // template are borrowed. The server can identify the child token,
        // with no authority to impersonate it.
        let raw = unsafe {
            CreateFileW(
                name.as_ptr(),
                windows_sys::Win32::Foundation::GENERIC_READ
                    | windows_sys::Win32::Foundation::GENERIC_WRITE,
                0,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                null_mut(),
            )
        };
        let pipe = owned_file(raw)?;
        let mut server_pid = 0;
        // SAFETY: this is the connected client handle and server_pid is writable.
        check(unsafe { GetNamedPipeServerProcessId(pipe.as_raw_handle(), &mut server_pid) })?;
        check_peer(server_pid, pid)?;
        // Worker reads can hand off from the main lane to the ingress thread.
        // Capacity zero keeps the Worker byte cursor in the pipe itself.
        Ok(Self::new(pipe, Event::new()?, 0))
    }

    pub(super) fn set_read_timeout(&self, timeout: Duration) {
        self.io.get_ref().read_timeout.set(Some(timeout));
    }

    pub(super) fn set_write_timeout(&self, timeout: Duration) {
        self.io.get_ref().write_timeout.set(Some(timeout));
    }

    pub(super) fn ingress_reader(&self) -> io::Result<(PipeReader, StopPipeReader)> {
        if self.io.capacity() != 0 {
            return Err(io::Error::other("only the worker can hand off pipe reads"));
        }
        let stop = Arc::new(Event::new()?);
        Ok((
            PipeReader {
                pipe: self.io.get_ref().pipe.clone(),
                stop: stop.clone(),
                completion: Event::new()?,
            },
            StopPipeReader(stop),
        ))
    }
}

impl Read for PipeStream {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        self.io.read(bytes)
    }
}

impl Write for PipeStream {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        // The pipe is duplex. A write cannot consume or invalidate a reply byte.
        self.io.get_mut().write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Read for PipeIo {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        read(
            self.pipe.as_raw_handle(),
            &self.completion,
            None,
            self.read_timeout.get(),
            bytes,
        )
    }
}

impl Write for PipeIo {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        let pipe = self.pipe.as_raw_handle();
        let mut state = self.completion.operation()?;
        let operation = &raw mut state;
        // SAFETY: finish_io settles this exact operation before the borrowed
        // buffer or operation can leave scope. There is one issuing writer.
        unsafe {
            let result = WriteFile(
                pipe,
                bytes.as_ptr(),
                io_bytes(bytes.len()),
                null_mut(),
                operation,
            );
            finish_io(
                pipe,
                operation,
                self.completion.raw(),
                result,
                None,
                self.write_timeout.get(),
            )
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(in crate::processor_isolation) struct PipeReader {
    pipe: Arc<OwnedHandle>,
    stop: Arc<Event>,
    completion: Event,
}

impl Read for PipeReader {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        read(
            self.pipe.as_raw_handle(),
            &self.completion,
            Some(self.stop.raw()),
            // There is an explicit stop event, so an idle ingress read never
            // has to cancel and restart in the middle of decoding a command.
            None,
            bytes,
        )
    }
}

pub(in crate::processor_isolation) struct StopPipeReader(Arc<Event>);

impl StopPipeReader {
    pub(super) fn stop(self) -> io::Result<()> {
        // SAFETY: the signal stays owned by the reader until its next read ends.
        check(unsafe { SetEvent(self.0.raw()) })
    }
}

fn read(
    pipe: HANDLE,
    completion: &Event,
    stop: Option<HANDLE>,
    timeout: Option<Duration>,
    bytes: &mut [u8],
) -> io::Result<usize> {
    if bytes.is_empty() {
        return Ok(0);
    }
    let mut state = completion.operation()?;
    let operation = &raw mut state;
    // SAFETY: the writer cannot borrow this buffer and finish_io settles the
    // read before the caller regains access to the buffer.
    let result = unsafe {
        let result = ReadFile(
            pipe,
            bytes.as_mut_ptr(),
            io_bytes(bytes.len()),
            null_mut(),
            operation,
        );
        finish_io(pipe, operation, completion.raw(), result, stop, timeout)
    };
    match result {
        Err(error)
            if matches!(
                code(&error),
                Some(ERROR_BROKEN_PIPE | ERROR_NO_DATA | ERROR_PIPE_NOT_CONNECTED)
            ) =>
        {
            Ok(0)
        }
        result => result,
    }
}

// SAFETY: operation is the just-issued request on pipe. Its address, buffer,
// completion event and optional stop event must remain valid until settlement.
unsafe fn finish_io(
    pipe: HANDLE,
    operation: *mut OVERLAPPED,
    completion: HANDLE,
    issued: i32,
    stop: Option<HANDLE>,
    timeout: Option<Duration>,
) -> io::Result<usize> {
    if issued != 0 {
        return unsafe { transfer_result(pipe, operation, false) };
    }
    let error = io::Error::last_os_error();
    if code(&error) != Some(ERROR_IO_PENDING) {
        return Err(error);
    }
    unsafe {
        wait_pending(
            pipe,
            operation,
            completion,
            stop,
            timeout,
            WaitPeer::StopRead,
        )
    }
}

enum WaitPeer {
    Exit,
    StopRead,
}

// No return path may outlive this pending operation or its borrowed buffer.
// If cancellation races completion, return the actual byte count so the
// caller can distinguish completion from a cancelled transfer.
// SAFETY: same request ownership as finish_io, with an outstanding operation
// and an optional live interrupt handle. Rust must not access its state yet.
unsafe fn wait_pending(
    pipe: HANDLE,
    operation: *mut OVERLAPPED,
    completion: HANDLE,
    interrupt: Option<HANDLE>,
    timeout: Option<Duration>,
    peer: WaitPeer,
) -> io::Result<usize> {
    let budget = wait_millis(timeout);
    // SAFETY: the operation keeps its distinct completion event alive and the
    // caller holds the optional other event/process through this call.
    let wait = unsafe {
        if let Some(interrupt) = interrupt {
            let handles = [completion, interrupt];
            WaitForMultipleObjects(2, handles.as_ptr(), 0, budget)
        } else {
            WaitForSingleObject(completion, budget)
        }
    };
    if wait == WAIT_OBJECT_0 {
        return unsafe { transfer_result(pipe, operation, false) };
    }
    let reason = match wait {
        WAIT_TIMEOUT => timed_out(),
        WAIT_FAILED => io::Error::last_os_error(),
        _ => match peer {
            WaitPeer::Exit => {
                io::Error::new(io::ErrorKind::BrokenPipe, "worker exited before connecting")
            }
            WaitPeer::StopRead => io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "native reader owner closed",
            ),
        },
    };
    // SAFETY: cancellation addresses only the issuing lane's live operation.
    // Even if it was already completed or cancellation fails, we must settle.
    unsafe { CancelIoEx(pipe, operation) };
    match unsafe { transfer_result(pipe, operation, true) } {
        Err(error) if code(&error) == Some(ERROR_OPERATION_ABORTED) => Err(reason),
        result => result,
    }
}

unsafe fn transfer_result(
    pipe: HANDLE,
    operation: *const OVERLAPPED,
    wait: bool,
) -> io::Result<usize> {
    let mut bytes = 0;
    // SAFETY: this operation was issued on pipe, stays at its original address,
    // and owns a live event. bytes is writable for the call.
    check(unsafe { GetOverlappedResult(pipe, operation, &mut bytes, i32::from(wait)) })?;
    Ok(bytes as usize)
}

struct Event(OwnedHandle);

impl Event {
    fn new() -> io::Result<Self> {
        // SAFETY: create a private manual-reset event with no borrowed inputs.
        let raw = unsafe { CreateEventW(null(), 1, 0, null()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: CreateEventW transferred the unique owned handle.
        Ok(Self(unsafe { OwnedHandle::from_raw_handle(raw) }))
    }

    fn raw(&self) -> HANDLE {
        self.0.as_raw_handle()
    }

    fn operation(&self) -> io::Result<OVERLAPPED> {
        // SAFETY: only this lane can issue I/O using the completion event,
        // and the preceding operation has completed.
        check(unsafe { ResetEvent(self.raw()) })?;
        Ok(OVERLAPPED { hEvent: self.raw(), ..OVERLAPPED::default() })
    }
}

fn owned_file(raw: HANDLE) -> io::Result<OwnedHandle> {
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: CreateFileW/CreateNamedPipeW returned a new owned handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
}

fn wait_millis(timeout: Option<Duration>) -> u32 {
    timeout.map_or(INFINITE, |timeout| {
        timeout.as_nanos().div_ceil(1_000_000).min(u128::from(INFINITE - 1)) as u32
    })
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(Some(0)).collect()
}

fn io_bytes(len: usize) -> u32 {
    len.min(u32::MAX as usize) as u32
}

fn check(result: i32) -> io::Result<()> {
    if result == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn code(error: &io::Error) -> Option<u32> {
    error.raw_os_error().map(|error| error as u32)
}

fn timed_out() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "native pipe I/O deadline")
}

fn bad_endpoint() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "invalid native pipe endpoint")
}

fn check_peer(pid: u32, expected: u32) -> io::Result<()> {
    if pid != expected {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "unexpected native pipe peer",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_TIMEOUT: Duration = Duration::from_secs(5);

    fn connected() -> io::Result<(PipeStream, PipeStream)> {
        let listener = PipeListener::bind()?;
        let client = PipeStream::connect(listener.endpoint())?;
        let server =
            listener.accept_peer(std::process::id(), None, Instant::now() + TEST_TIMEOUT)?;
        for stream in [&client, &server] {
            stream.set_read_timeout(TEST_TIMEOUT);
            stream.set_write_timeout(TEST_TIMEOUT);
        }
        Ok((client, server))
    }

    #[test]
    fn accepts_only_the_expected_peer_and_releases_timed_out_listener() -> io::Result<()> {
        let id = uuid::Uuid::new_v4();
        let listener = PipeListener::bind_id(id)?;
        let errno = listener
            .accept_peer(
                std::process::id(),
                None,
                Instant::now() + Duration::from_millis(20),
            )
            .err()
            .expect("idle listen must time out");
        assert_eq!(errno.kind(), io::ErrorKind::TimedOut);

        let listener = PipeListener::bind_id(id)?;
        let _client = PipeStream::connect(listener.endpoint())?;
        let errno = listener
            .accept_peer(0, None, Instant::now() + TEST_TIMEOUT)
            .err()
            .expect("owner mismatch must refuse the connection");
        assert_eq!(errno.kind(), io::ErrorKind::PermissionDenied);
        Ok(())
    }

    #[test]
    fn read_deadline_preserves_later_bytes_and_peer_close_is_eof() -> io::Result<()> {
        let (mut client, mut server) = connected()?;
        server.set_read_timeout(Duration::from_millis(20));
        let mut bytes = [0; 4];
        assert_eq!(
            server.read(&mut bytes).unwrap_err().kind(),
            io::ErrorKind::TimedOut
        );
        server.set_read_timeout(TEST_TIMEOUT);
        client.write_all(b"ab")?;
        server.read_exact(&mut bytes[..2])?;
        client.write_all(b"cd")?;
        server.read_exact(&mut bytes[2..])?;
        assert_eq!(&bytes, b"abcd");
        client.write_all(b"ack")?;
        drop(client);
        server.read_exact(&mut bytes[..3])?;
        assert_eq!(&bytes[..3], b"ack");
        assert_eq!(server.read(&mut bytes)?, 0);
        Ok(())
    }

    #[test]
    fn reply_prefetch_preserves_stream_order_across_writes_and_peer_close() -> io::Result<()> {
        let (mut client, mut server) = connected()?;
        client.write_all(b"reply")?;
        let mut first = [0; 1];
        server.read_exact(&mut first)?;
        assert_eq!(&first, b"r");
        assert_eq!(server.io.buffer(), b"eply");

        server.write_all(b"next")?;
        let mut request = [0; 4];
        client.read_exact(&mut request)?;
        assert_eq!(&request, b"next");
        client.write_all(b"done")?;
        drop(client);

        let mut remaining = [0; 8];
        server.read_exact(&mut remaining)?;
        assert_eq!(&remaining, b"eplydone");
        assert_eq!(server.read(&mut first)?, 0);
        Ok(())
    }

    #[test]
    fn stopping_a_pending_ingress_read_keeps_the_reply_lane_open() -> io::Result<()> {
        let (mut client, mut server) = connected()?;
        let (reader, stop) = client.ingress_reader()?;
        let mut bytes = [0_u8; 1];
        let mut state = reader.completion.operation()?;
        let operation = &raw mut state;
        let pipe = reader.pipe.as_raw_handle();
        // SAFETY: the peer has submitted no data. Settle the operation before
        // any assertions, error propagation or access to its stack buffer.
        let (wrote, stopped, settled) = unsafe {
            let issued = ReadFile(pipe, bytes.as_mut_ptr(), 1, null_mut(), operation);
            let issue_error = io::Error::last_os_error();
            if issued != 0 || code(&issue_error) != Some(ERROR_IO_PENDING) {
                return Err(io::Error::other("idle ingress must have a pending read"));
            }
            let wrote = client.write_all(b"a");
            let stopped = stop.stop();
            let settled = wait_pending(
                pipe,
                operation,
                reader.completion.raw(),
                Some(reader.stop.raw()),
                Some(TEST_TIMEOUT),
                WaitPeer::StopRead,
            );
            (wrote, stopped, settled)
        };
        wrote?;
        stopped?;
        assert_eq!(
            settled.unwrap_err().kind(),
            io::ErrorKind::ConnectionAborted
        );
        drop(reader);
        client.write_all(b"b")?;
        let mut reply = [0; 2];
        server.read_exact(&mut reply)?;
        assert_eq!(&reply, b"ab");
        Ok(())
    }
}
