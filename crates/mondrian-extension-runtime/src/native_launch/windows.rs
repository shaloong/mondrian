//! LPAC identity and ACL grant are exclusive to one private image directory.
//! The image is never made writable by the provider. The process job and
//! profile are retired by the host.
use super::*;
use crate::launch::{
    platform::{self, Child},
    Launch,
};
use std::{
    ffi::OsString,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        fs::MetadataExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::PathBuf,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::{
        Authorization as acl, FreeSid, GetSecurityDescriptorDacl, GetTokenInformation,
        Isolation::{
            CreateAppContainerProfile, DeleteAppContainerProfile, GetAppContainerFolderPath,
        },
        TokenUser, DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSID,
        SECURITY_CAPABILITIES, TOKEN_QUERY, TOKEN_USER,
    },
    Storage::FileSystem::{DeleteFileW, FILE_ATTRIBUTE_REPARSE_POINT},
    System::{
        Com::CoTaskMemFree,
        Threading::{GetCurrentProcess, OpenProcessToken},
    },
};

pub(in crate::launch) struct Profile {
    name: Vec<u16>,
    sid: PSID,
    live: bool,
}

fn wide(path: &Path) -> io::Result<Vec<u16>> {
    let mut value: Vec<u16> = path.as_os_str().encode_wide().collect();
    if value.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    value.push(0);
    Ok(value)
}

fn win_result(code: u32) -> io::Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(code as i32))
    }
}

fn profile_result(code: i32) -> io::Result<()> {
    if code >= 0 {
        Ok(())
    } else {
        Err(io::Error::other(format!("AppContainer HRESULT {code:#x}")))
    }
}

fn profile_name(instance: [u8; 16]) -> io::Result<Vec<u16>> {
    use std::fmt::Write;
    let mut id = String::from("Mondrian.Runtime.");
    for byte in instance {
        write!(&mut id, "{byte:02x}").map_err(io::Error::other)?;
    }
    Ok(id.encode_utf16().chain([0]).collect())
}

fn delete_profile(name: &[u16]) -> io::Result<()> {
    // SAFETY: only a terminated, host-generated profile name is supplied.
    // Windows treats deletion of a missing profile as success.
    profile_result(unsafe { DeleteAppContainerProfile(name.as_ptr()) })
}

