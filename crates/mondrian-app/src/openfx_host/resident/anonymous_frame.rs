//! Shared raster backing for the internal macOS worker.

use std::ffi::{CStr, CString};
use std::fs::File;
use std::io;
use std::os::fd::FromRawFd;

pub(super) fn physical_extent(bytes: usize) -> io::Result<usize> {
    if bytes == 0 {
        return Ok(0);
    }
    // SAFETY: sysconf only queries a process-wide platform constant.
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if page_size <= 0 {
        return Err(io::Error::other("shared frame page size is unavailable"));
    }
    bytes
        .checked_next_multiple_of(page_size as usize)
        .ok_or_else(|| io::Error::other("shared frame page rounding overflows"))
}

fn unlink(name: &CStr) -> io::Result<()> {
    // SAFETY: name is NUL-terminated and borrowed for the syscall.
    if unsafe { libc::shm_unlink(name.as_ptr()) } == 0 {
        return Ok(());
    }
    Err(io::Error::last_os_error())
}

struct CleanupName(CString);

impl Drop for CleanupName {
    fn drop(&mut self) {
        // Remove the unpublished object if preparation failed before unlink.
        let _ = unlink(&self.0);
    }
}

fn backing_name(id: uuid::Uuid) -> CString {
    // Darwin shared memory names have a 31-byte limit.
    let token = id.simple().to_string();
    CString::new(format!("/mofx.{}", &token[..24])).expect("hex name")
}

fn allocate_name(name: CString) -> io::Result<(CleanupName, File)> {
    // SAFETY: the name is NUL-terminated. Exclusive creation transfers a fresh
    // owned descriptor on success. Darwin opens it close-on-exec.
    let fd = unsafe {
        libc::shm_open(
            name.as_ptr(),
            libc::O_CREAT | libc::O_EXCL | libc::O_RDWR,
            0o600 as libc::c_int,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: this is the one owned descriptor returned by shm_open.
    let file = unsafe { File::from_raw_fd(fd) };
    Ok((CleanupName(name), file))
}

pub(super) fn create(bytes: usize) -> io::Result<File> {
    let extent = physical_extent(bytes)?;
    let (name, file) = allocate_name(backing_name(uuid::Uuid::new_v4()))?;
    // Remove the name before reserving pages or sharing the descriptor.
    unlink(&name.0)?;
    file.set_len(extent as u64)?;
    Ok(file)
}

/// Create both access modes before unlinking, then size the common object.
pub(super) fn create_read_delivery(bytes: usize) -> io::Result<(File, File)> {
    let extent = physical_extent(bytes)?;
    let (name, writer) = allocate_name(backing_name(uuid::Uuid::new_v4()))?;
    // SAFETY: the unpublished name still denotes the new object. The second
    // open creates an independent, read-only, close-on-exec descriptor.
    let fd = unsafe { libc::shm_open(name.0.as_ptr(), libc::O_RDONLY) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: ownership of the descriptor was transferred by shm_open.
    let reader = unsafe { File::from_raw_fd(fd) };
    unlink(&name.0)?;
    writer.set_len(extent as u64)?;
    Ok((writer, reader))
}
