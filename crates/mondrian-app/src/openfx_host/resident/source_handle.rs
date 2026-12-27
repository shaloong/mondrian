//! Read-only Windows file handles for initial clip images and Source replies.
use super::{control_error, invalid, OpenFxHostError};
use std::{
    fs::File,
    io,
    os::windows::io::{AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle},
    process::Child,
    ptr,
};
use windows_sys::Win32::{
    Foundation::{DuplicateHandle, DUPLICATE_SAME_ACCESS, HANDLE},
    Storage::FileSystem::{GetFileType, FILE_GENERIC_READ, FILE_TYPE_DISK},
    System::Threading::GetCurrentProcess,
};

/// On success only the authenticated worker can use the returned process-local
/// value. The caller must commit its exact packet or retire that process.
pub(super) fn duplicate(file: &File, worker: &Child) -> Result<u64, OpenFxHostError> {
    duplicate_to(file, worker.as_raw_handle())
}

fn duplicate_to(file: &File, receiver: HANDLE) -> Result<u64, OpenFxHostError> {
    let mut handle = ptr::null_mut();
    // SAFETY: source and receiver are live borrowed handles. The kernel creates
    // a fresh non-inheritable read-only handle in the specified receiver.
    if unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            file.as_raw_handle(),
            receiver,
            &mut handle,
            FILE_GENERIC_READ,
            0,
            0,
        )
    } == 0
    {
        return Err(control_error(io::Error::last_os_error()));
    }
    Ok(handle.addr() as u64)
}

/// Duplicate the texture or memory and its synchronization object into the worker.
/// Any partial success belongs to that worker. The caller must retire it
/// when publishing the pair fails.
pub(super) fn duplicate_output(
    handles: &[BorrowedHandle<'_>; 2],
    worker: &Child,
) -> Result<[u64; 2], OpenFxHostError> {
    let receiver = worker.as_raw_handle();
    let mut remote = [ptr::null_mut(); 2];
    for (index, handle) in handles.iter().enumerate() {
        // SAFETY: both process handles and the local object remain live.
        if unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                handle.as_raw_handle(),
                receiver,
                &mut remote[index],
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        } == 0
        {
            return Err(control_error(io::Error::last_os_error()));
        }
    }
    Ok(remote.map(|handle| handle.addr() as u64))
}

/// Adopt a receiver-local handle issued by the original parent.
///
/// # Safety
/// The publisher must have duplicated this handle into the receiver and
/// relinquished it to this exact packet. No other receiver may adopt it.
pub(super) unsafe fn admit(value: u64) -> Result<File, OpenFxHostError> {
    let address = usize::try_from(value).map_err(|_| invalid("Source handle overflows"))?;
    let handle = ptr::with_exposed_provenance_mut(address);
    // SAFETY: GetFileType can inspect an opaque handle without adopting it.
    if address == 0 || unsafe { GetFileType(handle) } != FILE_TYPE_DISK {
        return Err(invalid("native Source handle is not a disk file"));
    }
    // SAFETY: the authenticated publisher duplicated this handle into this
    // process for this exact packet. Only this slot adopts it.
    Ok(File::from(unsafe { OwnedHandle::from_raw_handle(handle) }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn duplicate_maps_the_original_bytes_with_read_only_access() {
        let mut backing = tempfile::tempfile().unwrap();
        backing.write_all(b"source").unwrap();
        // SAFETY: the current-process pseudo handle remains valid.
        let value = duplicate_to(&backing, unsafe { GetCurrentProcess() }).unwrap();
        // SAFETY: the successful duplicate belongs solely to this test.
        let mut file = unsafe { admit(value) }.unwrap();
        // SAFETY: neither file is modified through its owner while mapped.
        let mapped = unsafe { memmap2::MmapOptions::new().map(&file) }.unwrap();
        assert_eq!(&mapped[..], b"source");
        drop(mapped);
        assert_eq!(
            file.write(b"replace").unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
    }
}
