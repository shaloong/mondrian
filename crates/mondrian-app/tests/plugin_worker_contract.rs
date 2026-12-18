//! Exercise the compiled companions, including the editor's packaging gate.

use std::path::Path;
use std::process::Command;

#[test]
fn installed_workers_report_their_own_processing_protocols() {
    for (path, name, version) in [
        (
            env!("CARGO_BIN_EXE_mondrian-audio-worker"),
            "mondrian-audio-worker",
            mondrian_audio::AUDIO_PROCESSOR_PROTOCOL_VERSION,
        ),
        (
            env!("CARGO_BIN_EXE_mondrian-openfx-worker"),
            "mondrian-openfx-worker",
            u32::from(mondrian_app::openfx_host::OPENFX_RESIDENT_PROTOCOL_VERSION),
        ),
    ] {
        let output = Command::new(path).args(["--verify-runtime", "--worker"]).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, format!("{name}/{version}").as_bytes());
    }
}

#[test]
fn editor_rejects_swapped_companions_before_media_runtime_checks() {
    let editor = Path::new(env!("CARGO_BIN_EXE_mondrian"));
    let audio = Path::new(env!("CARGO_BIN_EXE_mondrian-audio-worker"));
    let openfx = Path::new(env!("CARGO_BIN_EXE_mondrian-openfx-worker"));
    // Stage on the build volume. Never replace the real siblings in place.
    let stage = tempfile::tempdir_in(editor.parent().unwrap()).unwrap();
    let staged = |path: &Path| stage.path().join(path.file_name().unwrap());
    for (file, slot) in [(editor, editor), (audio, openfx), (openfx, audio)] {
        std::fs::hard_link(file, staged(slot)).unwrap();
    }
    let output = Command::new(staged(editor)).arg("--verify-runtime").output().unwrap();
    assert!(!output.status.success(), "{output:?}");
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("mondrian-openfx-worker/"), "{error}");
    assert!(error.contains("expected mondrian-audio-worker/"), "{error}");
}
