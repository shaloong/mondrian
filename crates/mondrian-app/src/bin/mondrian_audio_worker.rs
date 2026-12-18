//! CLAP and VST3 discovery and processing process for Mondrian.

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut arguments = std::env::args_os().skip(1);
    let mode = arguments.next().ok_or("missing native audio worker command")?;
    if mode == "--verify-runtime" {
        if arguments.next().as_deref() != Some(std::ffi::OsStr::new("--worker"))
            || arguments.next().is_some()
        {
            return Err("expected --verify-runtime --worker".into());
        }
        print!(
            "{}/{}",
            env!("CARGO_BIN_NAME"),
            mondrian_audio::AUDIO_PROCESSOR_PROTOCOL_VERSION
        );
        return Ok(());
    }
    if arguments.next().is_some() {
        return Err("unexpected native audio worker argument".into());
    }
    mondrian_audio::dispatch_native_audio_worker(&mode)
        .ok_or("unknown native audio worker command")?
        .map_err(Into::into)
}
