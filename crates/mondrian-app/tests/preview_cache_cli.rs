//! The product command runs with private machine paths, never real user settings.
use std::process::Command;

#[test]
fn preview_cache_commands_share_an_isolated_machine_policy() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let run = |args: &[&str], success: bool| {
        let result = Command::new(env!("CARGO_BIN_EXE_mondrian"))
            .current_dir(home)
            .env("HOME", home)
            .env("APPDATA", home)
            .env("LOCALAPPDATA", home)
            .env("XDG_CACHE_HOME", "relative-ignored")
            .arg("--preview-cache")
            .args(args)
            .output()
            .expect("run editor maintenance");
        assert_eq!(result.status.success(), success, "{result:?}");
        String::from_utf8(result.stdout).unwrap()
    };
    let initial = run(&["status"], true);
    let expected = if cfg!(windows) {
        "Mondrian/cache"
    } else if cfg!(target_os = "macos") {
        "Library/Caches/Mondrian"
    } else {
        ".cache/Mondrian/cache"
    };
    assert!(initial.replace('\\', "/").contains(expected), "{initial}");
    let root = home.join("selected directory");
    run(&["configure", root.to_str().unwrap(), "9", "1"], true);
    run(&["configure", "relative", "9", "1"], false);
    let shard = root.join("timeline-render-v3/ab/cd");
    std::fs::create_dir_all(&shard).unwrap();
    let artifact = shard.join(format!("abcd{}.mrc", "0".repeat(60)));
    std::fs::write(&artifact, b"owned").unwrap();
    let foreign = shard.join("material.mov");
    std::fs::write(&foreign, b"keep").unwrap();
    let status = run(&["status"], true);
    assert!(
        status.contains("capacity_gib=9 reserve_gib=1 resident_entries=1 resident_bytes=5"),
        "{status}"
    );
    assert!(run(&["clear"], true).contains("removed_entries=1 removed_bytes=5"));
    assert!(!artifact.exists());
    assert_eq!(std::fs::read(foreign).unwrap(), b"keep");
    run(&["reset"], true);
    assert_eq!(run(&["status"], true), initial);
}
