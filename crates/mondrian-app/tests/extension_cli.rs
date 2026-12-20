//! End-to-end package changes via the shipped binary, with an isolated user home.
use std::process::Command;

fn run_at(root: &std::path::Path, args: &[&str], success: bool) -> String {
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
}

#[test]
fn extension_inventory_survives_restart_and_fails_closed_on_missing_dependencies() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let run = |args: &[&str], success| run_at(root, args, success);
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

#[test]
fn extension_inventory_requires_explicit_regrant_and_preserves_unrelated_packages() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let run = |args: &[&str], ok| run_at(root, args, ok);
    let source = include_str!("../../../docs/extensions/examples/wasm-scale.json");
    let file = root.join("wasm.json");
    std::fs::write(&file, source).unwrap();
    let report: serde_json::Value =
        serde_json::from_str(&run(&["check", "wasm.json"], true)).unwrap();
    assert_eq!(report["id"], "studio.scale");
    assert_eq!(report["commands"], serde_json::json!(["reduce"]));
    let requested = report["permissions"].as_array().unwrap();
    assert_eq!(requested.len(), 3);
    for permission in ["edit", "selection", "compute"] {
        assert!(requested.contains(&serde_json::json!(permission)));
    }
    assert!(run(&["list"], true).trim().is_empty());
    assert!(!root.join("mondrian/workbench-extensions.json").exists());
    let mut install = vec![
        "install",
        "wasm.json",
        "--allow-selection",
        "--allow-edit",
        "--allow-compute",
    ];
    install.push("--allow-language");
    run(&install, false);
    install.pop();
    run(&install, true);
    let enabled = run(&["list"], true);
    run(&["revoke", "studio.scale", "language"], false);
    assert_eq!(run(&["list"], true), enabled);
    for (id, dep) in [
        ("studio.labels", "studio.scale"),
        ("studio.extra", "studio.labels"),
    ] {
        let package = serde_json::json!({
            "api":1,"id":id,"revision":1,"requires":[{"id":dep,"minimum":1}],
            "commands":[{"id":"next","title":"Next","steps":["transport.step_forward"]}]
        });
        std::fs::write(root.join("dependent.json"), package.to_string()).unwrap();
        run(&["install", "dependent.json"], true);
    }
    std::fs::write(
        root.join("independent.json"),
        include_bytes!("../../../docs/extensions/examples/review-tools.json"),
    )
    .unwrap();
    run(&["install", "independent.json"], true);
    let report = run(&["revoke", "studio.scale", "compute"], true);
    for id in ["studio.labels", "studio.extra", "studio.scale"] {
        assert!(report.contains(&format!("disabled {id}")));
    }
    let revoked = run(&["list"], true);
    let item = |id: &str| revoked.lines().find(|l| l.starts_with(id)).unwrap();
    assert!(item("studio.review-tools").contains("enabled=true"));
    assert!(item("studio.scale").contains("compute=false"));
    assert!(item("studio.scale").contains("edit=true"));
    assert!(item("studio.scale").contains("selection=true"));
    run(&["enable", "studio.extra"], false);
    run(&["enable", "studio.scale"], false);
    run(&["enable", "studio.scale", "--allow-language"], false);
    let mut update: serde_json::Value = serde_json::from_str(source).unwrap();
    update["revision"] = 2.into();
    std::fs::write(&file, update.to_string()).unwrap();
    run(&["install", "wasm.json", "--allow-compute"], false);
    assert_eq!(run(&["list"], true), revoked);
    run(&["enable", "studio.scale", "--allow-compute"], true);
    let restored = run(&["list"], true);
    assert!(restored.contains(enabled.trim()));
    assert_eq!(restored.matches("enabled=false").count(), 2);
    run(&["revoke", "studio.scale"], true);
    run(&["enable", "studio.scale", "--allow-compute"], false);
    run(&install, true);
    assert!(run(&["list"], true)
        .lines()
        .any(|l| l.contains("studio.scale revision=2 enabled=false")));
}
