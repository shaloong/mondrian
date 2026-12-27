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
    assert_eq!(
        output.status.success(),
        success,
        "extension {args:?}: {output:?}"
    );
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

#[test]
fn extension_inventory_restores_only_the_last_package_with_fresh_consent() {
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let run = |args: &[&str], ok| run_at(root, args, ok);
    let path = root.join("input.json");
    let id = "studio.shot-data";
    let mut data: serde_json::Value = serde_json::from_str(include_str!(
        "../../../docs/extensions/examples/shot-data.json"
    ))
    .unwrap();
    let install = ["install", "input.json", "--allow-metadata", "--allow-edit"];
    for revision in [1, 2] {
        data["revision"] = revision.into();
        std::fs::write(&path, data.to_string()).unwrap();
        run(&install, true);
    }
    let replacement = json!({"id":id,"revision":3,"api":1,"commands":[
        {"id":"next","title":"Next","steps":["transport.step_forward"]}
    ]});
    std::fs::write(&path, replacement.to_string()).unwrap();
    run(&["install", "input.json"], true);
    let dependent = json!({"id":"studio.dependent","revision":1,"api":1,
        "requires":[{"id":id,"minimum":3}],
        "commands":[{"id":"next","title":"Next","steps":["transport.step_forward"]}]
    });
    std::fs::write(&path, dependent.to_string()).unwrap();
    run(&["install", "input.json"], true);
    std::fs::remove_file(path).unwrap();
    let rollback = ["rollback", id, "--allow-edit", "--allow-metadata"];
    let before = run(&["list"], true);
    assert!(before.contains("previous=2"));
    run(&rollback, false);
    assert_eq!(run(&["list"], true), before);
    run(&["remove", "studio.dependent"], true);
    run(&["disable", id], true);
    let disabled = run(&["list"], true);
    for flags in [
        &rollback[..2],
        &rollback[..3],
        &[
            "rollback",
            id,
            "--allow-metadata",
            "--allow-edit",
            "--allow-selection",
        ][..],
    ] {
        run(flags, false);
        assert_eq!(run(&["list"], true), disabled);
    }
    assert!(run(&rollback, true).contains("revision=2"));
    let restored = run(&["list"], true);
    assert!(restored.contains("revision=2 enabled=false") && restored.contains("metadata=true"));
    run(&rollback, false);
    assert_eq!(run(&["list"], true), restored);
    run(&["enable", id], true);
    run(&["remove", id], true);
    assert!(run(&["list"], true).trim().is_empty());
}

#[test]
fn extension_inventory_grants_clipboard_export_separately_from_selection_and_file_read() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let run = |args: &[&str], success| run_at(root, args, success);
    std::fs::write(
        root.join("copy.json"),
        include_bytes!("../../../docs/extensions/examples/copy-shots.json"),
    )
    .unwrap();
    for flag in ["--allow-selection", "--allow-copy", "--allow-metadata"] {
        run(&["install", "copy.json", flag], false);
    }
    run(
        &["install", "copy.json", "--allow-selection", "--allow-copy"],
        true,
    );
    let list = run(&["list"], true);
    for fact in [
        "selection=true",
        "copy=true",
        "edit=false",
        "metadata=false",
    ] {
        assert!(list.contains(fact), "{list}");
    }
    let id = "studio.copy-shots";
    run(&["revoke", id, "copy"], true);
    let list = run(&["list"], true);
    assert!(list.contains("enabled=false") && list.contains("copy=false"));
    run(&["enable", id], false);
    run(&["enable", id, "--allow-copy"], true);
}

#[test]
fn extension_inventory_rejects_bad_code_before_replacing_an_active_revision() {
    use serde_json::{json, Value};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let file = root.join("tool.json");
    let source = include_str!("../../../docs/extensions/examples/wasm-scale.json");
    std::fs::write(&file, source).unwrap();
    let install = [
        "install",
        "tool.json",
        "--allow-edit",
        "--allow-selection",
        "--allow-compute",
    ];
    run_at(root, &install, true);
    let before = run_at(root, &["list"], true);
    let mut package: Value = serde_json::from_str(source).unwrap();
    package["revision"] = 2.into();
    let mut extra = package["commands"][0].clone();
    extra["id"] = "second".into();
    extra["steps"][0]["wasm"]["abi"] = json!({"batch_v1":{"reads":["scale"]}});
    package["commands"].as_array_mut().unwrap().push(extra);
    std::fs::write(&file, package.to_string()).unwrap();
    run_at(root, &["check", "tool.json"], false);
    run_at(root, &install, false);
    assert_eq!(before, run_at(root, &["list"], true));
    package["commands"].as_array_mut().unwrap().pop();
    package["commands"][0]["steps"][0]["wasm"]["module"] = json!(b"\0asm\x01\0\0\0".to_vec());
    std::fs::write(&file, package.to_string()).unwrap();
    run_at(root, &["check", "tool.json"], false);
    run_at(root, &install, false);
    assert_eq!(before, run_at(root, &["list"], true));
}

