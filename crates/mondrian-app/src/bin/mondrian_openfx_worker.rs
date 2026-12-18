//! Isolated OpenFX discovery, description and rendering process.

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut arguments = std::env::args_os().skip(1);
    let mode = arguments.next().ok_or("missing OpenFX worker command")?;
    if mode == "--verify-runtime" {
        if arguments.next().as_deref() != Some(std::ffi::OsStr::new("--worker"))
            || arguments.next().is_some()
        {
            return Err("expected --verify-runtime --worker".into());
        }
        print!(
            "{}/{}",
            env!("CARGO_BIN_NAME"),
            mondrian_app::openfx_host::OPENFX_RESIDENT_PROTOCOL_VERSION
        );
        return Ok(());
    }
    // Resident sessions consume their own connection arguments.
    mondrian_app::dispatch_openfx_worker(&mode).ok_or("unknown OpenFX worker command")?
}
