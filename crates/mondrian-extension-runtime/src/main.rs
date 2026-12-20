//! Binary-only scalar transform ABI. The interpreter exists only in this
//! disposable process. Reject imports, start functions and tables.
use mondrian_extension_runtime::{MAGIC, MAX_MODULE, MAX_VALUES};
use std::io::{Read, Write};
use wasmi::{Config, Engine, Linker, Module, Store, StoreLimitsBuilder};

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    if let Some(mode) = args.next() {
        if mode != "--verify-runtime"
            || args.next().as_deref() != Some(std::ffi::OsStr::new("--worker"))
            || args.next().is_some()
        {
            return Err("expected --verify-runtime --worker".into());
        }
        use mondrian_extension_runtime::{PROTOCOL_VERSION, WORKER_NAME};
        write!(std::io::stdout().lock(), "{WORKER_NAME}/{PROTOCOL_VERSION}")?;
        return Ok(());
    }
    let mut input = std::io::stdin().lock();
    let mut header = [0u8; 6];
    input.read_exact(&mut header)?;
    let (width, count) = (header[4] as usize, header[5] as usize);
    if &header[..4] != MAGIC
        || !(1..=MAX_VALUES).contains(&count)
        || width == 0
        || !count.is_multiple_of(width)
    {
        return Err("invalid frame".into());
    }
    let mut values = vec![0u8; count * 4];
    input.read_exact(&mut values)?;
    let mut code = Vec::new();
    input.take(MAX_MODULE as u64 + 1).read_to_end(&mut code)?;
    if code.len() > MAX_MODULE {
        return Err("oversize".into());
    }
    let mut config = Config::default();
    config
        .enforced_limits(wasmi::EnforcedLimits::strict())
        .consume_fuel(true)
        .allow_start_fn(false)
        .set_max_recursion_depth(64);
    let engine = Engine::new(&config);
    let module = Module::new(&engine, &code[..])?;
    if module.imports().next().is_some() {
        return Err("imports are forbidden".into());
    }
    let limits = StoreLimitsBuilder::new()
        .instances(1)
        .memories(1)
        .memory_size(65536)
        .tables(0)
        .build();
    let mut store = Store::new(&engine, limits);
    store.limiter(|limits| limits);
    store.set_fuel(100_000)?;
    let instance = Linker::new(&engine).instantiate_and_start(&mut store, &module)?;
    let transform = instance.get_typed_func::<(i32, f32), f32>(&store, "transform")?;
    for (i, bytes) in values.chunks_exact_mut(4).enumerate() {
        let n = f32::from_le_bytes((&*bytes).try_into()?);
        if !n.is_finite() {
            return Err("invalid input".into());
        }
        let out = transform.call(&mut store, ((i % width) as i32, n))?;
        if !out.is_finite() {
            return Err("invalid output".into());
        }
        bytes.copy_from_slice(&out.to_le_bytes());
    }
    std::io::stdout().lock().write_all(&values)?;
    Ok(())
}

fn main() -> std::process::ExitCode {
    if run().is_ok() {
        std::process::ExitCode::SUCCESS
    } else {
        std::process::ExitCode::FAILURE
    }
}