#[test]
fn extension_inventory_keeps_paste_independent_of_copy_and_file_input() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let run = |args: &[&str], success| run_at(root, args, success);
    let name = "paste.json";
    std::fs::write(
        root.join(name),
        include_bytes!("../../../docs/extensions/examples/paste-shots.json"),
    )
    .unwrap();
    let report: serde_json::Value = serde_json::from_str(&run(&["check", name], true)).unwrap();
    assert_eq!(report["permissions"], serde_json::json!(["edit", "paste"]));
    run(&["install", name, "--allow-edit"], false);
    for flag in ["--allow-copy", "--allow-metadata", "--allow-selection"] {
        run(&["install", name, "--allow-edit", flag], false);
    }
    run(&["install", name, "--allow-paste"], false);
    assert!(run(&["list"], true).trim().is_empty());
    run(&["install", name, "--allow-edit", "--allow-paste"], true);
    let list = run(&["list"], true);
    for fact in [
        "paste=true",
        "edit=true",
        "selection=false",
        "copy=false",
        "metadata=false",
        "compute=false",
    ] {
        assert!(list.contains(fact), "{list}");
    }
    let id = report["id"].as_str().unwrap();
    run(&["revoke", id, "paste"], true);
    let list = run(&["list"], true);
    assert!(list.contains("enabled=false") && list.contains("paste=false"));
    run(&["enable", id], false);
    run(&["enable", id, "--allow-paste"], true);
}

#[test]
fn extension_inventory_requires_a_separate_file_save_grant() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let run = |args: &[&str], success| run_at(root, args, success);
    let name = "save.json";
    std::fs::write(
        root.join(name),
        include_bytes!("../../../docs/extensions/examples/save-shots.json"),
    )
    .unwrap();
    let report: serde_json::Value = serde_json::from_str(&run(&["check", name], true)).unwrap();
    assert_eq!(
        report["permissions"],
        serde_json::json!(["selection", "save"])
    );
    for flag in [
        "--allow-copy",
        "--allow-metadata",
        "--allow-edit",
        "--allow-paste",
    ] {
        run(&["install", name, "--allow-selection", flag], false);
    }
    run(&["install", name, "--allow-save"], false);
    run(&["install", name, "--allow-selection"], false);
    assert!(run(&["list"], true).trim().is_empty());
    run(
        &["install", name, "--allow-selection", "--allow-save"],
        true,
    );
    let list = run(&["list"], true);
    for fact in [
        "selection=true",
        "save=true",
        "copy=false",
        "metadata=false",
        "edit=false",
        "paste=false",
    ] {
        assert!(list.contains(fact), "{list}");
    }
    let id = report["id"].as_str().unwrap();
    run(&["revoke", id, "save"], true);
    let list = run(&["list"], true);
    assert!(list.contains("enabled=false") && list.contains("save=false"));
    run(&["enable", id], false);
    run(&["enable", id, "--allow-save"], true);
}

#[test]
fn extension_inventory_optional_compute_requires_explicit_consent() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let run = |args: &[&str], ok| run_at(root, args, ok);
    let mut pkg: serde_json::Value = serde_json::from_str(include_str!(
        "../../../docs/extensions/examples/wasm-scale.json"
    ))
    .unwrap();
    pkg["optional_permissions"] = serde_json::json!(["compute"]);
    let file = root.join("optional.json");
    std::fs::write(&file, pkg.to_string()).unwrap();
    let report: serde_json::Value =
        serde_json::from_str(&run(&["check", "optional.json"], true)).unwrap();
    assert_eq!(
        report["optional_permissions"],
        serde_json::json!(["compute"])
    );
    run(
        &[
            "install",
            "optional.json",
            "--allow-edit",
            "--allow-selection",
        ],
        true,
    );
    let original = run(&["list"], true);
    assert!(original.contains("enabled=true") && original.contains("compute=false"));
    let access = || -> serde_json::Value {
        serde_json::from_str(&run(&["access", "studio.scale"], true)).unwrap()
    };
    let denied = access();
    assert_eq!(denied["id"], pkg["id"]);
    assert_eq!(denied["revision"], pkg["revision"]);
    let granted = denied["granted"].as_array().unwrap();
    assert_eq!(granted.len(), 2);
    for name in ["selection", "edit"] {
        assert!(granted.contains(&serde_json::json!(name)));
    }
    assert_eq!(
        denied["blocked_commands"],
        serde_json::json!({"reduce":["compute"]})
    );
    run(&["access", "studio.missing"], false);
    run(&["access", "studio.scale", "--allow-compute"], false);
    assert_eq!(run(&["list"], true), original);
    run(&["grant", "studio.scale", "language"], false);
    run(&["grant", "studio.scale", "compute"], true);
    assert!(run(&["list"], true).contains("compute=true"));
    assert_eq!(access()["blocked_commands"], serde_json::json!({}));
    run(&["revoke", "studio.scale", "compute"], true);
    assert_eq!(access(), denied);
    assert_eq!(run(&["list"], true), original);
    run(&["revoke", "studio.scale", "selection"], true);
    assert!(run(&["list"], true).contains("enabled=false"));
    assert_eq!(access()["enabled"], false);
    assert_eq!(access()["blocked_commands"], serde_json::json!({}));
    run(&["enable", "studio.scale", "--allow-selection"], true);
    assert_eq!(access(), denied);
    assert_eq!(run(&["list"], true), original);
}

#[test]
fn web_check_rejects_arguments_before_starting_a_browser() {
    let home = tempfile::tempdir().unwrap();
    run_at(home.path(), &["verify-web", "ignored"], false);
    assert!(home.path().read_dir().unwrap().next().is_none());
}

