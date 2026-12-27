//! Optional signed batch-transform provider. Only the host's native container
//! launches this executable for product requests. No module or OS service
//! is exposed to scripts.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[path = "../../../../crates/mondrian-extension-runtime/src/javascript.rs"]
mod javascript;
mod typescript;

use mondrian_extension_runtime::{batch_frame::Batch, script};
use std::io::{self, Read, Write};

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut output = io::stdout().lock();
    output.write_all(b"MXP1\x0fbatch-transform")?;
    output.flush()?;
    let mut input = io::stdin().lock();
    let mut header = [0u8; 12];
    input.read_exact(&mut header)?;
    let [rows, reads, writes, kind] = header[4..8].try_into()?;
    let length = u32::from_le_bytes(header[8..].try_into()?) as usize;
    if &header[..4] != b"MXB1" || kind != 1 || !(1..=script::MAX_SOURCE).contains(&length) {
        return Err("invalid TypeScript request".into());
    }
    let frame = Batch::read(&mut input, rows, reads, writes)?;
    let mut source = vec![0; length];
    input.read_exact(&mut source)?;
    if input.read(&mut [0])? != 0 {
        return Err("trailing data".into());
    }
    let source = std::str::from_utf8(&source)?;
    if !script::valid_source(source) {
        return Err("invalid TypeScript source".into());
    }
    let reply = typescript::run(frame, source)?;
    serde_json::to_writer(&mut output, &reply)?;
    output.flush()?;
    Ok(())
}

fn main() -> std::process::ExitCode {
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::ExitCode::FAILURE
    } else {
        std::process::ExitCode::SUCCESS
    }
}
