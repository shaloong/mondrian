//! One interpreter process per job. Call on a background thread with a trusted
//! absolute worker path. The caller owns authorization and validates the reply.
use std::{
    io::{self, Read, Write},
    path::Path,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

pub const MAX_VALUES: usize = 64;
pub const MAX_MODULE: usize = 16 * 1024;
pub const WORKER_NAME: &str = "mondrian-extension-worker";
pub const MAGIC: &[u8; 4] = b"MXW1";
pub const PROTOCOL_VERSION: u32 = (MAGIC[3] - b'0') as u32;

#[derive(Debug)]
pub enum Failure {
    InvalidInput,
    Cancelled,
    Deadline,
    Rejected,
    /// Abnormal termination rather than a normal rejection by the interpreter.
    Exited,
    BadReply,
    Io(io::Error),
}
impl From<io::Error> for Failure {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// The guest sees a component index within a row and a scalar. No IDs, paths,
/// host imports or IPC handles are made available to the guest.
pub fn evaluate(
    worker: &Path,
    module: &[u8],
    width: u8,
    values: &[f32],
    cancel: &AtomicBool,
) -> Result<Vec<f32>, Failure> {
    if !worker.is_absolute()
        || !module.starts_with(b"\0asm")
        || module.len() > MAX_MODULE
        || width == 0
        || values.is_empty()
        || values.len() > MAX_VALUES
        || !values.len().is_multiple_of(width as usize)
        || !values.iter().all(|n| n.is_finite())
    {
        return Err(Failure::InvalidInput);
    }
    if cancel.load(Ordering::Acquire) {
        return Err(Failure::Cancelled);
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut command = Command::new(worker);
    command
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    let mut child = command.spawn()?;
    let mut input = child.stdin.take().expect("piped stdin");
    // A worker stuck before reading stdin must still be killable. The response
    // fits in a pipe. Only this trusted worker can write it, never guest code.
    thread::scope(|scope| {
        let send = thread::Builder::new().name("extension-input".into()).spawn_scoped(
            scope,
            move || -> io::Result<()> {
                input.write_all(MAGIC)?;
                input.write_all(&[width, values.len() as u8])?;
                for n in values {
                    input.write_all(&n.to_le_bytes())?;
                }
                input.write_all(module)
            },
        );
        let wait = || -> Result<(), Failure> {
            loop {
                if cancel.load(Ordering::Acquire) {
                    return Err(Failure::Cancelled);
                }
                if Instant::now() >= deadline {
                    return Err(Failure::Deadline);
                }
                if let Some(status) = child.try_wait()? {
                    return if status.success() {
                        Ok(())
                    } else if status.code() == Some(1) {
                        Err(Failure::Rejected)
                    } else {
                        Err(Failure::Exited)
                    };
                }
                thread::sleep(Duration::from_millis(2));
            }
        };
        let result = send.map_err(Failure::Io).and_then(|writer| {
            let mut wait = wait;
            wait()?;
            writer.join().map_err(|_| Failure::BadReply)??;
            Ok(())
        });
        if result.is_err() {
            let _ = child.kill();
            let _ = child.wait();
        }
        result
    })?;
    let mut reply = Vec::new();
    child
        .stdout
        .take()
        .expect("piped stdout")
        .take((values.len() * 4 + 1) as u64)
        .read_to_end(&mut reply)?;
    if reply.len() != values.len() * 4 {
        return Err(Failure::BadReply);
    }
    reply
        .chunks_exact(4)
        .map(|chunk| {
            let value = f32::from_le_bytes(chunk.try_into().unwrap());
            value.is_finite().then_some(value).ok_or(Failure::BadReply)
        })
        .collect()
}
