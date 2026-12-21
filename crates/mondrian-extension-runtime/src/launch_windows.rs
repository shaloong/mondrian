//! Stable std does not expose a spawn-time handle allowlist. Create only
//! trusted workers with explicit argv, environment and standard streams.
use super::native::windows::Profile;
use super::*;
use std::{
    fs::OpenOptions,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::ExitStatusExt,
    },
    ptr::{null, null_mut},
};
use windows_sys::Win32::System::WindowsProgramming::{
    PROCESS_CREATION_ALL_APPLICATION_PACKAGES_OPT_OUT, PROCESS_CREATION_CHILD_PROCESS_RESTRICTED,
};
use windows_sys::Win32::{
    Foundation::{SetHandleInformation, HANDLE_FLAG_INHERIT, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::{JobObjects as jobs, Threading as win},
};

pub(super) struct Child {
    process: OwnedHandle,
    job: Option<OwnedHandle>,
    profile: Option<Profile>,
}

// Lifetime boundary only. The browser may create helpers before its first
// handshake, so assign at creation and keep the sole job handle in the host.
fn worker_job(native: bool) -> io::Result<OwnedHandle> {
    // SAFETY: null attributes create an unnamed, non-inheritable job. Take
    // ownership immediately so every configuration or launch error closes it.
    let handle = unsafe { jobs::CreateJobObjectW(null(), null()) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a successful CreateJobObjectW returns a new owned handle.
    let job = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mut limits = jobs::JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = jobs::JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    if native {
        limits.BasicLimitInformation.LimitFlags |= jobs::JOB_OBJECT_LIMIT_ACTIVE_PROCESS
            | jobs::JOB_OBJECT_LIMIT_PROCESS_MEMORY
            | jobs::JOB_OBJECT_LIMIT_PROCESS_TIME;
        limits.BasicLimitInformation.ActiveProcessLimit = 1;
        limits.BasicLimitInformation.PerProcessUserTimeLimit =
            super::native::CPU_SECONDS as i64 * 10_000_000;
        limits.ProcessMemoryLimit = super::native::MEMORY_BYTES;
    }
    // SAFETY: the size and class describe the initialized limits value.
    if unsafe {
        jobs::SetInformationJobObject(
            job.as_raw_handle(),
            jobs::JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(job)
}

impl Process for Child {
    fn status(&mut self, blocking: bool) -> io::Result<Option<ExitStatus>> {
        let handle = self.process.as_raw_handle();
        // SAFETY: the live process handle is owned by self, with wait and query rights.
        unsafe {
            match win::WaitForSingleObject(handle, if blocking { win::INFINITE } else { 0 }) {
                WAIT_TIMEOUT => Ok(None),
                WAIT_OBJECT_0 => {
                    // Close the job before the supervisor joins pipe threads.
                    // A leftover helper may still hold a duplicate endpoint.
                    self.job.take();
                    if let Some(profile) = self.profile.as_mut() {
                        profile.retire()?;
                    }
                    let mut code = 0;
                    if win::GetExitCodeProcess(handle, &mut code) == 0 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(Some(ExitStatus::from_raw(code)))
                }
                _ => Err(io::Error::last_os_error()),
            }
        }
    }
    fn kill(&mut self) -> io::Result<()> {
        let Some(job) = &self.job else {
            return Ok(());
        };
        // SAFETY: this live job belongs only to this launch.
        if unsafe { jobs::TerminateJobObject(job.as_raw_handle(), 1) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        if self.profile.is_some() {
            let _ = self.kill();
            let _ = self.status(true);
        }
    }
}

pub(super) fn spawn(
    launch: &Launch<'_>,
    input: PipeReader,
    output: PipeWriter,
) -> io::Result<Child> {
    spawn_inner(launch, input, output, None)
}

pub(super) fn spawn_native(
    launch: &Launch<'_>,
    input: PipeReader,
    output: PipeWriter,
    profile: Profile,
) -> io::Result<Child> {
    spawn_inner(launch, input, output, Some(profile))
}

fn spawn_inner(
    launch: &Launch<'_>,
    input: PipeReader,
    output: PipeWriter,
    profile: Option<Profile>,
) -> io::Result<Child> {
    let wide = |path: &Path| -> io::Result<Vec<u16>> {
        let mut value: Vec<u16> = path.as_os_str().encode_wide().collect();
        if value.contains(&0) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        value.push(0);
        Ok(value)
    };
    let path = wide(launch.program)?;
    let directory = launch.profile.map(wide).transpose()?;
    // No shell. All arguments are fixed switches or paths to known leaves,
    // never free-form strings requiring quote/backslash escaping.
    let mut command = Vec::new();
    for arg in
        std::iter::once(launch.program.as_os_str()).chain(launch.args.iter().map(|s| s.as_os_str()))
    {
        if !command.is_empty() {
            command.push(b' ' as u16);
        }
        command.push(b'"' as u16);
        for unit in arg.encode_wide() {
            if unit == 0 || unit == b'"' as u16 {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            command.push(unit);
        }
        if command.last() == Some(&(b'\\' as u16)) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        command.push(b'"' as u16);
    }
    command.push(0);
    // Fixed ASCII keys, ordered case-insensitively. Even an empty block
    // requires two terminating NULs.
    let mut env = Vec::new();
    for (key, value) in &launch.env {
        env.extend(key.encode_utf16());
        env.push(b'=' as u16);
        env.extend(value.encode_wide());
        env.push(0);
    }
    if env.is_empty() {
        env.push(0);
    }
    env.push(0);
    let error = OpenOptions::new().write(true).open(r"\\.\NUL")?;
    let handles = [
        input.as_raw_handle(),
        output.as_raw_handle(),
        error.as_raw_handle(),
    ];
    let job = worker_job(profile.is_some())?;
    let capabilities = profile.as_ref().map(Profile::capabilities);
    let lpac = PROCESS_CREATION_ALL_APPLICATION_PACKAGES_OPT_OUT;
    let child_policy = PROCESS_CREATION_CHILD_PROCESS_RESTRICTED;
    let attributes = if profile.is_some() { 5 } else { 2 };
    let job_list = [job.as_raw_handle()];
    let mut info = win::PROCESS_INFORMATION::default();
    let mut bytes = 0;
    // SAFETY: the sizing call sets bytes. The initialized attribute list,
    // handle and job arrays, job, child endpoints and UTF-16 buffers remain
    // live through CreateProcessW. Only child endpoints become inheritable.
    unsafe {
        win::InitializeProcThreadAttributeList(null_mut(), attributes, 0, &mut bytes);
        if bytes == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut buffer = vec![0u128; bytes.div_ceil(size_of::<u128>())];
        let list = buffer.as_mut_ptr().cast();
        if win::InitializeProcThreadAttributeList(list, attributes, 0, &mut bytes) == 0 {
            return Err(io::Error::last_os_error());
        }
        let startup = win::STARTUPINFOEXW {
            StartupInfo: win::STARTUPINFOW {
                cb: size_of::<win::STARTUPINFOEXW>() as u32,
                dwFlags: win::STARTF_USESTDHANDLES,
                hStdInput: handles[0],
                hStdOutput: handles[1],
                hStdError: handles[2],
                ..Default::default()
            },
            lpAttributeList: list,
        };
        let native_attributes = capabilities.as_ref().is_none_or(|capabilities| {
            win::UpdateProcThreadAttribute(
                list,
                0,
                win::PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES as usize,
                std::ptr::from_ref(capabilities).cast(),
                size_of_val(capabilities),
                null_mut(),
                null(),
            ) != 0
                && win::UpdateProcThreadAttribute(
                    list,
                    0,
                    win::PROC_THREAD_ATTRIBUTE_ALL_APPLICATION_PACKAGES_POLICY as usize,
                    (&raw const lpac).cast(),
                    size_of_val(&lpac),
                    null_mut(),
                    null(),
                ) != 0
                && win::UpdateProcThreadAttribute(
                    list,
                    0,
                    win::PROC_THREAD_ATTRIBUTE_CHILD_PROCESS_POLICY as usize,
                    (&raw const child_policy).cast(),
                    size_of_val(&child_policy),
                    null_mut(),
                    null(),
                ) != 0
        });
        let created = native_attributes
            && handles
                .iter()
                .all(|&h| SetHandleInformation(h, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) != 0)
            && win::UpdateProcThreadAttribute(
                list,
                0,
                win::PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                handles.as_ptr().cast(),
                size_of_val(&handles),
                null_mut(),
                null(),
            ) != 0
            && win::UpdateProcThreadAttribute(
                list,
                0,
                win::PROC_THREAD_ATTRIBUTE_JOB_LIST as usize,
                job_list.as_ptr().cast(),
                size_of_val(&job_list),
                null_mut(),
                null(),
            ) != 0
            && win::CreateProcessW(
                path.as_ptr(),
                command.as_mut_ptr(),
                null(),
                null(),
                1,
                win::CREATE_NO_WINDOW
                    | win::CREATE_UNICODE_ENVIRONMENT
                    | win::EXTENDED_STARTUPINFO_PRESENT,
                env.as_ptr().cast(),
                directory.as_ref().map_or(null(), |s| s.as_ptr()),
                &startup.StartupInfo,
                &mut info,
            ) != 0;
        let err = (!created).then(io::Error::last_os_error);
        win::DeleteProcThreadAttributeList(list);
        if let Some(err) = err {
            return Err(err);
        }
        // Both handles are freshly returned on success. No thread control is needed.
        drop(OwnedHandle::from_raw_handle(info.hThread));
        Ok(Child {
            process: OwnedHandle::from_raw_handle(info.hProcess),
            job: Some(job),
            profile,
        })
    }
}

#[cfg(test)]
impl Child {
    pub(super) fn observe_helper(&self, pid: u32) -> impl FnOnce() + use<> {
        // SAFETY: acquire only wait/query access and verify membership in
        // this exact job before checking termination. Never signal by PID.
        unsafe {
            let raw = win::OpenProcess(
                win::PROCESS_SYNCHRONIZE | win::PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                pid,
            );
            assert!(!raw.is_null());
            let helper = OwnedHandle::from_raw_handle(raw);
            let mut attached = 0;
            assert_ne!(
                jobs::IsProcessInJob(
                    helper.as_raw_handle(),
                    self.job.as_ref().unwrap().as_raw_handle(),
                    &mut attached
                ),
                0
            );
            assert_ne!(attached, 0);
            assert_eq!(
                win::WaitForSingleObject(helper.as_raw_handle(), 0),
                WAIT_TIMEOUT
            );
            move || {
                assert_eq!(
                    win::WaitForSingleObject(helper.as_raw_handle(), 5000),
                    WAIT_OBJECT_0
                );
            }
        }
    }
}