#[test]
#[ignore = "requires a deployed Web panel engine and desktop session"]
fn verify_web_runs_the_shipped_engine_without_accessing_the_inventory() {
    let home = tempfile::tempdir().unwrap();
    #[cfg(windows)]
    {
        let archive = std::env::var("MONDRIAN_WEB_ARCHIVE")
            .expect("set the verified official Web ZIP fixture");
        run_at(home.path(), &["install-web", &archive], true);
    }
    let inventory = home.path().join("mondrian/workbench-extensions.json");
    std::fs::create_dir_all(inventory.parent().unwrap()).unwrap();
    std::fs::write(&inventory, "invalid").unwrap();
    run_at(home.path(), &["list"], false);
    let result = run_at(home.path(), &["verify-web"], true);
    assert!(result.contains("Web panel rendering"), "{result}");
    assert_eq!(std::fs::read_to_string(inventory).unwrap(), "invalid");
}

fn sign(p: &serde_json::Value, seed: u8) -> serde_json::Value {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use ed25519_dalek::{Signer, SigningKey};
    use serde_json::json;
    let key = SigningKey::from_bytes(&[seed; 32]);
    let manifest = format!("{}\r\n", p);
    let message = format!("mondrian.extension.v1\0{manifest}");
    json!({"publisher": STANDARD.encode(key.verifying_key().to_bytes()),
               "ed25519": STANDARD.encode(key.sign(message.as_bytes()).to_bytes()),
               "manifest": manifest})
}

#[test]
fn runtime_images_follow_current_and_retained_signed_revisions() {
    use serde_json::{json, Value};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let run = |args: &[&str], ok| run_at(root, args, ok);
    let install = |id: &str, revision: u32, image: &[u8]| {
        let package = sign(
            &json!({
                "id":id, "api":1, "revision":revision,
                "runtime_provider":{
                    "service":"web-ui","protocols":[2],
                    "workers":[{"os":std::env::consts::OS,"arch":std::env::consts::ARCH,
                        "blake3":blake3::hash(image).to_string()}]
                }
            }),
            7,
        );
        let pin = format!("--publisher={}", package["publisher"].as_str().unwrap());
        std::fs::write(root.join("provider.json"), package.to_string()).unwrap();
        run(
            &["install", "provider.json", &pin, "--allow-provide-runtime"],
            true,
        );
    };
    let a = "studio.first";
    let b = "studio.second";
    let image1 = b"first image";
    let image2 = b"updated image";
    let path1 = root.join("mondrian/runtime-images").join(blake3::hash(image1).to_string());
    let path2 = root.join("mondrian/runtime-images").join(blake3::hash(image2).to_string());
    let source = root.join("worker.bin");
    let inventory = root.join("mondrian/workbench-extensions.json");
    let access = |id| -> Value { serde_json::from_str(&run(&["access", id], true)).unwrap() };
    let stage = |id, success| run(&["stage-worker", id, "worker.bin"], success);

    install(a, 1, image1);
    install(b, 1, image1);
    let before = std::fs::read(&inventory).unwrap();
    std::fs::write(&source, b"wrong image").unwrap();
    stage(a, false);
    assert!(!path1.exists());
    std::fs::write(&source, image1).unwrap();
    stage(a, true);
    assert_eq!(std::fs::read(&inventory).unwrap(), before);
    assert_eq!(std::fs::read(&path1).unwrap(), image1);
    assert_eq!(access(b)["stored_worker_bytes"], image1.len());
    assert_eq!(access(b)["runtime_provider"]["launch"], "ready_to_launch");
    std::fs::write(&path1, b"corrupted").unwrap();
    stage(b, true);
    assert_eq!(std::fs::read(&path1).unwrap(), image1);
    install(a, 2, image2);
    assert!(access(a)["stored_worker_bytes"].is_null());
    std::fs::write(&source, image2).unwrap();
    stage(a, true);
    std::fs::remove_file(&source).unwrap();
    run(&["remove", b], true);
    assert!(path1.exists(), "retain prior revision");
    assert!(path2.exists());
    run(&["rollback", a, "--allow-provide-runtime"], true);
    assert_eq!(access(a)["stored_worker_bytes"], image1.len());
    assert!(!path2.exists());
    run(&["revoke", a, "provide-runtime"], true);
    assert!(path1.exists());
    assert_eq!(access(a)["granted"], json!([]));
    let unknown = path1.with_file_name("unmanaged.txt");
    std::fs::write(&unknown, b"keep").unwrap();
    run(&["remove", a], true);
    assert!(!path1.exists());
    assert_eq!(std::fs::read(&unknown).unwrap(), b"keep");
    let orphan = path1.with_file_name(blake3::hash(b"unreferenced").to_string());
    std::fs::write(&orphan, b"unreferenced").unwrap();
    let abandoned = path1.with_file_name(".stage-AbCd01234567");
    std::fs::write(&abandoned, b"interrupted import").unwrap();
    let result: Value = serde_json::from_str(&run(&["prune-workers"], true)).unwrap();
    assert_eq!(result["removed"], 2);
    assert!(!abandoned.exists());
    assert!(!orphan.exists());
    assert!(unknown.exists());
}