/// Legacy Win32 deletion checks image mappings and observes delete sharing.
/// An exclusive read/write open would also reject unrelated read handles.
pub(super) fn retire_image(path: &Path) -> io::Result<()> {
    let path = wide(&path.canonicalize()?)?;
    // SAFETY: the host supplies its private verified image; the path is
    // terminated and remains live for the duration of the call.
    if unsafe { DeleteFileW(path.as_ptr()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(super) fn recover_profile(instance: [u8; 16]) -> io::Result<()> {
    delete_profile(&profile_name(instance)?)
}

impl Profile {
    fn new(instance: [u8; 16]) -> io::Result<Self> {
        let name = profile_name(instance)?;
        let mut sid = null_mut();
        // SAFETY: the UTF-16 name is terminated, and the output owns a SID
        // only on success. No additional capabilities are requested.
        profile_result(unsafe {
            CreateAppContainerProfile(
                name.as_ptr(),
                name.as_ptr(),
                name.as_ptr(),
                null(),
                0,
                &mut sid,
            )
        })?;
        Ok(Self { name, sid, live: true })
    }

    pub(in crate::launch) fn capabilities(&self) -> SECURITY_CAPABILITIES {
        SECURITY_CAPABILITIES { AppContainerSid: self.sid, ..Default::default() }
    }

    pub(in crate::launch) fn retire(&mut self) -> io::Result<()> {
        if self.live {
            // SAFETY: the owned name remains valid and identifies only this profile.
            delete_profile(&self.name)?;
            self.live = false;
        }
        Ok(())
    }

    /// Native providers have no private filesystem grant. Windows creates
    /// a profile with conditional full-access grants for its AppContainer SID.
    /// Replace those grants before launching the guest, including inherited
    /// ones. The ordinary user and SYSTEM retain control for reclamation.
    fn restrict_storage(&self, launch: &NativeLaunch<'_>) -> io::Result<()> {
        let container_sid = sid_string(self.sid)?;
        let user_sid = current_user_sid()?;
        let sid_text: Vec<u16> = container_sid.encode_utf16().chain([0]).collect();
        let mut folder = null_mut();
        // SAFETY: the SID string is NUL-terminated, and the returned folder is
        // a CoTaskMemFree-owned string on success.
        profile_result(unsafe { GetAppContainerFolderPath(sid_text.as_ptr(), &mut folder) })?;
        if folder.is_null() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        // SAFETY: Win32 returns a terminated UTF-16 string. Bound the search by
        // Windows' maximum extended path length and copy before freeing it.
        let path = unsafe {
            let mut len = 0;
            while len < 32768 && *folder.add(len) != 0 {
                len += 1;
            }
            let path = if len < 32768 {
                Ok(PathBuf::from(OsString::from_wide(
                    std::slice::from_raw_parts(folder, len),
                )))
            } else {
                Err(io::Error::from(io::ErrorKind::InvalidData))
            };
            CoTaskMemFree(folder.cast());
            path
        }?;
        let moniker = String::from_utf16_lossy(&self.name[..self.name.len() - 1]);
        let root = path
            .ancestors()
            .find(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.eq_ignore_ascii_case(&moniker))
            })
            .ok_or_else(|| io::Error::other("unexpected AppContainer profile path"))?;
        if !root.is_absolute() {
            return Err(io::ErrorKind::InvalidData.into());
        }

        restrict_tree(root, &user_sid, &container_sid, true)?;
        // The instance root has host-only ownership and capacity markers.
        // The guest receives traversal plus read/execute access to its own
        // verified payload only, never inherited instance-wide permissions.
        let metadata = std::fs::symlink_metadata(launch.directory)?;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 || !metadata.is_dir() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        set_private_acl(launch.directory, true, false, &user_sid, &container_sid)?;
        if let Some(payload) = launch.payload {
            restrict_tree(payload, &user_sid, &container_sid, false)?;
        } else {
            let metadata = std::fs::symlink_metadata(launch.image)?;
            if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 || !metadata.is_file()
            {
                return Err(io::ErrorKind::InvalidData.into());
            }
            set_private_acl(launch.image, false, false, &user_sid, &container_sid)?;
        }
        Ok(())
    }
}

// Validate the host-created tree before changing any ACL. Reparse points
// and special files never enter the payload or the private profile.
fn restrict_tree(root: &Path, user: &str, container: &str, inherit_guest: bool) -> io::Result<()> {
    const MAX_OBJECTS: usize = 8193;
    let mut pending = vec![root.to_owned()];
    let mut objects = Vec::new();
    while let Some(object) = pending.pop() {
        let metadata = std::fs::symlink_metadata(&object)?;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
            || !(metadata.is_dir() || metadata.is_file())
        {
            return Err(io::Error::other("invalid private native tree"));
        }
        if metadata.is_dir() {
            for entry in std::fs::read_dir(&object)? {
                if pending.len() + objects.len() >= MAX_OBJECTS {
                    return Err(io::Error::other("oversized private native tree"));
                }
                pending.push(entry?.path());
            }
        }
        objects.push((object, metadata.is_dir()));
        if pending.len() + objects.len() > MAX_OBJECTS {
            return Err(io::Error::other("oversized private native tree"));
        }
    }
    for (object, directory) in objects {
        set_private_acl(
            &object,
            directory,
            inherit_guest && directory,
            user,
            container,
        )?;
    }
    Ok(())
}

fn sid_string(sid: PSID) -> io::Result<String> {
    let mut text = null_mut();
    // SAFETY: callers hold a valid SID. The returned string is allocated by
    // LocalAlloc and remains valid until released here.
    unsafe {
        if acl::ConvertSidToStringSidW(sid, &mut text) == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut len = 0;
        while *text.add(len) != 0 {
            len += 1;
        }
        let result = String::from_utf16(std::slice::from_raw_parts(text, len))
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidData));
        LocalFree(text.cast());
        result
    }
}

