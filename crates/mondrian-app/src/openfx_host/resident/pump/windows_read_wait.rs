//! Socket readiness and bounded owner polling on the same receiving thread.

use std::{
    io,
    net::TcpStream,
    os::windows::io::{AsRawHandle, AsRawSocket, AsSocket, FromRawHandle, OwnedHandle},
    ptr,
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::{WAIT_FAILED, WAIT_OBJECT_0},
    Networking::WinSock::{WSAEventSelect, WSAGetLastError, FD_CLOSE, FD_READ, SOCKET_ERROR},
    System::Threading::{
        CreateEventW, CreateWaitableTimerExW, ResetEvent, SetWaitableTimerEx,
        WaitForMultipleObjects, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE, TIMER_ALL_ACCESS,
    },
};

struct ReadWait {
    ready: OwnedHandle,
    deadline: OwnedHandle,
}

thread_local! {
    static READ_WAIT: Option<ReadWait> = {
        #[cfg(test)]
        if std::env::var_os("MONDRIAN_TEST_OPENFX_SOCKET_POLL").is_some() {
            return None;
        }
        ReadWait::new().ok()
    };
}

// The existing timed poll remains available if the OS cannot provide these
// handles. No socket mode or event registration has changed at that point.
pub(super) fn wait(stream: &TcpStream, budget: Duration) -> Option<io::Result<()>> {
    READ_WAIT.with(|wait| wait.as_ref().map(|wait| wait.wait(stream, budget)))
}

impl ReadWait {
    fn new() -> io::Result<Self> {
        // SAFETY: unnamed, non-inheritable event, manually reset before each association.
        let ready = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
        if ready.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: CreateEventW returned a new handle owned by this thread.
        let ready = unsafe { OwnedHandle::from_raw_handle(ready) };
        // SAFETY: unnamed, non-inheritable one-shot timer, automatically reset on wake.
        let deadline = unsafe {
            CreateWaitableTimerExW(
                ptr::null(),
                ptr::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS,
            )
        };
        if deadline.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: CreateWaitableTimerExW returned a new handle owned by this thread.
        let deadline = unsafe { OwnedHandle::from_raw_handle(deadline) };
        Ok(Self { ready, deadline })
    }

    fn wait(&self, stream: &TcpStream, budget: Duration) -> io::Result<()> {
        let socket = stream.as_socket();
        let raw_socket = socket.as_raw_socket() as usize;
        let ready = self.ready.as_raw_handle();
        let deadline = self.deadline.as_raw_handle();
        let ticks = budget.as_nanos().div_ceil(100).clamp(1, i64::MAX as u128) as i64;
        let due = -ticks;
        // SAFETY: the handles remain owned here. Clear the detached event and arm
        // a relative timer without a callback before mutating the socket association.
        if unsafe { ResetEvent(ready) } == 0
            || unsafe { SetWaitableTimerEx(deadline, &due, 0, None, ptr::null(), ptr::null(), 0) }
                == 0
        {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: this receive loop exclusively controls the nonblocking socket.
        // The borrowed descriptors remain live until the association is cleared.
        if unsafe { WSAEventSelect(raw_socket, ready as _, (FD_READ | FD_CLOSE) as i32) }
            == SOCKET_ERROR
        {
            return Err(socket_error());
        }
        let handles = [ready, deadline];
        // SAFETY: both handles and their array outlive the synchronous wait.
        let observed = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
        let result = match observed {
            WAIT_OBJECT_0 => Ok(()),
            value if value == WAIT_OBJECT_0 + 1 => Ok(()),
            WAIT_FAILED => Err(io::Error::last_os_error()),
            _ => Err(io::Error::other("unexpected OpenFX socket wait result")),
        };
        // SAFETY: remove the temporary association before returning to the
        // original reader. The socket stays in its original nonblocking mode.
        if unsafe { WSAEventSelect(raw_socket, 0, 0) } == SOCKET_ERROR {
            return result.and_then(|_| Err(socket_error()));
        }
        result
    }
}

fn socket_error() -> io::Error {
    // SAFETY: called immediately after synchronous WinSock failure on this thread.
    io::Error::from_raw_os_error(unsafe { WSAGetLastError() })
}