#[test]
fn provider_worker_matches_only_the_installed_target_without_launch_or_grant() {
    use serde_json::{json, Value};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let run = |args: &[&str], ok| run_at(root, args, ok);
    let id = "studio.worker";
    let file = "私有 worker.bin";
    let check = ["verify-worker", id, file];
    let allow = "--allow-provide-runtime";
    // A real native executable, never invoked by this operation.
    let mut image = std::fs::File::open(std::env::current_exe().unwrap()).unwrap();
    let mut digest = blake3::Hasher::new();
    let length = std::io::copy(&mut image, &mut digest).unwrap();
    let hash = digest.finalize().to_string();
    let install = |revision: u32, digest: &str| {
        let package = sign(
            &json!({
                "id":id, "api":1, "revision":revision,
                "runtime_provider":{
                    "service":"web-ui", "protocols":[2],
                    "workers":[
                        {"os":"other","arch":"test","blake3":hash},
                        {"os":std::env::consts::OS,"arch":std::env::consts::ARCH,"blake3":digest}
                    ]
                }
            }),
            3,
        );
        let pin = format!("--publisher={}", package["publisher"].as_str().unwrap());
        std::fs::write(root.join("provider.json"), package.to_string()).unwrap();
        run(&["install", "provider.json", &pin, allow], true);
    };
    install(1, &hash);
    run(&check, false);
    run(&["verify-worker", id, "."], false);
    std::fs::copy(std::env::current_exe().unwrap(), root.join(file)).unwrap();
    let matched: Value = serde_json::from_str(&run(&check, true)).unwrap();
    assert_eq!(matched["matched_bytes"], length);
    assert_eq!(matched["runtime_provider"]["worker"]["blake3"], hash);
    assert_eq!(matched["runtime_provider"]["launch"], "ready_to_launch");
    assert!(!matched.to_string().contains(file));
    install(2, &blake3::hash(b"different").to_string());
    run(&check, false);
    run(&["rollback", id, allow], true);
    run(&["revoke", id, "provide-runtime"], true);
    let access = ["access", id];
    let disabled = run(&access, true);
    assert_eq!(
        serde_json::from_str::<Value>(&run(&check, true)).unwrap(),
        matched
    );
    assert_eq!(run(&access, true), disabled);
    std::fs::OpenOptions::new()
        .write(true)
        .open(root.join(file))
        .unwrap()
        .set_len(length - 1)
        .unwrap();
    run(&check, false);
}

#[test]
fn provider_approval_stays_local_and_revocation_survives_restart() {
    use serde_json::{json, Value};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let run = |args: &[&str], ok| run_at(root, args, ok);
    let access = |id: &str| -> Value { serde_json::from_str(&run(&["access", id], true)).unwrap() };
    let id = "studio.provider";
    let provider = sign(
        &json!({
            "id":id, "api":1, "revision":1,
            "runtime_provider":{
                "service":"web-ui","protocols":[2],
                "workers":[{"os":std::env::consts::OS, "arch":std::env::consts::ARCH,
                    "blake3":blake3::hash(b"fixture only").to_hex().to_string()}]
            }
        }),
        3,
    );
    let publisher = &provider["publisher"];
    let pin = format!("--publisher={}", publisher.as_str().unwrap());
    std::fs::write(root.join("provider.json"), provider.to_string()).unwrap();
    let allow = "--allow-provide-runtime";
    run(&["install", "provider.json", &pin, allow], true);
    let approved = access(id);
    assert_eq!(approved["granted"], json!(["provide-runtime"]));
    assert_eq!(approved["runtime_provider"]["launch"], "ready_to_launch");

    // This is a hard package dependency, not permission to start a Worker.
    let child = "studio.consumer";
    let consumer = json!({
        "id":child,"api":1,"revision":1,
        "requires":[{"id":id,"minimum":1,"publisher":publisher}],
        "commands":[{"id":"focus","title":"Focus","steps":["panel.timeline"]}]
    });
    std::fs::write(root.join("consumer.json"), consumer.to_string()).unwrap();
    run(&["install", "consumer.json", allow], false);
    run(&["install", "consumer.json"], true);
    assert_eq!(access(child)["granted"], json!([]));
    assert_eq!(access(child)["enabled"], true);
    run(&["revoke", id, "provide-runtime"], true);
    assert_eq!(access(id)["granted"], json!([]));
    assert_eq!(access(child)["enabled"], false);
    run(&["enable", child], false);
    run(&["enable", id, allow], true);
    assert_eq!(access(child)["enabled"], false);
    run(&["enable", child], true);
    assert_eq!(access(child)["granted"], json!([]));
}

