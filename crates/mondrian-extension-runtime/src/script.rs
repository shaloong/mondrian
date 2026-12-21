//! A language adapter to the existing selection batch. Only the worker owns
//! the interpreter. The caller supplies the already-authorized isolated process.
use super::{
    batch, encode_frame, exchange_bounded, Failure, Greeting, Layout, Process, Worker,
    STARTUP_TIMEOUT,
};
use serde::{Deserialize, Serialize};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};

pub const MAX_SOURCE: usize = 64 * 1024;
pub const MAX_TEXT: usize = 4 * 1024;
pub const MODE: u8 = 2;
// JSON escapes can expand arbitrary text, and batch values have a fixed maximum.
pub(super) const MAX_REPLY: usize = 6 * (2 * MAX_TEXT) + 16 * batch::MAX_ROWS * batch::WIDTH + 512;

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum Reply {
    Completed { values: Vec<f32>, output: String },
    Rejected { diagnostic: String, output: String },
}

pub fn valid_source(source: &str) -> bool {
    source.len() <= MAX_SOURCE && !source.trim().is_empty() && !source.contains('\0')
}

/// Run a synchronous script in the same bounded selection envelope used by
/// the numeric Wasm adapter. No project identity crosses the worker boundary.
/// The launch callback must enforce the platform's native instance policy.
pub fn run<P: Process>(
    launch: impl FnOnce() -> std::io::Result<Worker<P>>,
    source: &str,
    layout: Layout,
    values: &[f32],
    timing: &[batch::Timing],
    cancel: &AtomicBool,
) -> Result<Reply, Failure> {
    if !valid_source(source) {
        return Err(Failure::InvalidInput);
    }
    let frame = encode_frame(layout, values, timing, source.as_bytes(), true)?;
    if cancel.load(Ordering::Acquire) {
        return Err(Failure::Cancelled);
    }
    let deadline = Instant::now() + STARTUP_TIMEOUT;
    let reply = exchange_bounded(
        launch()?,
        frame,
        MAX_REPLY,
        cancel,
        deadline,
        Greeting::Interpreter,
        || true,
    )?;
    validate_reply(&reply, layout, values.len())
}

pub(super) fn validate_reply(
    reply: &[u8],
    layout: Layout,
    expected_values: usize,
) -> Result<Reply, Failure> {
    let reply: Reply = serde_json::from_slice(reply).map_err(|_| Failure::BadReply)?;
    let valid = match &reply {
        Reply::Completed { values: result, output } => {
            result.len() == expected_values
                && layout.valid(result, true)
                && output.len() <= MAX_TEXT
        }
        Reply::Rejected { diagnostic, output } => {
            !diagnostic.is_empty() && diagnostic.len() <= MAX_TEXT && output.len() <= MAX_TEXT
        }
    };
    valid.then_some(reply).ok_or(Failure::BadReply)
}

/// Retain a valid UTF-8 prefix. The worker uses this both for captured output
/// and errors, including diagnostics produced by hostile source.
pub fn append_text(target: &mut String, text: &str) {
    let end = text.floor_char_boundary(MAX_TEXT.saturating_sub(target.len()).min(text.len()));
    target.push_str(&text[..end]);
}

#[cfg(test)]
#[test]
#[ignore = "requires the matching shipped worker path"]
fn javascript_uses_checked_batch_and_returns_bounded_diagnostics() {
    use batch::{Clip, Time, Timing, OPACITY, SCALE, START};
    let worker = std::path::PathBuf::from(std::env::var_os("MONDRIAN_EXTENSION_WORKER").unwrap());
    let layout = Layout::BatchV1 { reads: SCALE | START, writes: OPACITY };
    let values = Clip { scale: Some([2., 3.]), ..Default::default() }.pack();
    let timing = [Timing {
        timeline_start: Time::new(9_007_199_254_740_993, 24),
        ..Default::default()
    }];
    let stop = AtomicBool::new(false);
    let run = |source: &str| {
        run(
            || super::launch(&worker, None),
            source,
            layout,
            &values,
            &timing,
            &stop,
        )
    };
    let source = r#"
    function transform(clips) {
        if (typeof require !== 'undefined' || typeof fetch !== 'undefined' ||
            typeof std !== 'undefined' || typeof os !== 'undefined' ||
            'opacity' in clips[0] ||
            clips[0].timeline_start.numerator !== '9007199254740993') {
            throw new Error('undeclared data or host API');
        }
        console.log('script',clips.length);
        return clips.map(clip=>({opacity:clip.scale[0]/4}));
    }
    "#;
    match run(source).unwrap() {
        Reply::Completed { values, output } => {
            assert_eq!(
                values,
                Clip { opacity: Some(0.5), ..Default::default() }.pack()
            );
            assert_eq!(output, "script 1\n");
        }
        other => panic!("unexpected reply {other:?}"),
    }
    for source in [
        "function transform(clips) { return []; }",
        "function transform(clips) { return [{opacity:0.5,position:[1,2]}]; }",
        "function transform(clips) { return [{opacity:NaN}]; }",
        "function transform(clips) { throw new Error('line marker'); }",
        "function transform(clips) { for (;;) {} }",
        "function transform(clips) { const x=new ArrayBuffer(64*1024*1024); return []; }",
        "function transform(clips) { Promise.resolve().then(()=>{});return [{opacity:0.5}]; }",
    ] {
        match run(source).unwrap() {
            Reply::Rejected { diagnostic, output } => {
                assert!(!diagnostic.is_empty());
                assert!(diagnostic.len() <= MAX_TEXT && output.len() <= MAX_TEXT);
                if source.contains("line marker") {
                    assert!(
                        diagnostic.contains("line marker") && diagnostic.contains("extension.js"),
                        "{diagnostic}"
                    );
                }
            }
            other => panic!("source was accepted {source}: {other:?}"),
        }
    }
    match run("function transform(clips) { print('x'.repeat(5000));return [{opacity:0.25}]; }")
        .unwrap()
    {
        Reply::Completed { output, .. } => assert_eq!(output.len(), MAX_TEXT),
        other => panic!("{other:?}"),
    }
    // The escaped JSON reply is larger than the platform pipe capacity.
    match run(
        r#"function transform(clips) { print('\x01'.repeat(4096));return [{opacity:0.25}]; }"#,
    )
    .unwrap()
    {
        Reply::Completed { output, .. } => assert_eq!(output.len(), MAX_TEXT),
        other => panic!("{other:?}"),
    }
    stop.store(true, Ordering::Release);
    assert!(matches!(run(source), Err(Failure::Cancelled)));
}