fn current_user_sid() -> io::Result<String> {
    let mut token = null_mut();
    // SAFETY: query the current process token. The allocated, aligned buffer
    // owns the TOKEN_USER and its SID until sid_string has copied it.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = OwnedHandle::from_raw_handle(token);
        let mut bytes = 0;
        GetTokenInformation(token.as_raw_handle(), TokenUser, null_mut(), 0, &mut bytes);
        if bytes < size_of::<TOKEN_USER>() as u32 {
            return Err(io::Error::last_os_error());
        }
        let mut buffer = vec![0usize; (bytes as usize).div_ceil(size_of::<usize>())];
        if GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buffer.as_mut_ptr().cast(),
            bytes,
            &mut bytes,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        sid_string((*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid)
    }
}

/// These are newly created, launch-owned objects. A protected allowlist
/// prevents the default profile or parent ACL from granting guest writes.
/// In particular, do not retain its default conditional full-access ACEs.
/// OWNER RIGHTS disables the implicit WRITE_DAC grant to the object owner.
/// An LPAC access check must also satisfy its package SID's read-only grant.
fn set_private_acl(
    path: &Path,
    directory: bool,
    guest_inherits: bool,
    user: &str,
    container: &str,
) -> io::Result<()> {
    let name = wide(path)?;
    let flags = if directory { "OICI" } else { "" };
    let guest_flags = if guest_inherits { flags } else { "" };
    let sddl = format!(
        "D:P(A;{flags};FA;;;SY)(A;{flags};FA;;;BA)(A;{flags};FA;;;{user})(A;{guest_flags};FRFX;;;{container})(A;{flags};RC;;;OW)"
    );
    let sddl: Vec<u16> = sddl.encode_utf16().chain([0]).collect();
    let mut descriptor = null_mut();
    // SAFETY: the SID strings came from Win32, and the SDDL and path buffers
    // are terminated. The returned descriptor owns the DACL until LocalFree.
    unsafe {
        if acl::ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            acl::SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let mut present = 0;
        let mut defaulted = 0;
        let mut dacl = null_mut();
        let result = if GetSecurityDescriptorDacl(
            descriptor,
            &mut present,
            &mut dacl,
            &mut defaulted,
        ) == 0
        {
            Err(io::Error::last_os_error())
        } else if present == 0 || dacl.is_null() {
            Err(io::ErrorKind::InvalidData.into())
        } else {
            win_result(acl::SetNamedSecurityInfoW(
                name.as_ptr(),
                acl::SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                dacl,
                null_mut(),
            ))
        };
        LocalFree(descriptor.cast());
        result
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        let _ = self.retire();
        // SAFETY: CreateAppContainerProfile returned this owned SID.
        unsafe {
            FreeSid(self.sid);
        }
    }
}

fn environment() -> io::Result<Vec<(&'static str, OsString)>> {
    // CreateProcessW uses these environment variables to establish its
    // lowbox environment. Never forward arbitrary application variables.
    let root = std::env::var_os("SystemRoot").ok_or(io::ErrorKind::NotFound)?;
    let path = Path::new(&root).join("System32");
    let mut env = vec![
        ("PATH", path.into_os_string()),
        ("SystemRoot", root.clone()),
        ("windir", root),
    ];
    for key in ["LOCALAPPDATA", "USERPROFILE", "TEMP", "TMP"] {
        env.push((key, std::env::var_os(key).ok_or(io::ErrorKind::NotFound)?));
    }
    env.sort_unstable_by_key(|(key, _)| key.to_ascii_lowercase());
    Ok(env)
}

pub(super) fn spawn(
    launch: &NativeLaunch<'_>,
    input: PipeReader,
    output: PipeWriter,
    launcher: super::super::WorkerLauncher,
) -> io::Result<Child> {
    let profile = Profile::new(launch.instance)?;
    profile.restrict_storage(launch)?;
    let launch = Launch {
        program: launch.image,
        args: Vec::new(),
        profile: Some(launch.directory),
        env: environment()?,
        browser: false,
    };
    launcher.create(move || platform::spawn_native(&launch, input, output, profile))
}