#[test]
fn extension_inventory_binds_updates_rollback_and_dependencies_to_verified_publishers() {
    use serde_json::{json, Value};
    use std::fs;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let run = |args: &[&str], ok| run_at(root, args, ok);
    let input = root.join("package.json");
    let inventory = root.join("mondrian/workbench-extensions.json");
    let save = |data: &Value| fs::write(&input, data.to_string()).unwrap();
    let mut tool: Value = serde_json::from_str(include_str!(
        "../../../docs/extensions/examples/review-tools.json"
    ))
    .unwrap();
    let id = tool["id"].as_str().unwrap().to_owned();
    let first = sign(&tool, 1);
    let publisher = first["publisher"].as_str().unwrap();
    let pin = format!("--publisher={publisher}");
    let install = ["install", "package.json", &pin];
    save(&tool);
    run(&install, false);
    save(&first);
    let report: Value = serde_json::from_str(&run(&["check", "package.json"], true)).unwrap();
    assert_eq!(report["publisher"], publisher);
    run(&install[..2], false);
    run(&["install", "package.json", "--publisher=incorrect"], false);
    assert!(!inventory.exists());
    run(&install, true);
    let original = fs::read(&inventory).unwrap();
    tool["revision"] = json!(tool["revision"].as_u64().unwrap() + 1);
    save(&tool);
    run(&install[..2], false);
    let other = sign(&tool, 2);
    let other_pin = format!("--publisher={}", other["publisher"].as_str().unwrap());
    save(&other);
    run(&["install", "package.json", &other_pin], false);
    let next = sign(&tool, 1);
    let mut altered = next.clone();
    altered["manifest"] = json!(tool.to_string());
    save(&altered);
    run(&install, false);
    assert_eq!(fs::read(&inventory).unwrap(), original);
    save(&next);
    run(&install, true);
    let upgraded: Value = serde_json::from_slice(&fs::read(&inventory).unwrap()).unwrap();
    assert_eq!(upgraded["packages"][0]["previous"], first);
    for field in ["previous", "package"] {
        let mut invalid = upgraded.clone();
        invalid["packages"][0][field]["manifest"] = json!(tool.to_string());
        let bytes = invalid.to_string();
        fs::write(&inventory, &bytes).unwrap();
        run(&["list"], false);
        run(&["rollback", &id], false);
        assert_eq!(fs::read(&inventory).unwrap(), bytes.as_bytes());
    }
    fs::write(&inventory, upgraded.to_string()).unwrap();
    run(&["rollback", &id], true);
    let mut restored: Value = serde_json::from_slice(&fs::read(&inventory).unwrap()).unwrap();
    let mut original: Value = serde_json::from_slice(&original).unwrap();
    // Semantic state is restored, but old runtime publication authority
    // can never become valid again after a rollback.
    assert_ne!(
        restored.as_object_mut().unwrap().remove("publication").unwrap(),
        original.as_object_mut().unwrap().remove("publication").unwrap()
    );
    assert_eq!(restored, original);
    let access: Value = serde_json::from_str(&run(&["access", &id], true)).unwrap();
    assert_eq!(access["publisher"], publisher);
    let mut child: Value = serde_json::from_str(include_str!(
        "../../../docs/extensions/examples/language-fr.json"
    ))
    .unwrap();
    child["requires"] =
        json!([{"id":id, "minimum":access["revision"],"publisher":other["publisher"]}]);
    save(&child);
    let add_child = ["install", "package.json", "--allow-language"];
    run(&add_child, false);
    child["requires"][0]["publisher"] = json!(publisher);
    save(&child);
    let inspect =
        || -> Value { serde_json::from_str(&run(&["check", "package.json"], true)).unwrap() };
    let pinned = inspect()["dependencies"].clone();
    assert_eq!(
        pinned,
        json!([{"id": id, "minimum":access["revision"],
        "revision":access["revision"], "pinned":true, "publisher":publisher,"enabled":true}])
    );
    child["requires"][0].as_object_mut().unwrap().remove("publisher");
    save(&child);
    let unpinned = inspect();
    assert_eq!(unpinned["dependencies"][0]["pinned"], false);
    assert_eq!(unpinned["dependencies"][0]["publisher"], publisher);
    child["requires"][0]["publisher"] = json!(publisher);
    save(&child);
    run(&add_child, true);
    let installed: Value =
        serde_json::from_str(&run(&["access", child["id"].as_str().unwrap()], true)).unwrap();
    assert_eq!(installed["dependencies"], pinned);
    run(&["remove", &id], false);
}

#[test]
fn extension_inventory_reports_bounded_machine_errors_without_echoing_private_data() {
    use serde_json::{json, Value};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut requests = std::collections::HashSet::new();
    let mut rejected = |args: &[&str], reason: Value| {
        let output = Command::new(env!("CARGO_BIN_EXE_mondrian"))
            .env("APPDATA", root)
            .env("HOME", root)
            .current_dir(root)
            .args(["--extension", "--json-errors"])
            .args(args)
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        let record: Value = serde_json::from_slice(&output.stderr).unwrap();
        let request = uuid::Uuid::parse_str(record["request"].as_str().unwrap()).unwrap();
        assert!(requests.insert(request));
        assert_eq!(record, json!({"api":1,"request":request,"error":reason}));
    };
    let private = "private-user-filename.json";
    rejected(&["check", private], json!({"code":"package"}));
    rejected(
        &["access", "studio.absent"],
        json!({"code":"not_installed"}),
    );
    rejected(&["verify-web", private], json!({"code":"usage"}));
    rejected(
        &["verify-worker", "studio.missing"],
        json!({"code":"usage"}),
    );
    std::fs::write(
        root.join(private),
        include_bytes!("../../../docs/extensions/examples/language-fr.json"),
    )
    .unwrap();
    rejected(
        &["install", private, "--publisher=untrusted"],
        json!({"code":"publisher_pin"}),
    );
    rejected(
        &["install", private],
        json!({"code":"permission_required","permission":"language"}),
    );
    let inventory = root.join("mondrian/workbench-extensions.json");
    assert!(!inventory.exists());
    let report = run_at(root, &["check", private], true);
    assert_eq!(
        report,
        run_at(root, &["--json-errors", "check", private], true)
    );
    run_at(
        root,
        &["--json-errors", "install", private, "--allow-language"],
        true,
    );
    let installed = std::fs::read(&inventory).unwrap();
    rejected(
        &["verify-worker", "studio.language-fr", private],
        json!({"code":"worker_target"}),
    );
    rejected(
        &["install", private, "--allow-language"],
        json!({"code":"candidate_rejected"}),
    );
    assert_eq!(std::fs::read(&inventory).unwrap(), installed);
    std::fs::write(&inventory, b"broken local state").unwrap();
    rejected(&["list"], json!({"code":"inventory"}));
    assert_eq!(std::fs::read(&inventory).unwrap(), b"broken local state");
}

