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

pub mod batch;

pub const MAX_VALUES: usize = 64;
pub const MAX_MODULE: usize = 16 * 1024;
pub const WORKER_NAME: &str = "mondrian-extension-worker";
pub const MAGIC: &[u8; 4] = b"MXW2";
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

/// The header carries shape only. A guest cannot name a project, object or grant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    Scalar { width: u8 },
    BatchV1 { reads: u8, writes: u8 },
}

impl Layout {
    fn width(self) -> usize {
        match self {
            Self::Scalar { width } => width as usize,
            Self::BatchV1 { .. } => batch::WIDTH,
        }
    }

    pub fn count(self, rows: u8) -> Option<usize> {
        let count = self.width() * usize::from(rows);
        match self {
            Self::Scalar { .. } => (1..=MAX_VALUES).contains(&count).then_some(count),
            Self::BatchV1 { reads, writes } => ((1..=batch::MAX_ROWS).contains(&usize::from(rows))
                && reads != 0
                && writes != 0
                && (reads | writes) & !batch::ALL == 0)
                .then_some(count),
        }
    }

    fn header(self, rows: u8) -> [u8; 4] {
        match self {
            Self::Scalar { width } => [0, rows, width, 0],
            Self::BatchV1 { reads, writes } => [1, rows, reads, writes],
        }
    }

    pub fn parse([mode, rows, a, b]: [u8; 4]) -> Option<(Self, u8)> {
        let layout = match (mode, b) {
            (0, 0) => Self::Scalar { width: a },
            (1, _) => Self::BatchV1 { reads: a, writes: b },
            _ => return None,
        };
        layout.count(rows)?;
        Some((layout, rows))
    }

    fn valid(self, values: &[f32], output: bool) -> bool {
        let Self::BatchV1 { reads, writes } = self else {
            return values.iter().all(|n| n.is_finite());
        };
        let mask = if output { writes } else { reads };
        values
            .as_chunks::<{ batch::WIDTH }>()
            .0
            .iter()
            .all(|row| batch::Clip::checked(*row, mask).is_some())
    }
}

pub fn evaluate(
    worker: &Path,
    module: &[u8],
    width: u8,
    values: &[f32],
    cancel: &AtomicBool,
) -> Result<Vec<f32>, Failure> {
    run(worker, module, Layout::Scalar { width }, values, cancel)
}

pub fn run(
    worker: &Path,
    module: &[u8],
    layout: Layout,
    values: &[f32],
    cancel: &AtomicBool,
) -> Result<Vec<f32>, Failure> {
    let rows = values
        .len()
        .checked_div(layout.width())
        .and_then(|n| u8::try_from(n).ok())
        .ok_or(Failure::InvalidInput)?;
    if !worker.is_absolute()
        || !module.starts_with(b"\0asm")
        || module.len() > MAX_MODULE
        || layout.count(rows) != Some(values.len())
        || !layout.valid(values, false)
    {
        return Err(Failure::InvalidInput);
    }
    let mut frame = Vec::with_capacity(8 + values.len() * 4 + module.len());
    frame.extend_from_slice(MAGIC);
    frame.extend(layout.header(rows));
    for n in values {
        frame.extend(n.to_le_bytes());
    }
    frame.extend_from_slice(module);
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
        let send = thread::Builder::new()
            .name("extension-input".into())
            .spawn_scoped(scope, move || -> io::Result<()> { input.write_all(&frame) });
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
    let values = reply
        .chunks_exact(4)
        .map(|chunk| f32::from_le_bytes(chunk.try_into().unwrap()))
        .collect::<Vec<_>>();
    layout.valid(&values, true).then_some(values).ok_or(Failure::BadReply)
}
