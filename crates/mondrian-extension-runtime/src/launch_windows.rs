//! Stable std does not expose a spawn-time handle allowlist. Create only
//! trusted workers with explicit argv, environment and standard streams.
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
use windows_sys::Win32::{
    Foundation::{SetHandleInformation, HANDLE_FLAG_INHERIT, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::{JobObjects as jobs, Threading as win},
};

pub(super) struct Child {
    process: OwnedHandle,
    job: Option<OwnedHandle>,
}

// Lifetime boundary only. The browser may create helpers before its first
// handshake, so assign at creation and keep the sole job handle in the host.
fn worker_job() -> io::Result<OwnedHandle> {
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

pub(super) fn spawn(
    launch: &Launch<'_>,
    input: PipeReader,
    output: PipeWriter,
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
    let job = worker_job()?;
    let job_list = [job.as_raw_handle()];
    let mut info = win::PROCESS_INFORMATION::default();
    let mut bytes = 0;
    // SAFETY: the sizing call sets bytes. The initialized attribute list,
    // handle and job arrays, job, child endpoints and UTF-16 buffers remain
    // live through CreateProcessW. Only child endpoints become inheritable.
    unsafe {
        win::InitializeProcThreadAttributeList(null_mut(), 2, 0, &mut bytes);
        if bytes == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut buffer = vec![0u128; bytes.div_ceil(size_of::<u128>())];
        let list = buffer.as_mut_ptr().cast();
        if win::InitializeProcThreadAttributeList(list, 2, 0, &mut bytes) == 0 {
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
        let created = handles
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
        })
    }
}

#[cfg(test)]
#[test]
fn worker_retires_descendants_on_cancel_drop_and_leader_exit() {
    use std::io::{BufRead, Read, Write};
    use std::process::{Command, Stdio};
    use std::time::Duration;

    const ROLE: &str = "MONDRIAN_TEST_JOB_ROLE";
    let executable = std::env::current_exe().unwrap();
    let name = std::thread::current().name().unwrap().to_owned();
    let args = ["--exact", &name, "--nocapture"];
    match std::env::var(ROLE).as_deref() {
        Ok("helper") => {
            // Also expire on our own if the lifetime contract regresses.
            std::thread::sleep(Duration::from_secs(20));
            return;
        }
        Ok("leader") => {
            let helper = Command::new(&executable)
                .args(args)
                .env(ROLE, "helper")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            writeln!(std::io::stdout().lock(), "\nhelper={}", helper.id()).unwrap();
            // Deliberately outlive the Windows parent. Closing this copy of
            // the process handle does not stop the helper.
            drop(helper);
            std::io::stdout().flush().unwrap();
            let _ = std::io::stdin().read(&mut [0]);
            return;
        }
        _ => {}
    }
    for mode in ["cancel", "drop", "exit"] {
        let Worker { mut process, input, output } = Launch {
            program: &executable,
            args: args.map(OsString::from).into(),
            profile: None,
            env: vec![(ROLE, "leader".into())],
        }
        .start()
        .unwrap();
        // Keep stdout open for the test harness's final result on normal exit.
        let mut reader = io::BufReader::new(output);
        let pid = reader
            .by_ref()
            .lines()
            .find_map(|line| line.unwrap().strip_prefix("helper=")?.parse::<u32>().ok())
            .unwrap();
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
                    process.job.as_ref().unwrap().as_raw_handle(),
                    &mut attached
                ),
                0
            );
            assert_ne!(attached, 0);
            assert_eq!(
                win::WaitForSingleObject(helper.as_raw_handle(), 0),
                WAIT_TIMEOUT
            );
            match mode {
                "cancel" => {
                    process.kill().unwrap();
                    assert!(!process.status(true).unwrap().unwrap().success());
                }
                "drop" => drop(process),
                _ => {
                    drop(input);
                    assert!(process.status(true).unwrap().unwrap().success());
                }
            }
            assert_eq!(
                win::WaitForSingleObject(helper.as_raw_handle(), 5000),
                WAIT_OBJECT_0
            );
        }
    }
}