#[test]
fn provider_window_rechecks_publisher_revision_and_grant_without_disabling_guest() {
    use serde_json::{json, Value};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let run = |args: &[&str], ok| run_at(root, args, ok);
    let id = "studio.runtime";
    let publish = |seed, revision, service: &str| {
        let package = sign(
            &json!({
                "id":id,"api":1,"revision":revision,
                "runtime_provider":{"service":service,"protocols":[if service == "web-ui" {2} else {1}],
                    "workers":[{"os":std::env::consts::OS,"arch":std::env::consts::ARCH,
                        "blake3":blake3::hash(b"not executable").to_hex().to_string()}]}
            }),
            seed,
        );
        let pin = format!("--publisher={}", package["publisher"].as_str().unwrap());
        std::fs::write(root.join("runtime.json"), package.to_string()).unwrap();
        run(
            &["install", "runtime.json", &pin, "--allow-provide-runtime"],
            true,
        );
    };
    let mut guest: Value = serde_json::from_str(include_str!(
        "../../../docs/extensions/examples/web-shots.json"
    ))
    .unwrap();
    let publisher = sign(&json!({}), 7)["publisher"].clone();
    guest["windows"][0]["provider"] = json!({"id":id,"minimum":2,"publisher":publisher});
    std::fs::write(root.join("guest.json"), guest.to_string()).unwrap();
    let checked: Value = serde_json::from_str(&run(&["check", "guest.json"], true)).unwrap();
    let assert_binding = |reason: &str| {
        let result: Value =
            serde_json::from_str(&run(&["access", guest["id"].as_str().unwrap()], true)).unwrap();
        assert_eq!(result["enabled"], true);
        assert_eq!(result["blocked_commands"], json!({}));
        assert!(!result["granted"].as_array().unwrap().contains(&json!("provide-runtime")));
        let binding = &result["window_providers"]["shots"];
        assert_eq!(binding["launch"], reason);
        assert_eq!(binding["publisher"], publisher);
        assert_eq!(binding["id"], id);
        assert_eq!(
            binding["selection_fields"],
            guest["windows"][0]["web"]["reads"]
        );
        if reason != "missing_provider" {
            let provider: Value = serde_json::from_str(&run(&["access", id], true)).unwrap();
            let mut reverse = provider["runtime_consumers"]["studio.web-shots#shots"].clone();
            assert_eq!(
                reverse.as_object_mut().unwrap().remove("guest_enabled"),
                Some(json!(true))
            );
            assert_eq!(&reverse, binding);
        }
    };
    assert_eq!(
        checked["window_providers"]["shots"]["launch"],
        "missing_provider"
    );
    run(
        &[
            "install",
            "guest.json",
            "--allow-edit",
            "--allow-selection",
            "--allow-metadata",
        ],
        true,
    );
    assert_binding("missing_provider");
    publish(9, 2, "web-ui");
    assert_binding("publisher_mismatch");
    run(&["remove", id], true);
    publish(7, 1, "web-ui");
    assert_binding("revision_too_old");
    publish(7, 2, "other");
    assert_binding("wrong_service");
    publish(7, 3, "web-ui");
    assert_binding("ready_to_launch");
    run(&["revoke", id, "provide-runtime"], true);
    assert_binding("permission_required");
    run(&["enable", id, "--allow-provide-runtime"], true);
    assert_binding("ready_to_launch");
    run(&["remove", id], true);
    assert_binding("missing_provider");
}

