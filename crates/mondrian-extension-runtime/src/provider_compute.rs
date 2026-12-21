//! Public protocol 1 for an isolated batch-transform provider or a native
//! extension Worker. Runtime-specific code is opaque; only declared numeric
//! fields and exact sequence times are transported, with no project handles.
use super::script::{self, Reply};
use super::{
    batch, exchange_bounded, validate_batch_input, Failure, Greeting, Layout, Process, Worker,
    STARTUP_TIMEOUT,
};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};

pub const SERVICE: &str = "batch-transform";
const MAGIC: &[u8; 4] = b"MXB1";

pub enum Program<'a> {
    /// A local entry point name selected by the signed native guest package.
    NativeEntry(&'a str),
    /// UTF-8 source evaluated by the explicitly selected script provider.
    Script(&'a str),
}

pub fn valid_entry(entry: &str) -> bool {
    !entry.is_empty()
        && entry.len() <= 64
        && entry.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn request(
    program: Program<'_>,
    layout: Layout,
    values: &[f32],
    timing: &[batch::Timing],
) -> Result<Vec<u8>, Failure> {
    let Layout::BatchV1 { reads, writes } = layout else {
        return Err(Failure::InvalidInput);
    };
    let rows = validate_batch_input(layout, values, timing)?;
    let (kind, code) = match program {
        Program::NativeEntry(entry) if valid_entry(entry) => (0, entry.as_bytes()),
        Program::Script(source) if script::valid_source(source) => (1, source.as_bytes()),
        _ => return Err(Failure::InvalidInput),
    };
    let mut frame = Vec::with_capacity(
        12 + values.len() * 4 + timing.len() * batch::TIME_WORDS * 8 + code.len(),
    );
    frame.extend_from_slice(MAGIC);
    frame.extend([rows, reads, writes, kind]);
    frame.extend((code.len() as u32).to_le_bytes());
    for value in values {
        frame.extend(value.to_le_bytes());
    }
    for row in timing {
        for word in row.pack() {
            frame.extend(word.to_le_bytes());
        }
    }
    frame.extend_from_slice(code);
    Ok(frame)
}

/// Execute one guest-authorized operation. The launch callback owns the
/// verified private image and OS confinement. The provider must greet with
/// MXP1 and the service identity; its reply is bounded and checked before
/// the caller can construct a host transaction. Revocation can retire the
/// existing process without depending on a new workbench input event.
pub fn run<P: Process>(
    launch: impl FnOnce() -> std::io::Result<Worker<P>>,
    program: Program<'_>,
    layout: Layout,
    values: &[f32],
    timing: &[batch::Timing],
    cancel: &AtomicBool,
    authorize: impl Fn() -> bool + Sync,
) -> Result<Reply, Failure> {
    if cancel.load(Ordering::Acquire) || !authorize() {
        return Err(Failure::Cancelled);
    }
    let frame = request(program, layout, values, timing)?;
    let deadline = Instant::now() + STARTUP_TIMEOUT;
    let reply = exchange_bounded(
        launch()?,
        frame,
        script::MAX_REPLY,
        cancel,
        deadline,
        Greeting::Provider(SERVICE),
        &authorize,
    )?;
    if !authorize() {
        return Err(Failure::Cancelled);
    }
    script::validate_reply(&reply, layout, values.len())
}
