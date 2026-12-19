//! End-to-end package changes via the shipped binary, with an isolated user home.
use std::process::Command;

#[test]
fn extension_inventory_survives_restart_and_fails_closed_on_missing_dependencies() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let run = |args: &[&str], success: bool| {
        let output = Command::new(env!("CARGO_BIN_EXE_mondrian"))
            .env("APPDATA", root)
            .env("HOME", root)
            .current_dir(root)
            .arg("--extension")
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.success(), success, "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    std::fs::write(
        root.join("review.json"),
        include_bytes!("../../../docs/extensions/examples/review-tools.json"),
    )
    .unwrap();
    std::fs::write(
        root.join("fr.json"),
        include_bytes!("../../../docs/extensions/examples/language-fr.json"),
    )
    .unwrap();
    std::fs::write(
        root.join("labels.json"),
        include_bytes!("../../../docs/extensions/examples/review-fr.json"),
    )
    .unwrap();
    run(&["install", "labels.json", "--allow-language"], false);
    run(&["install", "fr.json"], false);
    run(&["install", "fr.json", "--allow-language"], true);
    run(&["install", "review.json"], true);
    run(&["install", "labels.json"], false);
    run(&["install", "labels.json", "--allow-language"], true);
    let listed = run(&["list"], true);
    assert_eq!(listed.lines().count(), 3);
    std::fs::remove_file(root.join("review.json")).unwrap();
    run(&["remove", "studio.review-tools"], false);
    assert_eq!(run(&["list"], true), listed);
    run(&["disable", "studio.review-fr"], true);
    assert!(run(&["list"], true)
        .lines()
        .any(|l| l.contains("studio.review-fr") && l.contains("enabled=false")));
    run(&["enable", "studio.review-fr"], true);
    assert_eq!(run(&["list"], true), listed);
    for id in [
        "studio.review-fr",
        "studio.review-tools",
        "studio.language-fr",
    ] {
        run(&["remove", id], true);
    }
    assert!(run(&["list"], true).trim().is_empty());
}