#[test]
#[ignore = "requires the compiled native conformance fixtures and live private host probe"]
fn signed_native_provider_uses_confined_startup_and_retires_bad_or_stalled_workers() {
    use serde_json::{json, Value};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let run = |args: &[&str], ok| run_at(root, args, ok);
    let prepare = |id: &str, revision: u32, variable: &str| {
        let fixture = std::path::PathBuf::from(std::env::var_os(variable).unwrap());
        let bytes = std::fs::read(&fixture).unwrap();
        let digest = blake3::hash(&bytes).to_string();
        let image_name = format!("image-{digest}");
        let package = sign(
            &json!({
                "id":id,"api":1,"revision":revision,
                "runtime_provider":{"service":"web-ui","protocols":[2],
                    "workers":[{"os":std::env::consts::OS,"arch":std::env::consts::ARCH,"blake3":digest}]}
            }),
            7,
        );
        let pin = format!("--publisher={}", package["publisher"].as_str().unwrap());
        std::fs::write(root.join("provider.json"), package.to_string()).unwrap();
        // Each signed fixture has an immutable staging source. In particular,
        // later revisions never replace an executable another process may scan.
        std::fs::write(root.join(&image_name), &bytes).unwrap();
        run(
            &["install", "provider.json", &pin, "--allow-provide-runtime"],
            true,
        );
        assert!(!root.join("mondrian/runtime-images").join(&digest).exists());
        run(&["verify-provider", id], false);
        run(&["stage-worker", id, &image_name], true);
        digest
    };
    let id = "studio.native";
    let digest = prepare(id, 1, "MONDRIAN_NATIVE_PROBE");
    let verify = ["verify-provider", id];
    for _ in 0..3 {
        let ready: Value = serde_json::from_str(&run(&verify, true)).unwrap();
        assert_eq!(ready["ready"], true);
        assert_eq!(ready["protocol"], 2);
        assert_eq!(ready["service"], "web-ui");
    }
    let image = root.join("mondrian/runtime-images").join(&digest);
    std::fs::write(&image, b"tampered").unwrap();
    run(&verify, false);
    run(&["stage-worker", id, &format!("image-{digest}")], true);
    run(&["revoke", id, "provide-runtime"], true);
    run(&verify, false);
    run(&["enable", id, "--allow-provide-runtime"], true);
    run(&verify, true);

    prepare(id, 2, "MONDRIAN_NATIVE_BAD_GREETING");
    run(&verify, false);
    run(&["rollback", id, "--allow-provide-runtime"], true);
    run(&verify, true);

    let stalled = "studio.stalled";
    prepare(stalled, 1, "MONDRIAN_NATIVE_STALLED");
    let start = std::time::Instant::now();
    run(&["verify-provider", stalled], false);
    let stalled_duration = start.elapsed();
    assert!(stalled_duration < std::time::Duration::from_secs(15));
    if std::env::var_os("MONDRIAN_NATIVE_PRESSURE").is_some() {
        let pressure = "studio.pressure";
        prepare(pressure, 1, "MONDRIAN_NATIVE_PRESSURE");
        let start = std::time::Instant::now();
        run(&["verify-provider", pressure], !cfg!(target_os = "macos"));
        if cfg!(target_os = "macos") {
            assert!(
                start.elapsed() < stalled_duration,
                "physical footprint guard must retire pressure before the normal startup timeout"
            );
        }
    }
    if std::env::var_os("MONDRIAN_NATIVE_CPU_STALLED").is_some() {
        let cpu = "studio.cpu-stalled";
        prepare(cpu, 1, "MONDRIAN_NATIVE_CPU_STALLED");
        let start = std::time::Instant::now();
        run(&["verify-provider", cpu], false);
        let elapsed = start.elapsed();
        assert!(
            elapsed < std::time::Duration::from_secs(15),
            "CPU-bound process did not retire"
        );
        assert!(
            elapsed >= stalled_duration / 2,
            "CPU fixture exited before the startup deadline"
        );
        eprintln!("native CPU-bound startup retired in {elapsed:?}, blocked-pipe control {stalled_duration:?}");
    }
    let runner = std::env::var_os("MONDRIAN_NATIVE_TEST_RUNNER").unwrap();
    let python = std::env::var_os("MONDRIAN_NATIVE_TEST_PYTHON").unwrap();
    let crash = Command::new(python)
        .arg(runner)
        .args([
            "--crash-check",
            "--editor",
            env!("CARGO_BIN_EXE_mondrian"),
            "--inventory-root",
        ])
        .arg(root)
        .args(["--provider", stalled])
        .output()
        .unwrap();
    assert!(crash.status.success(), "{crash:?}");
    println!("{}", String::from_utf8_lossy(&crash.stdout));
}

#[test]
fn official_web_provider_is_a_host_owned_independent_runtime() {
    use serde_json::{json, Value};
    let dir = tempfile::tempdir().unwrap();
    let run = |args: &[&str], ok| run_at(dir.path(), args, ok);
    let id = "mondrian.web-ui";
    let access = || -> Value { serde_json::from_str(&run(&["access", id], true)).unwrap() };
    assert_eq!(access()["official"], true);
    assert_eq!(access()["enabled"], true);
    let mut guest: Value = serde_json::from_str(include_str!(
        "../../../docs/extensions/examples/web-shots.json"
    ))
    .unwrap();
    guest["windows"].as_array_mut().unwrap().push(json!({
        "id":"native","title":"Native","buttons":["halve"],"menus":["window"]
    }));
    let path = dir.path().join("guest.json");
    // An extension cannot claim the reserved provider identity or attach an
    // arbitrary publisher key to it.
    let mut forged = guest.clone();
    forged["windows"][0]["provider"] = json!({
        "id":id,"minimum":1,"publisher":sign(&json!({}), 7)["publisher"]
    });
    std::fs::write(&path, forged.to_string()).unwrap();
    run(&["check", "guest.json"], false);
    std::fs::write(&path, guest.to_string()).unwrap();
    run(
        &[
            "install",
            "guest.json",
            "--allow-edit",
            "--allow-selection",
            "--allow-metadata",
        ],
        true,
    );
    let guest_id = guest["id"].as_str().unwrap();
    let key = format!("{guest_id}#shots");
    for enabled in [true, false, true] {
        let provider = access();
        assert_eq!(provider["enabled"], enabled);
        let guest_access: Value = serde_json::from_str(&run(&["access", guest_id], true)).unwrap();
        assert_eq!(guest_access["enabled"], true);
        assert_eq!(guest_access["blocked_commands"], json!({}));
        assert!(guest_access["window_providers"].get("native").is_none());
        let binding = &guest_access["window_providers"]["shots"];
        assert_eq!(binding["official"], true);
        assert_eq!(binding["id"], id);
        assert_eq!(
            binding["launch"],
            if enabled {
                "ready_to_launch"
            } else {
                "disabled"
            }
        );
        let mut reverse = provider["runtime_consumers"][&key].clone();
        assert_eq!(
            reverse.as_object_mut().unwrap().remove("guest_enabled"),
            Some(json!(true))
        );
        assert_eq!(&reverse, binding);
        if enabled {
            run(&["disable", id], true);
        } else {
            run(&["enable", id], true);
        }
    }
    run(&["enable", id], true);
    run(&["grant", id, "provide-runtime"], false);
    run(&["enable", id, "--allow-provide-runtime"], false);
}

