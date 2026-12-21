//! Stable std does not expose a spawn-time handle allowlist. Create only
//! the trusted worker, with a fixed argv and an empty Unicode environment.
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
    System::Threading as win,
};

pub(super) struct Child(OwnedHandle);

impl Process for Child {
    fn status(&mut self, blocking: bool) -> io::Result<Option<ExitStatus>> {
        let handle = self.0.as_raw_handle();
        // SAFETY: the live process handle is owned by self, with wait and query rights.
        unsafe {
            match win::WaitForSingleObject(handle, if blocking { win::INFINITE } else { 0 }) {
                WAIT_TIMEOUT => Ok(None),
                WAIT_OBJECT_0 => {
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
        // SAFETY: the process handle cannot refer to a recycled PID.
        if unsafe { win::TerminateProcess(self.0.as_raw_handle(), 1) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

pub(super) fn spawn(
    worker: &Path,
    mode: Option<&str>,
    input: PipeReader,
    output: PipeWriter,
) -> io::Result<Child> {
    let mut path: Vec<u16> = worker.as_os_str().encode_wide().collect();
    if path.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    path.push(0);
    // lpApplicationName is explicit. No path or user input is parsed as argv.
    let mut command: Vec<u16> = crate::WORKER_NAME.encode_utf16().collect();
    if let Some(arg) = mode {
        command.push(b' ' as u16);
        command.extend(arg.encode_utf16());
    }
    command.push(0);
    let env = [0u16; 2];
    let error = OpenOptions::new().write(true).open(r"\\.\NUL")?;
    let handles = [
        input.as_raw_handle(),
        output.as_raw_handle(),
        error.as_raw_handle(),
    ];
    let mut info = win::PROCESS_INFORMATION::default();
    let mut bytes = 0;
    // SAFETY: the sizing call sets bytes. The initialized attribute list,
    // handle array, three owned child endpoints and UTF-16 buffers remain
    // live through CreateProcessW. Only child endpoints become inheritable.
    unsafe {
        win::InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut bytes);
        if bytes == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut buffer = vec![0u128; bytes.div_ceil(size_of::<u128>())];
        let list = buffer.as_mut_ptr().cast();
        if win::InitializeProcThreadAttributeList(list, 1, 0, &mut bytes) == 0 {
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
                null(),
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
        Ok(Child(OwnedHandle::from_raw_handle(info.hProcess)))
    }
}
