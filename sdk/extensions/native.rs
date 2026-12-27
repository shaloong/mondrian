//! Rust native batch-transform SDK. Build an executable with rustc using a
//! reviewed callback source (MONDRIAN_NATIVE_SOURCE). stdout belongs to IPC.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[path = "../../crates/mondrian-extension-runtime/src/batch.rs"]
mod wire;
use std::{
    io::{self, Read, Write},
    process::ExitCode,
};
pub use wire::{Clip, Time, Timing};
use wire::{ALL, MAX_ROWS, TIMES, TIME_WORDS, WIDTH};

mod guest {
    include!(env!("MONDRIAN_NATIVE_SOURCE"));
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn run(input: &mut impl Read, output: &mut impl Write) -> io::Result<()> {
    output.write_all(b"MXP1\x0fbatch-transform")?;
    output.flush()?;
    let mut header = [0; 12];
    input.read_exact(&mut header)?;
    let [rows, reads, writes, kind] = header[4..8].try_into().unwrap();
    let count = usize::from(rows);
    let length = u32::from_le_bytes(header[8..].try_into().unwrap()) as usize;
    if &header[..4] != b"MXB1"
        || kind != 0
        || !(1..=MAX_ROWS).contains(&count)
        || reads == 0
        || writes == 0
        || writes & !ALL != 0
        || !(1..=64).contains(&length)
    {
        return Err(invalid());
    }
    let mut clips = vec![Clip::default(); count];
    let mut visual = [0; MAX_ROWS * WIDTH * 4];
    input.read_exact(&mut visual[..count * WIDTH * 4])?;
    for (clip, bytes) in clips.iter_mut().zip(visual.chunks_exact(WIDTH * 4)) {
        let row = std::array::from_fn(|i| {
            f32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap())
        });
        *clip = Clip::checked(row, reads & ALL).ok_or_else(invalid)?;
    }
    if reads & TIMES != 0 {
        let mut timing = [0; MAX_ROWS * TIME_WORDS * 8];
        input.read_exact(&mut timing[..count * TIME_WORDS * 8])?;
        for (clip, bytes) in clips.iter_mut().zip(timing.chunks_exact(TIME_WORDS * 8)) {
            let words = std::array::from_fn(|i| {
                i64::from_le_bytes(bytes[i * 8..i * 8 + 8].try_into().unwrap())
            });
            clip.timing = Timing::checked(words, reads & TIMES).ok_or_else(invalid)?;
        }
    }
    let mut entry = [0; 64];
    input.read_exact(&mut entry[..length])?;
    if input.read(&mut [0])? != 0
        || !entry[..length]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(invalid());
    }
    let entry = std::str::from_utf8(&entry[..length]).map_err(|_| invalid())?;
    let mut proposals = vec![Clip::default(); count];
    // The callback receives the exact declared fields, not a project handle.
    let accepted = guest::propose(entry, &clips, &mut proposals);
    if !accepted
        || proposals
            .iter()
            .any(|clip| clip.mask() != writes || Clip::checked(clip.pack(), writes).is_none())
    {
        output.write_all(
            br#"{"status":"rejected","diagnostic":"native entry rejected","output":""}"#,
        )?;
        return output.flush();
    }
    let mut reply = Vec::with_capacity(count * WIDTH * 16 + 64);
    reply.extend_from_slice(br#"{"status":"completed","values":["#);
    for (index, value) in proposals.iter().flat_map(Clip::pack).enumerate() {
        if index > 0 {
            reply.push(b',');
        }
        write!(reply, "{value}")?;
    }
    reply.extend_from_slice(br#"],"output":""}"#);
    output.write_all(&reply)?;
    output.flush()
}

fn main() -> ExitCode {
    let result = run(&mut io::stdin().lock(), &mut io::stdout().lock());
    if result.is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
