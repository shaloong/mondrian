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
    os::windows::ffi::OsStrExt,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{LocalFree, GENERIC_EXECUTE, GENERIC_READ},
    Security::{
        Authorization as acl, FreeSid,
        Isolation::{CreateAppContainerProfile, DeleteAppContainerProfile},
        DACL_SECURITY_INFORMATION, NO_INHERITANCE, PSID, SECURITY_CAPABILITIES,
    },
    Storage::FileSystem::DeleteFileW,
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

    fn read_execute(&self, path: &Path) -> io::Result<()> {
        let name = wide(path)?;
        let mut old = null_mut();
        let mut descriptor = null_mut();
        // SAFETY: Windows returns a local allocation containing the DACL.
        // Retain it through the copy, then release both native allocations.
        unsafe {
            win_result(acl::GetNamedSecurityInfoW(
                name.as_ptr(),
                acl::SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                &mut old,
                null_mut(),
                &mut descriptor,
            ))?;
            let mut entry = acl::EXPLICIT_ACCESS_W {
                grfAccessPermissions: GENERIC_READ | GENERIC_EXECUTE,
                grfAccessMode: acl::GRANT_ACCESS,
                grfInheritance: NO_INHERITANCE,
                ..Default::default()
            };
            acl::BuildTrusteeWithSidW(&mut entry.Trustee, self.sid);
            let mut next = null_mut();
            let result =
                win_result(acl::SetEntriesInAclW(1, &entry, old, &mut next)).and_then(|()| {
                    win_result(acl::SetNamedSecurityInfoW(
                        name.as_ptr(),
                        acl::SE_FILE_OBJECT,
                        DACL_SECURITY_INFORMATION,
                        null_mut(),
                        null_mut(),
                        next,
                        null(),
                    ))
                });
            if !next.is_null() {
                LocalFree(next.cast());
            }
            if !descriptor.is_null() {
                LocalFree(descriptor);
            }
            result
        }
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
) -> io::Result<Child> {
    let profile = Profile::new(launch.instance)?;
    profile.read_execute(launch.directory)?;
    profile.read_execute(launch.image)?;
    let launch = Launch {
        program: launch.image,
        args: Vec::new(),
        profile: Some(launch.directory),
        env: environment()?,
    };
    platform::spawn_native(&launch, input, output, profile)
}
