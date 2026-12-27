//! Available capacity on the filesystem containing an existing directory.
use std::{io, path::Path};

/// Caller-available bytes, including quota restrictions. This snapshot is
/// an admission hint, never a reservation or a substitute for handling ENOSPC.
#[cfg(unix)]
pub fn available_disk_bytes(directory: &Path) -> io::Result<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(directory.as_os_str().as_bytes())?;
    let mut out = std::mem::MaybeUninit::uninit();
    // SAFETY: path is NUL terminated and out is writable for one statvfs.
    if unsafe { libc::statvfs(path.as_ptr(), out.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: statvfs succeeded and initialized out.
    let stats = unsafe { out.assume_init() };
    let bytes = u128::from(stats.f_frsize) * u128::from(stats.f_bavail);
    u64::try_from(bytes).map_err(io::Error::other)
}

/// Caller-available bytes on the target volume, including quota restrictions.
#[cfg(windows)]
pub fn available_disk_bytes(directory: &Path) -> io::Result<u64> {
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let path = super::windows_extended_path_wide(&std::path::absolute(directory)?)?;
    let mut available = 0;
    // SAFETY: path is a live NUL-terminated wide string. Only the first
    // output is requested, and points at a writable u64 for the call.
    if unsafe {
        GetDiskFreeSpaceExW(
            path.as_ptr(),
            &mut available,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(available)
}

/// Unknown filesystems must not be treated as having infinite space.
#[cfg(not(any(windows, unix)))]
pub fn available_disk_bytes(_: &Path) -> io::Result<u64> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(test)]
mod tests {
    #[test]
    fn queries_an_existing_volume_and_propagates_missing_path() {
        let here = std::env::current_dir().unwrap();
        super::available_disk_bytes(&here).unwrap();
        assert!(super::available_disk_bytes(&here.join("Cargo.toml/invalid")).is_err());
    }
}
