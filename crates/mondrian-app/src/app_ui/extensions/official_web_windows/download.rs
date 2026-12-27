//! Native HTTPS transport for the host's fixed official release catalogue.
//! This module transports bytes only. Admission remains with the verified ZIP
//! installer and its independently pinned archive and file-tree SHA256.
use super::{check_running, Release};
use anyhow::{ensure, Context, Result};
use std::{
    ffi::c_void,
    io::{self, Read, Write},
    ptr::{null, null_mut, NonNull},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::{Duration, Instant},
};
use windows_sys::{core::w, Win32::Networking::WinHttp as http};

const IO_TIMEOUT: i32 = 10_000;
const TOTAL_TIMEOUT: Duration = Duration::from_secs(30 * 60);

struct Handle(NonNull<c_void>);

impl Handle {
    fn owned(raw: *mut c_void) -> io::Result<Self> {
        NonNull::new(raw).map(Self).ok_or_else(io::Error::last_os_error)
    }

    fn raw(&self) -> *mut c_void {
        self.0.as_ptr()
    }

    fn option(&self, option: u32, value: u32) -> io::Result<()> {
        // SAFETY: WinHTTP reads the matching DWORD synchronously.
        check(unsafe {
            http::WinHttpSetOption(
                self.raw(),
                option,
                (&raw const value).cast(),
                size_of_val(&value) as u32,
            )
        })
    }

    fn header_number(&self, header: u32) -> io::Result<Option<u32>> {
        let mut value = 0u32;
        let mut size = size_of_val(&value) as u32;
        // SAFETY: FLAG_NUMBER requests one DWORD; both output arguments
        // refer to live writable values for the duration of the call.
        let ok = unsafe {
            http::WinHttpQueryHeaders(
                self.raw(),
                header | http::WINHTTP_QUERY_FLAG_NUMBER,
                null(),
                (&raw mut value).cast(),
                &raw mut size,
                null_mut(),
            )
        };
        if ok == 0 {
            let error = io::Error::last_os_error();
            return if error.raw_os_error() == Some(http::ERROR_WINHTTP_HEADER_NOT_FOUND as i32) {
                Ok(None)
            } else {
                Err(error)
            };
        }
        if size != size_of_val(&value) as u32 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(Some(value))
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: this handle is exclusively owned and no async operations
        // are allowed by the session.
        unsafe {
            http::WinHttpCloseHandle(self.raw());
        }
    }
}

fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

struct Body<'a>(&'a Handle);

impl Read for Body<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let size = buffer.len().min(u32::MAX as usize);
        if size == 0 {
            return Ok(0);
        }
        let mut received = 0u32;
        // SAFETY: the non-asynchronous request writes at most size bytes
        // into this live buffer and returns the count synchronously.
        check(unsafe {
            http::WinHttpReadData(
                self.0.raw(),
                buffer.as_mut_ptr().cast(),
                size as u32,
                &raw mut received,
            )
        })?;
        if received as usize > size {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(received as usize)
    }
}