#[cfg(windows)]
#[test]
#[ignore = "requires the actual official Web engine archive and a graphical session"]
fn official_web_install_verifies_and_repairs_the_managed_component() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path();
    let archive =
        std::env::var("MONDRIAN_WEB_ARCHIVE").expect("set the verified official Web ZIP fixture");
    let run = |args: &[&str], ok| run_at(path, args, ok);
    let info = || -> serde_json::Value {
        let report: serde_json::Value =
            serde_json::from_str(&run(&["web-runtime-info"], true)).unwrap();
        report["releases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|release| release["version"] == report["selected"])
            .unwrap()
            .clone()
    };
    let before = info();
    assert_eq!(before["installed"], false);
    assert!(before["download_bytes"].as_u64().unwrap() > 0);
    let installed: serde_json::Value =
        serde_json::from_str(&run(&["install-web", &archive], true)).unwrap();
    assert_eq!(installed["installed_bytes"], before["installed_bytes"]);
    let report = info();
    assert_eq!(report["installed"], true);
    run(&["verify-web"], true);
    let slot = path.join("mondrian/runtime-web").join(format!(
        "electron-{}-{}",
        report["version"].as_str().unwrap(),
        report["arch"].as_str().unwrap()
    ));
    let license = slot.join("LICENSE");
    let original = std::fs::read(&license).unwrap();
    let mut changed = original.clone();
    changed[0] ^= 1;
    std::fs::write(&license, &changed).unwrap();
    run(&["verify-web"], false);
    let bad = path.join("bad.zip");
    std::fs::write(&bad, b"not a verified runtime archive").unwrap();
    run(&["install-web", bad.to_str().unwrap()], false);
    assert_eq!(std::fs::read(&license).unwrap(), changed);
    run(&["install-web", &archive], true);
    assert_eq!(std::fs::read(&license).unwrap(), original);
    run(&["verify-web"], true);
    run(&["install-web", &archive], true);
    let online: serde_json::Value = serde_json::from_str(&run(&["download-web"], true)).unwrap();
    assert_eq!(online["installed_bytes"], before["installed_bytes"]);
    run(&["download-web", "invalid"], false);
    assert!(
        std::fs::read_dir(slot.parent().unwrap()).unwrap().all(|entry| !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".stage-"))
    );
}

#[cfg(windows)]
#[test]
#[ignore = "requires both actual supported official Web engine archives and a graphical session"]
fn official_web_release_selection_rollback_and_removal_are_published() {
    use serde_json::Value;
    let home = tempfile::tempdir().unwrap();
    let run = |args: &[&str], ok| run_at(home.path(), args, ok);
    let primary =
        std::env::var("MONDRIAN_WEB_ARCHIVE").expect("set preferred official Web ZIP fixture");
    let retained = std::env::var("MONDRIAN_WEB_ROLLBACK_ARCHIVE")
        .expect("set retained official Web ZIP fixture");
    let initial: Value = serde_json::from_str(&run(&["web-runtime-info"], true)).unwrap();
    let default = initial["preferred"].as_str().unwrap();
    let alternate = initial["releases"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|r| r["version"].as_str().filter(|v| *v != default))
        .unwrap();
    let access =
        || -> Value { serde_json::from_str(&run(&["access", "mondrian.web-ui"], true)).unwrap() };
    let slot = |version: &str| {
        let release = initial["releases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["version"] == version)
            .unwrap();
        home.path().join("mondrian/runtime-web").join(format!(
            "electron-{version}-{}",
            release["arch"].as_str().unwrap()
        ))
    };
    let installed = |report: &Value, version: &str| {
        report["deployment"]["releases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["version"] == version)
            .unwrap()["installed"]
            .as_bool()
            .unwrap()
    };
    run(&["install-web", &primary], true);
    run(&["install-web", &retained, alternate], true);
    let both = access();
    assert!(installed(&both, default) && installed(&both, alternate));
    run(&["select-web", alternate], true);
    let changed = access();
    assert_eq!(changed["deployment"]["selected"], alternate);
    assert_eq!(changed["deployment"]["previous"], default);
    run(&["verify-web", alternate], true);
    run(&["select-web", "0.0.0"], false);
    assert_eq!(access()["deployment"]["selected"], alternate);
    run(&["rollback-web"], true);
    let rolled = access();
    assert_eq!(rolled["deployment"]["selected"], default);
    assert_eq!(rolled["deployment"]["previous"], alternate);
    run(&["verify-web", default], true);
    run(&["remove-web", alternate], true);
    assert!(
        !slot(alternate).exists(),
        "successful retirement must reclaim an idle version"
    );
    let remaining = access();
    assert!(installed(&remaining, default));
    assert!(!installed(&remaining, alternate));
    assert_eq!(remaining["enabled"], true);
    assert!(remaining["deployment"]["previous"].is_null());
    run(&["rollback-web"], false);
    run(&["remove-web", default], true);
    assert!(
        !slot(default).exists(),
        "successful retirement must reclaim the current version"
    );
    let removed = access();
    assert!(!installed(&removed, default));
    assert_eq!(removed["enabled"], false);
    assert_eq!(removed["launch"], "disabled");
    run(&["verify-web", default], false);
}
