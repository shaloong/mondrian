//! Product entrypoint for the app UI Mondrian editor shell.

fn main() -> Result<std::process::ExitCode, Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let mode = args.next();
    if mode.as_deref() == Some(std::ffi::OsStr::new("--extension")) {
        return mondrian_app::app_ui::extensions::run_cli(&args.collect::<Vec<_>>())
            .map_err(Into::into);
    }
    run(mode).map(|()| std::process::ExitCode::SUCCESS)
}

fn run(mode: Option<std::ffi::OsString>) -> Result<(), Box<dyn std::error::Error>> {
    if mode.as_deref()
        == Some(std::ffi::OsStr::new(
            mondrian_app::resource_inspection::RESOURCE_INSPECTION_WORKER_ARGUMENT,
        ))
    {
        return mondrian_app::resource_inspection::run_resource_inspection_worker()
            .map_err(Into::into);
    }
    if let Some(result) = mode.as_deref().and_then(mondrian_app::dispatch_openfx_worker) {
        return result;
    }
    if let Some(result) = mode.as_deref().and_then(mondrian_audio::dispatch_native_audio_worker) {
        return result.map_err(Into::into);
    }
    if mode.as_deref() == Some(std::ffi::OsStr::new("--internal-demux-worker-v2")) {
        return run_internal_demux_worker().map_err(Into::into);
    }
    if mode.as_deref()
        == Some(std::ffi::OsStr::new(
            mondrian_media::MEDIA_PROBE_WORKER_ARGUMENT,
        ))
    {
        return mondrian_media::run_media_probe_worker().map_err(Into::into);
    }
    if mode.as_deref() == Some(std::ffi::OsStr::new("--preview-cache")) {
        let arguments = std::env::args_os().skip(2).collect::<Vec<_>>();
        println!("{}", mondrian_app::app::manage_preview_cache(&arguments)?);
        return Ok(());
    }
    if mode.as_deref() == Some(std::ffi::OsStr::new("--verify-runtime")) {
        // An editor installed in a companion slot must not verify itself recursively.
        if std::env::args_os().nth(2).is_some() {
            return Err("unexpected editor runtime verification argument".into());
        }
        mondrian_app::app::verify_plugin_workers()?;
        mondrian_media::verify_ffmpeg_runtime()?;
        mondrian_core::ensure_mondrian_default_ocio_loaded().map_err(std::io::Error::other)?;
        println!("Mondrian packaged runtime is ready");
        return Ok(());
    }
    mondrian_platform::prepare_graphics_process()?;
    #[cfg(feature = "validation")]
    if mode.as_deref() == Some(std::ffi::OsStr::new("--prepare-native-question-fixture")) {
        let path = std::env::args_os()
            .nth(2)
            .ok_or("fixture preparation requires one JSON request path")?;
        if std::env::args_os().nth(3).is_some() {
            return Err("unexpected fixture preparation argument".into());
        }
        return mondrian_app::app_ui::native_question_fixture::prepare_native_question_fixture_file(
            std::path::Path::new(&path),
        );
    }
    #[cfg(feature = "validation")]
    if mode.as_deref() == Some(std::ffi::OsStr::new("--validate-native-question")) {
        let path = std::env::args_os()
            .nth(2)
            .ok_or("Question validation requires one JSON request path")?;
        if std::env::args_os().nth(3).is_some() {
            return Err("unexpected Question validation argument".into());
        }
        return mondrian_app::app_ui::window::run_app_ui_native_question_validation_file(
            std::path::Path::new(&path),
        );
    }
    mondrian_app::app_ui::window::run_app_ui()
}

fn run_internal_demux_worker() -> anyhow::Result<()> {
    let mut arguments = std::env::args_os();
    let _executable = arguments.next();
    anyhow::ensure!(
        arguments.next().as_deref() == Some(std::ffi::OsStr::new("--internal-demux-worker-v2")),
        "invalid internal Preview demux worker mode"
    );
    anyhow::ensure!(
        arguments.next().is_none(),
        "unexpected Preview demux worker argument"
    );
    mondrian_media::run_preview_demux_worker()
}