pub(super) fn fetch(
    release: &Release,
    file: &mut impl Write,
    stop: &AtomicBool,
    progress: &AtomicU64,
) -> Result<()> {
    check_running(stop)?;
    let url = release.url();
    let path = url
        .strip_prefix("https://github.com/")
        .context("unexpected official release origin")?;
    let path: Vec<u16> = format!("/{path}").encode_utf16().chain([0]).collect();

    // SAFETY: all text arguments are static NUL-terminated wide strings.
    // The session is synchronous and uses the user's system proxy settings.
    let session = Handle::owned(unsafe {
        http::WinHttpOpen(
            w!("Mondrian Web Runtime"),
            http::WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null(),
            null(),
            0,
        )
    })?;
    // SAFETY: the session remains alive through all child handles.
    check(unsafe {
        http::WinHttpSetTimeouts(
            session.raw(),
            IO_TIMEOUT,
            IO_TIMEOUT,
            IO_TIMEOUT,
            IO_TIMEOUT,
        )
    })?;
    session.option(
        http::WINHTTP_OPTION_SECURE_PROTOCOLS,
        http::WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2,
    )?;
    session.option(
        http::WINHTTP_OPTION_REDIRECT_POLICY,
        http::WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP,
    )?;
    session.option(http::WINHTTP_OPTION_MAX_HTTP_AUTOMATIC_REDIRECTS, 5)?;
    // SAFETY: parent session and fixed wide host remain live.
    let connection = Handle::owned(unsafe {
        http::WinHttpConnect(
            session.raw(),
            w!("github.com"),
            http::INTERNET_DEFAULT_HTTPS_PORT,
            0,
        )
    })?;
    // SAFETY: the connection and path outlive the synchronous open call.
    // SECURE requests require normal certificate validation.
    let request = Handle::owned(unsafe {
        http::WinHttpOpenRequest(
            connection.raw(),
            w!("GET"),
            path.as_ptr(),
            null(),
            null(),
            null(),
            http::WINHTTP_FLAG_SECURE,
        )
    })?;
    // Never send default Windows credentials to a release server/redirect.
    request.option(
        http::WINHTTP_OPTION_AUTOLOGON_POLICY,
        http::WINHTTP_AUTOLOGON_SECURITY_LEVEL_HIGH,
    )?;
    request.option(
        http::WINHTTP_OPTION_DISABLE_FEATURE,
        http::WINHTTP_DISABLE_COOKIES,
    )?;
    request.option(http::WINHTTP_OPTION_RECEIVE_RESPONSE_TIMEOUT, 30_000)?;
    check_running(stop)?;
    // SAFETY: GET has no request body, optional headers, async context or
    // response pointer; owned request is a live synchronous handle.
    check(unsafe { http::WinHttpSendRequest(request.raw(), null(), 0, null(), 0, 0, 0) })?;
    check_running(stop)?;
    // SAFETY: the reserved parameter is required to be null.
    check(unsafe { http::WinHttpReceiveResponse(request.raw(), null_mut()) })?;
    let status = request.header_number(http::WINHTTP_QUERY_STATUS_CODE)?;
    ensure!(
        status == Some(200),
        "official Web archive server returned HTTP {status:?}"
    );
    if let Some(length) = request.header_number(http::WINHTTP_QUERY_CONTENT_LENGTH)? {
        ensure!(
            u64::from(length) == release.archive_bytes,
            "unexpected download size"
        );
    }
    copy_body(
        &mut Body(&request),
        file,
        release.archive_bytes,
        stop,
        progress,
    )
}

fn copy_body(
    input: &mut impl Read,
    output: &mut impl Write,
    expected: u64,
    stop: &AtomicBool,
    progress: &AtomicU64,
) -> Result<()> {
    let deadline = Instant::now() + TOTAL_TIMEOUT;
    let mut buffer = vec![0u8; 64 * 1024];
    let mut bytes = 0u64;
    loop {
        check_running(stop)?;
        ensure!(Instant::now() < deadline, "official Web download timed out");
        let count = input.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        bytes = bytes.checked_add(count as u64).context("download size overflow")?;
        ensure!(
            bytes <= expected,
            "official Web download exceeds expected size"
        );
        output.write_all(&buffer[..count])?;
        progress.store(bytes, Ordering::Relaxed);
    }
    check_running(stop)?;
    ensure!(bytes == expected, "incomplete official Web download");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn body_must_match_the_catalog_limit_before_installation() {
        let stop = AtomicBool::new(false);
        let progress = AtomicU64::new(0);
        for (expected, accepted) in [(4, true), (3, false), (5, false)] {
            let mut output = Vec::new();
            let result = copy_body(
                &mut b"test".as_slice(),
                &mut output,
                expected,
                &stop,
                &progress,
            );
            assert_eq!(result.is_ok(), accepted);
            assert!(output.len() as u64 <= expected);
        }
        stop.store(true, Ordering::Release);
        let mut output = Vec::new();
        assert!(copy_body(&mut b"test".as_slice(), &mut output, 4, &stop, &progress).is_err());
        assert!(output.is_empty());
    }
}
