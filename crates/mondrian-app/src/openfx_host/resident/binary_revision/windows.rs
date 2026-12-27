use mondrian_core::MediaFileFingerprint;
use std::fs::{File, OpenOptions};
use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
use std::path::Path;
use windows_sys::Win32::Storage::FileSystem::{
    GetDriveTypeW, GetFinalPathNameByHandleW, FILE_NAME_OPENED, FILE_SHARE_READ, VOLUME_NAME_GUID,
};
const DRIVE_FIXED: u32 = 3; // GetDriveTypeW return value for fixed media.
const VOLUME_PREFIX: &str = r"\\?\Volume{";
const VOLUME_ROOT_LEN: usize = VOLUME_PREFIX.len() + 36 + 2; // GUID, closing brace, backslash

/// Filesystem evidence is meaningful only while the read-share handle is owned.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::openfx_host::resident) struct LocalRevision {
    volume: [u16; VOLUME_ROOT_LEN + 1],
    fingerprint: MediaFileFingerprint,
}

impl LocalRevision {
    fn capture(file: &File) -> Option<Self> {
        let mut path = [0_u16; 512];
        // SAFETY: the borrowed file handle and the entire writable UTF-16
        // buffer remain valid throughout this synchronous query.
        let len = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle(),
                path.as_mut_ptr(),
                path.len() as u32,
                FILE_NAME_OPENED | VOLUME_NAME_GUID,
            )
        } as usize;
        if len <= VOLUME_ROOT_LEN
            || len >= path.len()
            || !path[..VOLUME_PREFIX.len()].iter().copied().eq(VOLUME_PREFIX.encode_utf16())
            || path[VOLUME_ROOT_LEN - 2..VOLUME_ROOT_LEN] != [b'}' as u16, b'\\' as u16]
            || path[VOLUME_ROOT_LEN..len].contains(&(b':' as u16))
        {
            // Alternate streams can share a file ID. Only the unnamed stream
            // of a supported local file is eligible.
            return None;
        }
        let mut volume = [0; VOLUME_ROOT_LEN + 1];
        volume[..VOLUME_ROOT_LEN].copy_from_slice(&path[..VOLUME_ROOT_LEN]);
        // SAFETY: volume is a live NUL-terminated volume GUID root.
        if unsafe { GetDriveTypeW(volume.as_ptr()) } != DRIVE_FIXED {
            return None;
        }
        // This open-handle API also qualifies the filesystem (NTFS or ReFS)
        // and requires a filesystem change stamp and complete object identity.
        let fingerprint = MediaFileFingerprint::capture_open_file(file);
        fingerprint.authorizes_reuse().then_some(Self { volume, fingerprint })
    }
}

pub(super) fn open_for_verification(path: &Path) -> Option<(File, LocalRevision)> {
    // Win32 rejects this open in the presence of a writer or writable mapping.
    // The successful handle disallows subsequent data-write and delete access.
    let file = OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let revision = LocalRevision::capture(&file)?;
    Some((file, revision))
}

#[derive(Debug)]
pub(super) struct HeldBinary {
    _file: File,
    revision: LocalRevision,
}

impl HeldBinary {
    pub(super) fn bind(file: File, revision: LocalRevision) -> Option<Self> {
        // Re-observe the same open object after the full hash. Incomplete or
        // changed revision evidence never becomes an authorization.
        (LocalRevision::capture(&file).as_ref() == Some(&revision))
            .then_some(Self { _file: file, revision })
    }

    pub(super) fn matches_path(&self, path: &Path) -> bool {
        File::open(path).ok().and_then(|file| LocalRevision::capture(&file)).as_ref()
            == Some(&self.revision)
    }
}
