use super::*;
use crate::app_ui::panels::InspectorPanelModel;
use mondrian_extension_runtime::Failure;
use std::time::{Duration, Instant};

#[test]
fn a_late_failure_cannot_retire_a_replacement_and_host_errors_do_not_suspend() {
    for error in [
        Failure::InvalidInput,
        Failure::Cancelled,
        Failure::Io(std::io::Error::other("no worker")),
    ] {
        assert!(fault::Code::classify(&error).is_none());
    }
    for error in [
        Failure::Deadline,
        Failure::Exited,
        Failure::BadReply,
        Failure::Rejected,
    ] {
        assert!(fault::Code::classify(&error).is_some());
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    install(&path, MODULE, COMPUTE_GRANTS).unwrap();
    activate(snapshot(&path));
    let (state, _) = selected_clip_state();
    let Action::Custom { payload, .. } =
        current().unwrap().action(&state, "studio.scale#reduce".into(), None)
    else {
        panic!()
    };
    let invocation = serde_json::from_value(payload).unwrap();
    activate(snapshot(&path));
    let token = current().unwrap().token;
    assert!(fault::suspend(&invocation, Uuid::new_v4(), fault::Code::WorkerExited).is_err());
    assert_eq!(current().unwrap().token, token);
    assert!(current().unwrap().plans.contains_key("studio.scale#reduce"));
    ACTIVE.with(|slot| slot.take());
}

#[test]
#[ignore = "requires a built sibling mondrian-extension-worker"]
fn trapped_guest_restores_inspector_and_blocks_dependents_until_reload() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let mut package: Value = serde_json::from_str(MODULE).unwrap();
    package["clip_actions"] = json!(["reduce"]);
    // Valid transform(i32,f32) -> f32, with a single unreachable instruction.
    let mut trap = b"\0asm\x01\0\0\0\x01\x07\x01\x60\x02\x7f\x7d\x01\x7d\x03\x02\x01\0".to_vec();
    trap.extend(b"\x07\x0d\x01\x09transform\0\0");
    trap.extend([10, 5, 1, 3, 0, 0, 11]);
    package["commands"][0]["steps"][0]["wasm"]["module"] = json!(trap);
    install(&path, &package.to_string(), COMPUTE_GRANTS).unwrap();
    let mut dependent: Value = serde_json::from_str(SOURCE).unwrap();
    dependent["requires"] = json!([{"id":"studio.scale","minimum":1}]);
    install(&path, &dependent.to_string(), GRANTS).unwrap();
    install(&path, TOOLS, &[]).unwrap();
    cli::manage(&path, &["clip-actions".into(), "studio.scale".into()]).unwrap();
    let stored = std::fs::read(&path).unwrap();
    let (state, _) = selected_clip_state();
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        dir.path().join("prefs"),
    );
    activate(snapshot(&path));
    let labels = Localizer::new(AppUiLocale::EnUs).unwrap();
    let inspector = |host: &AppUiHost| {
        InspectorPanelModel::from_app_state(&host.app_state(), &labels)
            .clip_actions
            .unwrap()
    };
    let initial = inspector(&host);
    assert_eq!(initial.owner, "studio.scale");
    let action = initial.buttons[0].1.clone();
    let revision = host.app_state().project_author_generation();
    let bounds = Rect::new(0., 0., 1200., 720.);
    let run = |host: &mut AppUiHost, action| {
        let pending = PendingUiActions::default();
        pending.push(action);
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    };
    run(&mut host, action.clone());
    assert!(host.root().has_extension_job());
    let deadline = Instant::now() + Duration::from_secs(10);
    while host.root().has_extension_job() {
        assert!(Instant::now() < deadline);
        let _ = host.poll_background_tasks(bounds);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(host.root().extension_preview_action().is_none());
    assert_eq!(host.app_state().project_author_generation(), revision);
    let failed = current().unwrap();
    assert_eq!(inspector(&host).owner, clip_actions::DEFAULT);
    assert!(failed.active_package("studio.scale").is_none());
    assert!(failed.active_package("studio.transform").is_none());
    assert!(failed.active_package("studio.review-tools").is_some());
    let report = serde_json::to_value(&failed.faults["studio.scale"]).unwrap();
    assert_eq!(report["api"], 1);
    assert_eq!(report["command"], "studio.scale#reduce");
    assert_eq!(report["revision"], package["revision"]);
    assert_eq!(report["code"], "worker_rejected");
    assert_eq!(report.as_object().unwrap().len(), 5);
    assert_ne!(report["request"], json!(failed.token));
    assert_eq!(std::fs::read(&path).unwrap(), stored);
    let restored = inspector(&host).buttons[0].1.clone();
    run(&mut host, restored);
    assert_ne!(host.app_state().project_author_generation(), revision);
    run(&mut host, Action::Undo);
    let after_undo = host.app_state().project_author_generation();
    activate(snapshot(&path));
    assert_eq!(inspector(&host).owner, "studio.scale");
    run(&mut host, action);
    assert!(!host.root().has_extension_job());
    assert_eq!(host.app_state().project_author_generation(), after_undo);
    assert!(current().unwrap().faults.is_empty());
    ACTIVE.with(|slot| slot.take());
}

#[test]
fn automatic_recovery_keeps_failed_revision_suspended_until_explicit_retry() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    install(&path, SOURCE, GRANTS).unwrap();
    activate(read_inventory(&path).unwrap().0);
    let (state, _) = two_clips();
    let invocation = call(&state, "review");
    fault::suspend(&invocation, Uuid::new_v4(), fault::Code::WorkerExited).unwrap();
    let (wake, receiver) = std::sync::mpsc::channel();
    let monitor = Monitor::open(path.clone(), move || wake.send(()).is_ok()).unwrap();
    let apply = || {
        receiver.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(monitor.apply());
        let snapshot = current().unwrap();
        assert!(snapshot.faults.contains_key("studio.transform"));
        assert!(snapshot.active_package("studio.transform").is_none());
        snapshot
    };
    install(&path, TOOLS, &[]).unwrap();
    assert!(apply().active_package("studio.review-tools").is_some());
    let published = std::fs::read(&path).unwrap();
    mondrian_storage::write_durable_file_atomically(&path, b"broken").unwrap();
    assert!(apply().inventory.packages.is_empty());
    mondrian_storage::write_durable_file_atomically(&path, &published).unwrap();
    assert!(apply().active_package("studio.review-tools").is_some());
    activate(read_inventory(&path).unwrap().0);
    assert!(current().unwrap().active_package("studio.transform").is_some());
    ACTIVE.with(|slot| slot.take());
}
