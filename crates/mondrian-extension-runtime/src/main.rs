//! Binary-only transforms. The interpreter exists only in this
//! disposable process. Guest code only sees checked selection data.
//! Windows uses inherited pipes; a low-privilege AppContainer cannot
//! initialize a console as part of the executable loader.

#![cfg_attr(windows, windows_subsystem = "windows")]

mod confinement;
mod heap;
mod javascript;
#[cfg(target_os = "linux")]
mod seccomp;

use mondrian_extension_runtime::{batch, Layout, MAGIC, MAX_MODULE};
use std::io::{Read, Write};
use wasmi::{errors::LimiterError, Config, Engine, Linker, Module, ResourceLimiter, Store};

// Rust linkers can emit a function table even for a scalar export. Restrict
// both its declared capacity and actual growth. No reference can be imported.
struct GuestLimits;
impl ResourceLimiter for GuestLimits {
    fn memory_growing(
        &mut self,
        _: usize,
        desired: usize,
        _: Option<usize>,
    ) -> Result<bool, LimiterError> {
        Ok(desired <= 65536)
    }
    fn table_growing(
        &mut self,
        _: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> Result<bool, LimiterError> {
        Ok(maximum.is_some_and(|max| desired <= max && max <= 256))
    }
    fn instances(&self) -> usize {
        1
    }
    fn memories(&self) -> usize {
        1
    }
    fn tables(&self) -> usize {
        1
    }
}

enum Work {
    Wasm(Job),
    Script(Batch),
}

enum Job {
    Scalar(Option<(u8, Vec<u8>)>),
    BatchV1 { timed: bool, frame: Option<Batch> },
}

struct Batch {
    rows: u8,
    reads: u8,
    writes: u8,
    values: Vec<u8>,
}

fn read_frame(input: &mut impl Read) -> Result<Work, Box<dyn std::error::Error>> {
    let mut header = [0u8; 8];
    input.read_exact(&mut header)?;
    if &header[..4] != MAGIC {
        return Err("wrong protocol".into());
    }
    let javascript = header[4] == mondrian_extension_runtime::script::MODE;
    if javascript {
        header[4] = 1; // the same checked batch shape
    }
    let (layout, rows) = Layout::parse(header[4..].try_into()?).ok_or("invalid shape")?;
    let mut values = vec![0u8; layout.count(rows).ok_or("invalid frame")? * 4];
    input.read_exact(&mut values)?;
    Ok(match layout {
        Layout::Scalar { width } => {
            if !values
                .as_chunks::<4>()
                .0
                .iter()
                .all(|&bytes| f32::from_le_bytes(bytes).is_finite())
            {
                return Err("invalid scalar input".into());
            }
            Work::Wasm(Job::Scalar(Some((width, values))))
        }
        Layout::BatchV1 { reads, writes } => {
            // Validate the bytes received at the worker boundary as well as the
            // typed host request. No undeclared lane, including -0, reaches a guest.
            const VISUAL_BYTES: usize = batch::WIDTH * 4;
            for row in values.as_chunks::<VISUAL_BYTES>().0 {
                let lanes = row.as_chunks::<4>().0;
                let values = core::array::from_fn(|i| f32::from_le_bytes(lanes[i]));
                batch::Clip::checked(values, reads & batch::ALL).ok_or("invalid visual row")?;
            }
            let mask = layout.time_mask();
            if mask != 0 {
                let start = values.len();
                const BYTES: usize = batch::TIME_WORDS * 8;
                values.resize(start + usize::from(rows) * BYTES, 0);
                input.read_exact(&mut values[start..])?;
                for row in values[start..].as_chunks::<BYTES>().0 {
                    let words = row.as_chunks::<8>().0;
                    let words = core::array::from_fn(|i| i64::from_le_bytes(words[i]));
                    batch::Timing::checked(words, mask).ok_or("invalid timing")?;
                }
            }
            let frame = Batch { rows, reads, writes, values };
            if javascript {
                Work::Script(frame)
            } else {
                Work::Wasm(Job::BatchV1 { timed: mask != 0, frame: Some(frame) })
            }
        }
    })
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    use mondrian_extension_runtime::{PROTOCOL_VERSION, WORKER_NAME};
    let mut args = std::env::args_os().skip(1);
    let mode = args.next();
    if mode.as_deref() == Some(std::ffi::OsStr::new("--verify-runtime")) {
        if args.next().as_deref() != Some(std::ffi::OsStr::new("--worker")) || args.next().is_some()
        {
            return Err("invalid worker arguments".into());
        }
        write!(std::io::stdout().lock(), "{WORKER_NAME}/{PROTOCOL_VERSION}")?;
        return Ok(());
    }
    // main has already installed the process limits. Flush before the
    // caller can send any module or selection data.
    {
        let mut output = std::io::stdout().lock();
        output.write_all(MAGIC)?;
        output.flush()?;
    }
    let mut input = std::io::stdin().lock();
    let work = match mode {
        None if args.next().is_none() => read_frame(&mut input)?,
        Some(mode) if mode == "--check-module" && args.next().is_none() => {
            Work::Wasm(Job::Scalar(None))
        }
        Some(mode) if mode == "--check-batch-v1" && args.next().is_none() => {
            Work::Wasm(Job::BatchV1 { timed: false, frame: None })
        }
        Some(mode) if mode == "--check-timed-batch-v1" && args.next().is_none() => {
            Work::Wasm(Job::BatchV1 { timed: true, frame: None })
        }
        _ => return Err("invalid worker arguments".into()),
    };
    let limit = match &work {
        Work::Wasm(_) => MAX_MODULE,
        Work::Script(_) => mondrian_extension_runtime::script::MAX_SOURCE,
    };
    let mut code = Vec::new();
    input.take(limit as u64 + 1).read_to_end(&mut code)?;
    if code.len() > limit {
        return Err("oversize".into());
    }
    match work {
        Work::Wasm(job) => interpret(job, &code),
        Work::Script(frame) => javascript::run(frame, std::str::from_utf8(&code)?),
    }
}

fn interpret(job: Job, code: &[u8]) -> Result<(), Box<dyn std::error::Error>> {
    let mut config = Config::default();
    config
        .enforced_limits(wasmi::EnforcedLimits::strict())
        .consume_fuel(true)
        .allow_start_fn(false)
        .set_max_recursion_depth(64);
    let engine = Engine::new(&config);
    let module = Module::new(&engine, code)?;
    if module.imports().next().is_some() {
        return Err("imports are forbidden".into());
    }
    let mut store = Store::new(&engine, GuestLimits);
    store.limiter(|limits| limits);
    store.set_fuel(100_000)?;
    let instance = Linker::new(&engine).instantiate_and_start(&mut store, &module)?;
    // Admission checks type the exports but never invoke guest code.
    match job {
        Job::Scalar(frame) => {
            let transform = instance.get_typed_func::<(i32, f32), f32>(&store, "transform")?;
            let Some((width, mut values)) = frame else {
                return Ok(());
            };
            for (i, bytes) in values.chunks_exact_mut(4).enumerate() {
                let n = f32::from_le_bytes((&*bytes).try_into()?);
                let out = transform.call(&mut store, ((i % width as usize) as i32, n))?;
                if !out.is_finite() {
                    return Err("invalid output".into());
                }
                bytes.copy_from_slice(&out.to_le_bytes());
            }
            std::io::stdout().lock().write_all(&values)?;
        }
        Job::BatchV1 { timed, frame } => {
            let memory = instance.get_memory(&store, "memory").ok_or("missing guest memory")?;
            let name = if timed {
                "timed_buffer_v1"
            } else {
                "buffer_v1"
            };
            let buffer = instance.get_typed_func::<(), i32>(&store, name)?;
            let propose = instance.get_typed_func::<(i32, i32, i32), i32>(&store, "propose_v1")?;
            let Some(Batch { rows, reads, writes, mut values }) = frame else {
                return Ok(());
            };
            // Guest offsets are untrusted. Wasmi checks both transfers against
            // the current memory. Never retain a borrowed slice across guest code.
            let offset = usize::try_from(buffer.call(&mut store, ())?)?;
            memory.write(&mut store, offset, &values)?;
            if propose.call(&mut store, (rows.into(), reads.into(), writes.into()))? != 0 {
                return Err("batch rejected".into());
            }
            // Time is not a proposal field. Read back only the transform prefix.
            values.truncate(usize::from(rows) * batch::WIDTH * 4);
            memory.read(&store, offset, &mut values)?;
            std::io::stdout().lock().write_all(&values)?;
        }
    }
    Ok(())
}

fn main() -> std::process::ExitCode {
    #[cfg(target_os = "macos")]
    {
        let mut args = std::env::args_os().skip(1);
        if args.next().is_some_and(|flag| flag == "--native-guard") {
            let image = args.next();
            let bundled = match args.next() {
                None => Some(false),
                Some(flag) if flag == "--bundle" => Some(true),
                _ => None,
            };
            if let (Some(image), Some(bundled)) = (image, bundled)
                && args.next().is_none()
                && let Ok(code) = mondrian_extension_runtime::run_native_guard(
                    std::path::Path::new(&image),
                    bundled,
                )
            {
                return std::process::ExitCode::from(code);
            }
            return std::process::ExitCode::from(mondrian_extension_runtime::EXIT_UNAVAILABLE);
        }
    }
    // No module bytes, including admission probes, before process hardening.
    // Failure here is a broken runtime, never a guest rejection.
    if confinement::enter().is_err() {
        return std::process::ExitCode::from(mondrian_extension_runtime::EXIT_UNAVAILABLE);
    }
    if run().is_ok() {
        std::process::ExitCode::SUCCESS
    } else {
        std::process::ExitCode::from(mondrian_extension_runtime::EXIT_REJECTED)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_rejects_hidden_visual_data_before_running_any_guest() {
        let read = |hidden: f32, declared: f32| {
            let mut frame = MAGIC.to_vec();
            frame.extend([1, 1, batch::SCALE, batch::OPACITY]);
            for value in [hidden, 0., declared, 1., 0., 0., 0., 0.] {
                frame.extend(value.to_le_bytes());
            }
            read_frame(&mut frame.as_slice())
        };
        assert!(read(0., 1.).is_ok());
        for hidden in [-0., 1., f32::NAN] {
            assert!(read(hidden, 1.).is_err());
        }
        assert!(read(0., f32::INFINITY).is_err());
    }
}
