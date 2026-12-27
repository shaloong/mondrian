use super::*;
use mondrian_platform::NoopPlatformService;
use mondrian_ui_core::{
    types::{Point, Rect},
    Widget,
};
fn settle(manager: &mut Manager) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while manager.busy() {
        assert!(
            std::time::Instant::now() < deadline,
            "package inspection stalled"
        );
        if !manager.poll() {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }
}
fn pick(manager: &mut Manager, path: &Path) {
    manager.pick(path).unwrap();
    settle(manager);
    assert!(manager.diagnostic.is_empty(), "{}", manager.diagnostic);
}

fn assert_only_bundled(snapshot: &Snapshot) {
    let packaged = &snapshot.bundled.package;
    let expected = packaged
        .commands
        .iter()
        .map(|command| format!("{}#{}", packaged.id, command.id))
        .collect::<std::collections::BTreeSet<_>>();
    assert!(!expected.is_empty());
    assert_eq!(
        snapshot.plans.keys().cloned().collect::<std::collections::BTreeSet<_>>(),
        expected
    );
    assert!(snapshot.inventory.packages.iter().all(|i| !i.enabled));
}

fn backup_path(manager: &Manager) -> PathBuf {
    let Page::Recovery(recovery) = &manager.page else {
        panic!("expected recovery")
    };
    recovery.backup().to_owned()
}

const SHOT: &[u8] = include_bytes!("../../../../../docs/extensions/examples/shot-panel.json");

impl Manager {
    pub(in crate::app_ui) fn preview_section(&mut self, name: &str) {
        match name {
            "Installed" => {
                let input = self.path.with_file_name("shot.json");
                std::fs::write(&input, SHOT).expect("sample package");
                pick(self, &input);
                send_access(self, Intent::Confirm);
            }
            "Library" => {
                for source in [
                    include_bytes!("../../../../../docs/extensions/examples/transform-panel.json")
                        .as_slice(),
                    include_bytes!("../../../../../docs/extensions/examples/shot-list.json")
                        .as_slice(),
                ] {
                    let input = self.path.with_file_name("panel.json");
                    std::fs::write(&input, source).expect("sample panel");
                    pick(self, &input);
                    send_access(self, Intent::Confirm);
                }
                send_access(self, Intent::Enable("studio.transform".into(), false));
                send_access(self, Intent::Confirm);
                send_access(self, Intent::Show(Section::Installed));
            }
            "Package" => send_access(self, Intent::Show(Section::Package("studio.shots".into()))),
            "Runtime" => {
                send_access(self, Intent::Show(Section::Runtime { diagnostics: false }));
                super::super::ACTIVE.with(|slot| slot.take());
            }
            _ => unreachable!(),
        }
    }
}

#[test]
fn filtering_preserves_search_and_disclosure_keeps_packages_in_the_list() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let mut manager = Manager::from_path(dir.path().join("inventory"), AppUiLocale::ZhCn).unwrap();
    manager.preview_section("Installed");
    let search_id = |m: &Manager| m.view.child(0).unwrap().child(0).unwrap().child(0).unwrap().id();
    let search = search_id(&manager);
    send_access(&mut manager, Intent::Search(" SHoT ".into()));
    assert_eq!(manager.query, " SHoT ");
    assert_eq!(manager.view.list.child(0).unwrap().child_count(), 1);
    send_access(&mut manager, Intent::Search("shot".into()));
    send_access(&mut manager, Intent::EnabledOnly(true));
    assert_eq!(search, search_id(&manager));
    let count = |m: &Manager| m.view.list.child(0).unwrap().child_count();
    assert_eq!(count(&manager), 1);
    manager.preview_section("Package");
    assert_eq!(count(&manager), 2);
    send_access(&mut manager, Intent::Show(Section::Installed));
    assert_eq!(count(&manager), 1);
    assert_eq!(manager.query, "shot");
    assert!(manager.enabled_only);
    super::super::ACTIVE.with(|slot| slot.take());
}

#[test]
fn runtime_details_are_opt_in_and_do_not_change_inventory() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    for locale in [AppUiLocale::EnUs, AppUiLocale::ZhCn] {
        let path = dir.path().join("inventory");
        let mut manager = Manager::from_path(path.clone(), locale).unwrap();
        let initial = manager.view.list.child(0).unwrap().child_count();
        send_access(
            &mut manager,
            Intent::Show(Section::Runtime { diagnostics: false }),
        );
        let versions = manager.view.list.child(0).unwrap().child_count();
        send_access(
            &mut manager,
            Intent::Show(Section::Runtime { diagnostics: true }),
        );
        assert!(manager.view.list.child(0).unwrap().child_count() > versions);
        send_access(&mut manager, Intent::Show(Section::Installed));
        assert_eq!(manager.view.list.child(0).unwrap().child_count(), initial);
        assert!(!path.exists());
        super::super::ACTIVE.with(|slot| slot.take());
    }
}

#[test]
fn recovery_requires_the_reviewed_invalid_bytes_and_never_overwrites_a_backup() {
    use std::fs;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let original = b"broken inventory";
    fs::write(&path, original).unwrap();
    let mut m = Manager::from_path(path.clone(), AppUiLocale::EnUs).unwrap();
    let first = backup_path(&m);
    assert!(!first.exists());
    assert!(m.apply(Intent::Pick, &NoopPlatformService).is_err());
    assert_eq!(fs::read(&path).unwrap(), original);
    let replacement = br#"{"packages":[{"enabled":true}]}"#;
    fs::write(&path, replacement).unwrap();
    let confirm = request(m.token, Intent::Recover);
    m.handle(&confirm, &NoopPlatformService).unwrap();
    assert!(m.diagnostic.contains("inventory changed"));
    assert!(!first.exists());
    assert_eq!(fs::read(&path).unwrap(), replacement);
    m.handle(&request(m.token, Intent::Refresh), &NoopPlatformService).unwrap();
    let occupied = backup_path(&m);
    fs::write(&occupied, b"keep").unwrap();
    m.handle(&request(m.token, Intent::Recover), &NoopPlatformService).unwrap();
    assert!(!m.diagnostic.is_empty());
    assert_eq!(fs::read(&path).unwrap(), replacement);
    assert_eq!(fs::read(&occupied).unwrap(), b"keep");
    m.handle(&request(m.token, Intent::Refresh), &NoopPlatformService).unwrap();
    let backup = backup_path(&m);
    let reset = request(m.token, Intent::Recover);
    m.handle(&reset, &NoopPlatformService).unwrap();
    assert!(m.diagnostic.is_empty(), "{}", m.diagnostic);
    assert!(matches!(m.page, Page::Browse));
    assert_eq!(fs::read(&backup).unwrap(), replacement);
    assert!(storage::load(&path).unwrap().packages.is_empty());
    assert!(m.handle(&reset, &NoopPlatformService).is_err());
    assert!(m.apply(Intent::Recover, &NoopPlatformService).is_err());

    let input = dir.path().join("shot.json");
    fs::write(&input, SHOT).unwrap();
    pick(&mut m, &input);
    m.apply(Intent::Confirm, &NoopPlatformService).unwrap();
    assert_eq!(storage::load(&path).unwrap().packages.len(), 1);
    super::super::ACTIVE.with(|slot| slot.take());
}

#[test]
fn invalid_grants_retire_commands_but_io_errors_do_not_offer_reset() {
    use std::fs;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let input = dir.path().join("shot.json");
    fs::write(&input, SHOT).unwrap();
    let mut m = Manager::from_path(path.clone(), AppUiLocale::EnUs).unwrap();
    pick(&mut m, &input);
    m.apply(Intent::Confirm, &NoopPlatformService).unwrap();
    let old = super::super::current().unwrap();
    assert!(old.plans.contains_key("studio.shots#inset"));
    assert!(old.plans.contains_key("studio.shots#restore"));
    let mut bad = storage::load(&path).unwrap();
    bad.packages[0].allow_edit = false;
    fs::write(&path, serde_json::to_vec(&bad).unwrap()).unwrap();
    m.apply(Intent::Refresh, &NoopPlatformService).unwrap();
    assert!(matches!(m.page, Page::Recovery(_)));
    let next = super::super::current().unwrap();
    assert_ne!(old.token, next.token);
    assert_only_bundled(&next);
    assert!(Manager::from_path(dir.path().to_owned(), AppUiLocale::EnUs).is_err());
    super::super::ACTIVE.with(|slot| slot.take());
}

#[test]
fn manager_commits_reviewed_bytes_and_refuses_stale_confirmation() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let input = dir.path().join("shot.json");
    std::fs::write(&input, SHOT).unwrap();
    let mut m = Manager::from_path(path.clone(), AppUiLocale::ZhCn).unwrap();
    m.view.layout(Rect::new(0., 0., 1080., 720.));
    pick(&mut m, &input);
    assert!(!path.exists());
    let Page::Review(review) = &m.page else {
        panic!("expected review")
    };
    assert!(review.next.inventory.packages[0].allow_edit);
    let confirm = request(m.token, Intent::Confirm);
    std::fs::write(&input, b"changed after review").unwrap();
    m.handle(&confirm, &NoopPlatformService).unwrap();
    assert!(m.diagnostic.is_empty());
    assert!(m.handle(&confirm, &NoopPlatformService).is_err());
    assert_eq!(
        storage::load(&path).unwrap().packages[0].package.id,
        "studio.shots"
    );
    m.handle(
        &request(m.token, Intent::Search("SHOT".into())),
        &NoopPlatformService,
    )
    .unwrap();
    assert_eq!(m.query, "SHOT");
    m.handle(
        &request(m.token, Intent::Remove("studio.shots".into())),
        &NoopPlatformService,
    )
    .unwrap();
    super::super::cli::manage(&path, &["disable".into(), "studio.shots".into()]).unwrap();
    m.handle(&request(m.token, Intent::Confirm), &NoopPlatformService).unwrap();
    assert!(m.diagnostic.contains("inventory changed"));
    assert!(!storage::load(&path).unwrap().packages[0].enabled);
    m.handle(&request(m.token, Intent::Refresh), &NoopPlatformService).unwrap();
    for intent in [
        Intent::Enable("studio.shots".into(), true),
        Intent::Cancel,
        Intent::Remove("studio.shots".into()),
        Intent::Confirm,
    ] {
        m.handle(&request(m.token, intent), &NoopPlatformService).unwrap();
        assert!(m.diagnostic.is_empty());
    }
    assert!(storage::load(&path).unwrap().packages.is_empty());
    super::super::ACTIVE.with(|slot| slot.take());
}

#[test]
fn list_never_pushes_footer_outside_dialog_including_review() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("shot.json");
    std::fs::write(&input, SHOT).unwrap();
    let mut manager = Manager::from_path(dir.path().join("inventory"), AppUiLocale::EnUs).unwrap();
    for review in [false, true] {
        if review {
            pick(&mut manager, &input);
            manager.rebuild();
        }
        for bounds in [
            Rect::new(0., 0., 1600., 900.),
            Rect::new(0., 0., 550., 340.),
        ] {
            manager.view.layout(bounds);
            let bottom = Point::new(bounds.x + 5., bounds.y + bounds.height - 4.);
            if review {
                assert!(manager.view.footer.hit_test(bottom));
            }
            assert!(!manager.view.list.hit_test(bottom));
        }
    }
    super::super::ACTIVE.with(|slot| slot.take());
}

#[test]
fn permission_review_is_scoped_cancelable_and_retires_old_requests() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let input = dir.path().join("scale.json");
    std::fs::write(
        &input,
        include_bytes!("../../../../../docs/extensions/examples/wasm-scale.json"),
    )
    .unwrap();
    let mut manager = Manager::from_path(path.clone(), AppUiLocale::ZhCn).unwrap();
    let send = |m: &mut Manager, intent| {
        m.handle(&request(m.token, intent), &NoopPlatformService).unwrap();
        assert!(m.diagnostic.is_empty(), "{}", m.diagnostic);
    };
    pick(&mut manager, &input);
    send(&mut manager, Intent::Confirm);
    let original = super::super::current().unwrap();
    let name = "studio.scale".to_owned();
    let before = std::fs::read(&path).unwrap();
    for approve in [false, true] {
        send(&mut manager, Intent::Permissions(name.clone()));
        send(&mut manager, Intent::Revoke(Some(Permission::Selection)));
        let Page::Review(review) = &manager.page else {
            panic!("missing consent")
        };
        let proposed = review.next.inventory.find(&name).unwrap();
        assert!(!proposed.enabled && !proposed.allow_selection);
        assert!(proposed.allow_compute && proposed.allow_edit);
        assert_eq!(std::fs::read(&path).unwrap(), before);
        let ticket = request(manager.token, Intent::Confirm);
        send(
            &mut manager,
            if approve {
                Intent::Confirm
            } else {
                Intent::Cancel
            },
        );
        assert!(manager.handle(&ticket, &NoopPlatformService).is_err());
    }
    let inactive = super::super::current().unwrap();
    assert_ne!(original.token, inactive.token);
    assert!(original.plans.contains_key("studio.scale#reduce"));
    assert_only_bundled(&inactive);
    send(&mut manager, Intent::Enable(name.clone(), true));
    send(&mut manager, Intent::Cancel);
    assert!(!storage::load(&path).unwrap().find(&name).unwrap().enabled);
    send(&mut manager, Intent::Enable(name, true));
    settle(&mut manager);
    send(&mut manager, Intent::Confirm);
    let mut before: serde_json::Value = serde_json::from_slice(&before).unwrap();
    let mut restored: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_ne!(
        before.as_object_mut().unwrap().remove("publication").unwrap(),
        restored.as_object_mut().unwrap().remove("publication").unwrap()
    );
    assert_eq!(before, restored);
    assert_ne!(original.token, super::super::current().unwrap().token);
    super::super::ACTIVE.with(|slot| slot.take());
}

#[test]
fn rollback_requires_a_live_review_and_retires_both_prior_instances() {
    use super::super::{current, ACTIVE};
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let file = dir.path().join("tool.json");
    let mut first: serde_json::Value = serde_json::from_slice(SHOT).unwrap();
    let id = first["id"].as_str().unwrap().to_owned();
    let mut m = Manager::from_path(path.clone(), AppUiLocale::ZhCn).unwrap();
    let apply = |m: &mut Manager, intent| {
        m.handle(&request(m.token, intent), &NoopPlatformService).unwrap();
        assert!(m.diagnostic.is_empty(), "{}", m.diagnostic);
    };
    std::fs::write(&file, first.to_string()).unwrap();
    pick(&mut m, &file);
    apply(&mut m, Intent::Confirm);
    let token = current().unwrap().token;
    first["revision"] = 2.into();
    std::fs::write(&file, first.to_string()).unwrap();
    pick(&mut m, &file);
    apply(&mut m, Intent::Confirm);
    let upgraded = current().unwrap().token;
    assert_ne!(token, upgraded);
    std::fs::remove_file(file).unwrap();
    apply(&mut m, Intent::Rollback(id.clone()));
    let stale = request(m.token, Intent::Confirm);
    apply(&mut m, Intent::Cancel);
    assert_eq!(current().unwrap().token, upgraded);
    apply(&mut m, Intent::Rollback(id.clone()));
    assert!(m.handle(&stale, &NoopPlatformService).is_err());
    assert_eq!(
        storage::load(&path).unwrap().find(&id).unwrap().package.revision,
        2
    );
    apply(&mut m, Intent::Confirm);
    let restored = current().unwrap();
    assert_ne!(restored.token, token);
    assert_ne!(restored.token, upgraded);
    let item = restored.inventory.find(&id).unwrap();
    assert!(item.previous.is_none() && item.enabled && item.allow_edit);
    assert_eq!(item.package.revision, 1);
    ACTIVE.with(|slot| slot.take());
}

#[test]
fn choosing_an_inspector_provider_requires_confirmation_and_can_restore_default() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let file = dir.path().join("shot.json");
    std::fs::write(&file, SHOT).unwrap();
    let mut m = Manager::from_path(path.clone(), AppUiLocale::EnUs).unwrap();
    pick(&mut m, &file);
    let mut apply = |intent| {
        m.handle(&request(m.token, intent), &NoopPlatformService).unwrap();
        assert!(m.diagnostic.is_empty(), "{}", m.diagnostic);
    };
    apply(Intent::Confirm);
    let select = || Intent::ClipActions("studio.shots".to_owned());
    let selected = || storage::load(&path).unwrap().clip_actions;
    apply(select());
    apply(Intent::Cancel);
    assert_eq!(selected(), None);
    apply(select());
    apply(Intent::Confirm);
    assert_eq!(selected().as_deref(), Some("studio.shots"));
    apply(Intent::ClipActions(
        super::super::clip_actions::DEFAULT.into(),
    ));
    apply(Intent::Confirm);
    assert_eq!(selected(), None);
    super::super::ACTIVE.with(|slot| slot.take());
}

#[test]
fn browsing_and_unrelated_install_preserve_faults_without_persisting_them() {
    use super::super::{current, fault, ACTIVE};
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let input = dir.path().join("input.json");
    std::fs::write(
        &input,
        include_bytes!("../../../../../docs/extensions/examples/wasm-scale.json"),
    )
    .unwrap();
    let open = || Manager::from_path(path.clone(), AppUiLocale::EnUs).unwrap();
    let mut manager = open();
    pick(&mut manager, &input);
    manager.apply(Intent::Confirm, &NoopPlatformService).unwrap();
    let state = crate::app::AppState::new();
    let Action::Custom { payload, .. } =
        current().unwrap().action(&state, "studio.scale#reduce".into(), None)
    else {
        panic!()
    };
    let invocation = serde_json::from_value(payload).unwrap();
    fault::suspend(&invocation, Uuid::new_v4(), fault::Code::WorkerExited).unwrap();
    let mut manager = open();
    assert!(current().unwrap().active_package("studio.scale").is_none());
    std::fs::write(&input, SHOT).unwrap();
    pick(&mut manager, &input);
    manager.apply(Intent::Confirm, &NoopPlatformService).unwrap();
    assert!(current().unwrap().active_package("studio.scale").is_none());
    assert!(current().unwrap().active_package("studio.shots").is_some());
    assert!(storage::load(&path).unwrap().find("studio.scale").unwrap().enabled);
    manager.apply(Intent::Refresh, &NoopPlatformService).unwrap();
    assert!(current().unwrap().active_package("studio.scale").is_some());
    assert!(current().unwrap().faults.is_empty());
    ACTIVE.with(|slot| slot.take());
}

#[test]
fn inspection_rejects_invalid_upgrades_and_cancellation_discards_pending_checks() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let input = dir.path().join("scale.json");
    let source = include_str!("../../../../../docs/extensions/examples/wasm-scale.json");
    std::fs::write(&input, source).unwrap();
    let mut m = Manager::from_path(path.clone(), AppUiLocale::EnUs).unwrap();
    m.pick(&input).unwrap();
    assert!(m.busy());
    assert!(m.apply(Intent::Confirm, &NoopPlatformService).is_err());
    m.apply(Intent::Cancel, &NoopPlatformService).unwrap();
    assert!(!m.poll() && !path.exists());

    pick(&mut m, &input);
    m.apply(Intent::Confirm, &NoopPlatformService).unwrap();
    let before = std::fs::read(&path).unwrap();
    let token = super::super::current().unwrap().token;
    let mut update: serde_json::Value = serde_json::from_str(source).unwrap();
    update["revision"] = 2.into();
    std::fs::write(&input, update.to_string()).unwrap();
    m.pick(&input).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while matches!(m.page, Page::Reading(_)) {
        assert!(std::time::Instant::now() < deadline);
        m.poll();
        std::thread::yield_now();
    }
    assert!(matches!(m.page, Page::Checking(..)));
    let stale = request(m.token, Intent::Confirm);
    m.handle(&request(m.token, Intent::Cancel), &NoopPlatformService).unwrap();
    assert!(!m.busy() && !m.poll());
    assert!(m.handle(&stale, &NoopPlatformService).is_err());
    update["commands"][0]["steps"][0]["wasm"]["abi"] =
        serde_json::json!({"batch_v1":{"reads":["scale"]}});
    std::fs::write(&input, update.to_string()).unwrap();
    m.pick(&input).unwrap();
    settle(&mut m);
    assert!(matches!(m.page, Page::Browse));
    assert!(
        m.diagnostic.contains("studio.scale#reduce") && m.diagnostic.contains("Rejected"),
        "{}",
        m.diagnostic
    );
    assert_eq!(before, std::fs::read(&path).unwrap());
    assert_eq!(token, super::super::current().unwrap().token);
    super::super::ACTIVE.with(|slot| slot.take());
}

#[test]
fn optional_grant_is_single_use_and_bound_to_the_reviewed_inventory() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let input = dir.path().join("web.json");
    std::fs::write(
        &input,
        include_bytes!("../../../../../docs/extensions/examples/web-shots.json"),
    )
    .unwrap();
    let mut m = Manager::from_path(path.clone(), AppUiLocale::EnUs).unwrap();
    pick(&mut m, &input);
    let send = |m: &mut Manager, intent| {
        m.handle(&request(m.token, intent), &NoopPlatformService).unwrap();
        assert!(m.diagnostic.is_empty(), "{}", m.diagnostic);
    };
    send(&mut m, Intent::Confirm);
    let id = "studio.web-shots";
    let has_import =
        || super::super::current().unwrap().plans.contains_key("studio.web-shots#apply");
    for confirm in [false, true] {
        send(&mut m, Intent::Permissions(id.into()));
        send(&mut m, Intent::Grant(Permission::Metadata));
        assert!(!has_import());
        let ticket = request(m.token, Intent::Confirm);
        send(
            &mut m,
            if confirm {
                Intent::Confirm
            } else {
                Intent::Cancel
            },
        );
        assert_eq!(has_import(), confirm);
        assert!(m.handle(&ticket, &NoopPlatformService).is_err());
    }
    send(&mut m, Intent::Permissions(id.into()));
    send(&mut m, Intent::Revoke(Some(Permission::Metadata)));
    send(&mut m, Intent::Confirm);
    assert!(!has_import());
    assert!(super::super::current().unwrap().plans.contains_key("studio.web-shots#halve"));
    send(&mut m, Intent::Permissions(id.into()));
    send(&mut m, Intent::Grant(Permission::Metadata));
    super::super::cli::manage(&path, &["disable".into(), id.into()]).unwrap();
    m.handle(&request(m.token, Intent::Confirm), &NoopPlatformService).unwrap();
    assert!(m.diagnostic.contains("inventory changed"));
    let inventory = storage::load(&path).unwrap();
    let item = inventory.find(id).unwrap();
    assert!(!item.enabled && !item.allow_metadata);
    super::super::ACTIVE.with(|slot| slot.take());
}

const WEB_ID: &str = "studio.web-shots";

fn send_access(m: &mut Manager, intent: Intent) {
    m.handle(&request(m.token, intent), &NoopPlatformService).unwrap();
    settle(m);
    assert!(m.diagnostic.is_empty(), "{}", m.diagnostic);
}

fn stage_access(m: &mut Manager, change: Temporary) {
    send_access(m, Intent::Permissions(WEB_ID.into()));
    send_access(m, Intent::Temporary(change));
    assert!(matches!(m.page, Page::Review(_)));
}

pub(in crate::app_ui::extensions) fn temporary_selection(path: &Path, allow: bool) {
    let mut manager = Manager::from_path(path.to_owned(), AppUiLocale::ZhCn).unwrap();
    stage_access(
        &mut manager,
        if allow {
            Temporary::Grant(Permission::Selection)
        } else {
            Temporary::Revoke(Some(Permission::Selection))
        },
    );
    send_access(&mut manager, Intent::Confirm);
}

pub(in crate::app_ui::extensions) fn project_selection(
    path: &Path,
    session: super::super::AuthoringSessionId,
) {
    let mut manager =
        Manager::in_session(path.to_owned(), AppUiLocale::EnUs, Some(session)).unwrap();
    stage_access(&mut manager, Temporary::Project(Permission::Selection));
    send_access(&mut manager, Intent::Confirm);
}

fn web_manager(path: &Path) -> Manager {
    let mut p: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../docs/extensions/examples/web-shots.json"
    ))
    .unwrap();
    p["optional_permissions"] = serde_json::json!(["selection", "metadata"]);
    let package = path.with_extension("package");
    std::fs::write(&package, serde_json::to_vec(&p).unwrap()).unwrap();
    let mut m = Manager::from_path(path.to_owned(), AppUiLocale::EnUs).unwrap();
    pick(&mut m, &package);
    send_access(&mut m, Intent::Confirm);
    m
}

#[test]
fn temporary_scope_survives_reopening_but_never_serialization_or_publication() {
    use super::super::{current, Invocation, ACTIVE};
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let mut m = web_manager(&path);
    let original = std::fs::read(&path).unwrap();
    let grant = Temporary::Grant(Permission::Metadata);
    stage_access(&mut m, grant);
    let ticket = request(m.token, Intent::Confirm);
    send_access(&mut m, Intent::Cancel);
    assert!(m.handle(&ticket, &NoopPlatformService).is_err());
    assert!(!current().unwrap().inventory.has_temporary());
    stage_access(&mut m, grant);
    send_access(&mut m, Intent::Confirm);
    temporary_selection(&path, true);
    let mut m = Manager::from_path(path.clone(), AppUiLocale::EnUs).unwrap();
    let active = current().unwrap();
    let item = active.active_package(WEB_ID).unwrap();
    assert!(item.temporary(Permission::Selection) && item.temporary(Permission::Metadata));
    assert!(active.plans.contains_key("studio.web-shots#apply"));
    assert!(!m.inventory.inventory.has_temporary());
    assert!(storage::publish(&path, m.inventory.source, &active).is_err());
    assert!(storage::prepare(&active.inventory, Change::Remove(WEB_ID.into())).is_err());
    let mut encoded = serde_json::to_value(&active.inventory).unwrap();
    assert_eq!(
        encoded,
        serde_json::from_slice::<serde_json::Value>(&original).unwrap()
    );
    encoded["packages"][0]["temporary"] = serde_json::json!(["selection"]);
    assert!(serde_json::from_value::<super::super::Inventory>(encoded).is_err());

    let state = crate::app::AppState::new();
    let Action::Custom { payload, .. } =
        active.action(&state, "studio.web-shots#apply".into(), None)
    else {
        panic!()
    };
    let call: Invocation = serde_json::from_value(payload).unwrap();
    assert!(call.check(&state, None).is_ok());
    stage_access(&mut m, Temporary::Revoke(Some(Permission::Metadata)));
    send_access(&mut m, Intent::Confirm);
    assert!(call.check(&state, None).is_err());
    assert!(!current().unwrap().plans.contains_key("studio.web-shots#apply"));
    assert!(current().unwrap().active_package(WEB_ID).unwrap().has(Permission::Selection));
    stage_access(&mut m, Temporary::Revoke(None));
    send_access(&mut m, Intent::Confirm);
    assert!(!current().unwrap().inventory.has_temporary());
    assert_eq!(std::fs::read(&path).unwrap(), original);

    stage_access(&mut m, grant);
    send_access(&mut m, Intent::Confirm);
    send_access(&mut m, Intent::Refresh);
    assert!(!current().unwrap().inventory.has_temporary());
    stage_access(&mut m, grant);
    send_access(&mut m, Intent::Confirm);
    send_access(&mut m, Intent::Permissions(WEB_ID.into()));
    send_access(&mut m, Intent::Grant(Permission::Selection));
    send_access(&mut m, Intent::Confirm);
    assert!(!current().unwrap().inventory.has_temporary());
    assert!(!current().unwrap().plans.contains_key("studio.web-shots#apply"));
    let stored = storage::load(&path).unwrap();
    let item = stored.find(WEB_ID).unwrap();
    assert!(item.has(Permission::Selection) && !item.has(Permission::Metadata));
    ACTIVE.with(|slot| slot.take());
}

#[test]
fn temporary_review_cannot_outlive_a_fault_or_race_a_saved_change() {
    use super::super::{cli, current, fault, ACTIVE};
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let mut m = web_manager(&path);
    for p in [Permission::Edit, Permission::Language, Permission::Compute] {
        send_access(&mut m, Intent::Permissions(WEB_ID.into()));
        assert!(m.apply(Intent::Temporary(Temporary::Grant(p)), &NoopPlatformService).is_err());
        send_access(&mut m, Intent::Cancel);
    }
    let grant = Temporary::Grant(Permission::Metadata);
    stage_access(&mut m, grant);
    send_access(&mut m, Intent::Confirm);
    stage_access(&mut m, Temporary::Grant(Permission::Selection));
    let state = crate::app::AppState::new();
    let Action::Custom { payload, .. } =
        current().unwrap().action(&state, "studio.web-shots#apply".into(), None)
    else {
        panic!()
    };
    let call = serde_json::from_value(payload).unwrap();
    fault::suspend(&call, Uuid::new_v4(), fault::Code::WorkerExited).unwrap();
    m.handle(&request(m.token, Intent::Confirm), &NoopPlatformService).unwrap();
    assert!(m.diagnostic.contains("expired"));
    assert!(!current().unwrap().inventory.has_temporary());
    assert!(current().unwrap().active_package(WEB_ID).is_none());

    send_access(&mut m, Intent::Refresh);
    stage_access(&mut m, grant);
    cli::manage(&path, &["disable".into(), WEB_ID.into()]).unwrap();
    m.handle(&request(m.token, Intent::Confirm), &NoopPlatformService).unwrap();
    assert!(m.diagnostic.contains("inventory changed"));
    assert!(!current().unwrap().inventory.has_temporary());
    assert!(!storage::load(&path).unwrap().find(WEB_ID).unwrap().enabled);
    ACTIVE.with(|slot| slot.take());
}

#[test]
fn open_project_access_expires_before_a_new_session_can_use_it() {
    use super::super::{current, end_expired_access, AppState, Invocation, ACTIVE};
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let mut m = web_manager(&path);
    let original = std::fs::read(&path).unwrap();
    send_access(&mut m, Intent::Permissions(WEB_ID.into()));
    let grant = Temporary::Project(Permission::Selection);
    assert!(m.review_temporary(WEB_ID.into(), grant).is_err());

    let sequence = mondrian_timeline::Sequence::new("same sequence");
    let open = || {
        let mut state = AppState::new();
        state.test_set_sequence(Some(sequence.clone()));
        state
    };
    let state = open();
    let reopened = open();
    let session = state.authoring_session_id().expect("editing session");
    assert_ne!(Some(session), reopened.authoring_session_id());
    let manager = || Manager::in_session(path.clone(), AppUiLocale::ZhCn, Some(session)).unwrap();
    let mut m = manager();
    stage_access(&mut m, Temporary::Grant(Permission::Metadata));
    send_access(&mut m, Intent::Confirm);
    stage_access(&mut m, grant);
    send_access(&mut m, Intent::Confirm);
    let m = manager();
    assert!(m.applies_to(&state));
    assert!(!m.applies_to(&reopened));
    let snapshot = current().unwrap();
    let key = "studio.web-shots#halve";
    let import = "studio.web-shots#apply";
    let request = |app: &AppState| -> Invocation {
        let Action::Custom { payload, .. } = snapshot.action(app, key.into(), None) else {
            panic!()
        };
        serde_json::from_value(payload).unwrap()
    };
    assert!(snapshot.plans.contains_key(key));
    assert!(snapshot.plans.contains_key(import));
    let blocked = |s: &Snapshot| {
        let item = s.active_package(WEB_ID).unwrap();
        s.plans
            .blocked(&item.package)
            .map(|(id, permissions)| (id.to_owned(), permissions.to_vec()))
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    assert!(blocked(&snapshot).is_empty());
    let saved = blocked(&m.inventory);
    assert_eq!(saved["halve"], [Permission::Selection]);
    assert_eq!(saved["apply"], [Permission::Metadata]);
    let owner = snapshot.active_package(WEB_ID).unwrap();
    assert!(owner.may_read_selection(&state));
    assert!(!owner.may_read_selection(&reopened));
    assert!(!end_expired_access(&state));
    let pending = request(&state);
    assert!(pending.check(&state, None).is_ok());
    // A newly bound shortcut in the gap before UI refresh is also denied.
    assert!(request(&reopened).check(&reopened, None).is_err());
    assert!(end_expired_access(&reopened));
    assert!(!end_expired_access(&reopened));
    assert!(pending.check(&state, None).is_err());
    let active = current().unwrap();
    assert!(!active.plans.contains_key(key));
    assert!(active.plans.contains_key(import));
    let missing = blocked(&active);
    assert_eq!(missing["halve"], [Permission::Selection]);
    assert!(!missing.contains_key("apply"));
    let item = active.active_package(WEB_ID).unwrap();
    assert!(!item.has(Permission::Selection));
    assert!(item.temporary(Permission::Metadata));
    assert_eq!(std::fs::read(&path).unwrap(), original);
    ACTIVE.with(|slot| slot.take());
}

fn signed_manifest(text: &str) -> serde_json::Value {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use ed25519_dalek::{Signer, SigningKey};
    let key = SigningKey::from_bytes(&[42; 32]);
    let signature = key.sign(&[b"mondrian.extension.v1\0".as_slice(), text.as_bytes()].concat());
    serde_json::json!({
        "publisher": STANDARD.encode(key.verifying_key().to_bytes()),
        "ed25519": STANDARD.encode(signature.to_bytes()),
        "manifest": text
    })
}

#[test]
fn reviewed_signer_and_manifest_survive_picker_replacement_but_not_inventory_races() {
    use std::fs;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let file = dir.path().join("tool.json");
    let signed = signed_manifest(std::str::from_utf8(SHOT).unwrap());
    let publisher = signed["publisher"].as_str().unwrap().to_owned();
    fs::write(&file, signed.to_string()).unwrap();
    let mut m = Manager::from_path(path.clone(), AppUiLocale::EnUs).unwrap();
    pick(&mut m, &file);
    let Page::Review(review) = &m.page else {
        panic!("expected reviewed package")
    };
    let id = review.id.clone();
    let item = review.next.inventory.find(&id).unwrap();
    assert!(m.publisher_label(item.package.publisher()).contains(&publisher));
    let mut rows = Vec::new();
    m.identity(&review.next, &id, &mut rows);
    let identity = FlexContainer::column(rows);
    let measure = |width| {
        use mondrian_ui_core::types::{LayoutConstraint, Size};
        identity.measure(LayoutConstraint {
            min: Size::new(0., 0.),
            max: Size::new(width, 1024.),
        })
    };
    let wide = measure(2048.);
    assert!(measure(wide.width * 0.5).height > wide.height);
    fs::write(&file, SHOT).unwrap();
    send_access(&mut m, Intent::Confirm);
    assert_eq!(
        storage::load(&path).unwrap().find(&id).unwrap().package.publisher(),
        Some(publisher.as_str())
    );
    let (same, recovery) = read_inventory(&path).unwrap();
    assert!(recovery.is_none());
    assert_ne!(same.token, m.inventory.token);
    let original = &*m.inventory.inventory.find(&id).unwrap().package;
    assert!(std::ptr::eq(
        original,
        &*same.inventory.find(&id).unwrap().package
    ));
    send_access(&mut m, Intent::Enable(id.clone(), false));
    let mut replaced = fs::read(&path).unwrap();
    replaced.push(b'\n');
    fs::write(&path, &replaced).unwrap();
    m.handle(&request(m.token, Intent::Confirm), &NoopPlatformService).unwrap();
    assert!(
        m.diagnostic.contains("inventory changed"),
        "{}",
        m.diagnostic
    );
    assert_eq!(fs::read(&path).unwrap(), replaced);
    let (fresh, recovery) = read_inventory(&path).unwrap();
    assert!(recovery.is_none());
    assert!(!std::ptr::eq(
        &*same.inventory.find(&id).unwrap().package,
        &*fresh.inventory.find(&id).unwrap().package
    ));
    let mut corrupt: serde_json::Value = serde_json::from_slice(&replaced).unwrap();
    corrupt["packages"][0]["package"]["manifest"] = serde_json::json!("{}");
    fs::write(&path, corrupt.to_string()).unwrap();
    let (empty, recovery) = read_inventory(&path).unwrap();
    assert!(recovery.is_some());
    assert_only_bundled(&empty);
    super::super::activate(empty);
    // A recovery projection also carries the latest disk hash.
    assert!(read_inventory(&path).unwrap().1.is_some());
    super::super::ACTIVE.with(|slot| slot.take());
}

#[test]
#[ignore = "paired inventory read timings with 32 signed extensions and rollback versions"]
fn signed_inventory_reopen_cost() {
    use std::{fs, time::Instant};
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let mut inventory = super::super::Inventory::default();
    let mut tool: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../../docs/extensions/examples/review-tools.json"
    ))
    .unwrap();
    tool["translations"] = serde_json::json!([]);
    for i in 0..32 {
        tool["id"] = format!("studio.tool-{i}").into();
        let mut revision = |number: u32| {
            tool["revision"] = number.into();
            serde_json::from_value(signed_manifest(&tool.to_string())).unwrap()
        };
        let mut item = Installed::proposed(revision(2), true);
        item.previous = Some(revision(1));
        inventory.packages.push(item);
    }
    fs::write(&path, serde_json::to_vec(&inventory).unwrap()).unwrap();
    let (base, recovery) = storage::inspect(&path, None).unwrap();
    assert!(recovery.is_none());
    let mut elapsed = [Vec::new(), Vec::new()];
    for round in 0..6 {
        for i in [round % 2, 1 - round % 2] {
            let start = Instant::now();
            let (snapshot, recovery) = storage::inspect(&path, (i == 1).then_some(&base)).unwrap();
            let duration = start.elapsed();
            assert!(recovery.is_none());
            assert_ne!(snapshot.token, base.token);
            assert_eq!(
                snapshot.plans.keys().collect::<Vec<_>>(),
                base.plans.keys().collect::<Vec<_>>()
            );
            for (old, new) in base.inventory.packages.iter().zip(&snapshot.inventory.packages) {
                assert_eq!(std::ptr::eq(&*old.package, &*new.package), i == 1);
                assert_eq!(
                    std::ptr::eq(
                        old.previous.as_deref().unwrap(),
                        new.previous.as_deref().unwrap()
                    ),
                    i == 1
                );
            }
            if round != 0 {
                elapsed[i].push(duration);
            }
        }
    }
    for (op, mut samples) in ["full", "reopen"].into_iter().zip(elapsed) {
        samples.sort_unstable();
        println!("{op} median {:?}", samples[samples.len() / 2]);
    }
}

#[test]
fn native_provider_registration_binds_review_to_signed_revision_without_launch() {
    use crate::app_ui::extensions::cli;
    use serde_json::{json, Value};
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let source = dir.path().join("provider.json");
    let file = source.to_str().unwrap();
    let id = "studio.runtime";
    let target = json!({
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "blake3": blake3::hash(b"uninstalled worker").to_hex().to_string()
    });
    let mut manifest = json!({
        "id": id, "api": 1, "revision": 1,
        "runtime_provider": {"service": "web-ui", "protocols": [7, 2], "workers": [target]}
    });
    let run = |args: &[&str]| {
        cli::manage(
            &path,
            &args.iter().map(std::ffi::OsString::from).collect::<Vec<_>>(),
        )
    };
    let inspect =
        |op: &str, arg: &str| -> Value { serde_json::from_str(&run(&[op, arg]).unwrap()).unwrap() };
    let write = |v: &Value| std::fs::write(&source, v.to_string()).unwrap();
    let signed = signed_manifest(&manifest.to_string());
    let pin = format!("--publisher={}", signed["publisher"].as_str().unwrap());
    let allow = "--allow-provide-runtime";

    write(&manifest);
    assert!(run(&["check", file]).is_err());
    for (key, value) in [
        ("official", json!(true)),
        ("path", json!("worker")),
        ("protocols", json!([1, 1])),
        ("workers", json!([target, target])),
        (
            "workers",
            json!([{"os":"linux","arch":"x86_64","blake3":"invalid"}]),
        ),
    ] {
        let mut invalid = manifest.clone();
        invalid["runtime_provider"][key] = value;
        write(&signed_manifest(&invalid.to_string()));
        assert!(run(&["check", file]).is_err(), "{key}");
    }
    let mut optional = manifest.clone();
    optional["optional_permissions"] = json!(["provide-runtime"]);
    write(&signed_manifest(&optional.to_string()));
    assert!(run(&["check", file]).is_err());

    write(&signed);
    let candidate = inspect("check", file);
    assert_eq!(candidate["permissions"], json!(["provide-runtime"]));
    assert_eq!(candidate["runtime_provider"]["protocol"], 2);
    assert_eq!(candidate["runtime_provider"]["worker"], target);
    assert_eq!(candidate["runtime_provider"]["launch"], "ready_to_launch");
    assert!(run(&["install", file, &pin]).is_err());
    assert!(run(&["install", file, allow]).is_err());
    assert!(run(&["install", file, &pin, "--allow-compute"]).is_err());
    assert!(!path.exists());
    let mut manager = Manager::from_path(path.clone(), AppUiLocale::EnUs).unwrap();
    pick(&mut manager, &source);
    assert!(matches!(manager.page, Page::Review(_)));
    assert!(!path.exists());
    send_access(&mut manager, Intent::Confirm);
    let access = inspect("access", id);
    assert_eq!(access["granted"], json!(["provide-runtime"]));
    assert_eq!(access["runtime_provider"], candidate["runtime_provider"]);
    let mut stale = storage::load(&path).unwrap();
    let mut replacement = manifest.clone();
    replacement["runtime_provider"]["service"] = json!("different");
    stale.packages[0].package =
        serde_json::from_value(signed_manifest(&replacement.to_string())).unwrap();
    assert!(
        Snapshot::compile(stale).is_err(),
        "approval must not transfer"
    );
    write(&signed_manifest(&replacement.to_string()));
    assert!(
        run(&["install", file, &pin, allow]).is_err(),
        "same revision cannot replace reviewed bytes"
    );

    run(&["disable", id]).unwrap();
    run(&["enable", id]).unwrap();
    run(&["revoke", id, "provide-runtime"]).unwrap();
    assert!(run(&["enable", id]).is_err());
    assert_eq!(inspect("access", id)["enabled"], false);
    run(&["enable", id, allow]).unwrap();

    manifest["revision"] = json!(2);
    manifest["runtime_provider"]["protocols"] = json!([1]);
    write(&signed_manifest(&manifest.to_string()));
    assert_eq!(
        inspect("check", file)["runtime_provider"]["launch"],
        "unsupported_protocol"
    );
    manifest["runtime_provider"]["protocols"] = json!([2]);
    manifest["runtime_provider"]["workers"][0]["os"] = json!("other");
    write(&signed_manifest(&manifest.to_string()));
    assert_eq!(
        inspect("check", file)["runtime_provider"]["launch"],
        "unsupported_target"
    );
    assert!(run(&["install", file, &pin]).is_err());
    assert_eq!(inspect("access", id)["revision"], 1);
    run(&["install", file, &pin, allow]).unwrap();
    assert!(run(&["rollback", id]).is_err());
    run(&["rollback", id, allow]).unwrap();
    assert_eq!(
        inspect("access", id)["runtime_provider"],
        candidate["runtime_provider"]
    );
    super::super::ACTIVE.with(|slot| slot.take());
}

#[test]
fn provider_review_resolves_installed_windows_against_the_candidate_even_on_removal() {
    use serde_json::{json, Value};
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let source = dir.path().join("package.json");
    let mut m = Manager::from_path(path.clone(), AppUiLocale::ZhCn).unwrap();
    let id = "studio.runtime";
    let signed = signed_manifest(
        &json!({
            "id":id, "api":1, "revision":1, "runtime_provider":{
                "service":"web-ui","protocols":[2],"workers":[{
                    "os":std::env::consts::OS,"arch":std::env::consts::ARCH,
                    "blake3":blake3::hash(b"metadata only").to_hex().to_string()
                }]
            }
        })
        .to_string(),
    );
    let mut guest: Value = serde_json::from_str(include_str!(
        "../../../../../docs/extensions/examples/web-shots.json"
    ))
    .unwrap();
    let mut other = guest["windows"][0].clone();
    other["id"] = json!("other");
    other["provider"] = json!({"id":"someone.else","minimum":1,"publisher":signed["publisher"]});
    guest["windows"].as_array_mut().unwrap().push(other);
    guest["windows"][0]["provider"] = json!({"id":id,"minimum":1,"publisher":signed["publisher"]});
    guest["windows"][0]["web"]["reads"] =
        json!(["track_kind", "track_locked", "duration", "opacity"]);
    std::fs::write(&source, guest.to_string()).unwrap();
    pick(&mut m, &source);
    send_access(&mut m, Intent::Confirm);

    let check = |m: &Manager, reason: &str, enabled: bool| {
        let Page::Review(review) = &m.page else {
            panic!("expected review")
        };
        let lines = m.runtime_review(&review.next, id);
        let line = lines.iter().find(|s| s.contains("studio.web-shots#shots")).unwrap();
        for label in [
            reason,
            "extension-track-kind-field",
            "extension-track-locked-field",
            "extension-duration",
            "extension-opacity",
            if enabled {
                "extension-on"
            } else {
                "extension-off"
            },
        ] {
            let localized = m.labels.text(label);
            assert_ne!(localized, label);
            assert!(line.contains(&localized), "{line}");
        }
        assert!(!lines.iter().any(|s| s.contains("#other")));
    };
    std::fs::write(&source, signed.to_string()).unwrap();
    pick(&mut m, &source);
    check(&m, "extension-runtime-ready-to-launch", true);
    assert!(m.inventory.inventory.find(id).is_none());
    send_access(&mut m, Intent::Confirm);
    send_access(&mut m, Intent::Remove(id.into()));
    check(&m, "extension-runtime-missing", true);
    send_access(&mut m, Intent::Cancel);
    assert!(m.inventory.inventory.find(id).is_some());
    send_access(&mut m, Intent::Enable(WEB_ID.into(), false));
    send_access(&mut m, Intent::Confirm);
    send_access(&mut m, Intent::Remove(id.into()));
    check(&m, "extension-runtime-missing", false);
    send_access(&mut m, Intent::Confirm);
    let stored = storage::load(&path).unwrap();
    assert!(stored.find(id).is_none());
    assert!(!stored.find(WEB_ID).unwrap().enabled);
    super::super::ACTIVE.with(|slot| slot.take());
}

#[test]
fn worker_image_import_from_manager_preserves_grants_and_rejects_stale_review() {
    use serde_json::json;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let source = dir.path().join("package.json");
    let file = dir.path().join("worker");
    let image = b"worker fixture";
    let id = "studio.runtime";
    let signed = signed_manifest(
        &json!({
            "id":id, "api":1, "revision":1,
            "runtime_provider":{
                "service":"web-ui","protocols":[2],"workers":[{
                    "os":std::env::consts::OS,"arch":std::env::consts::ARCH,
                    "blake3":blake3::hash(image).to_string()
                }]
            }
        })
        .to_string(),
    );
    std::fs::write(&source, signed.to_string()).unwrap();
    let mut m = Manager::from_path(path.clone(), AppUiLocale::EnUs).unwrap();
    pick(&mut m, &source);
    send_access(&mut m, Intent::Confirm);
    let original = std::fs::read(&path).unwrap();
    std::fs::write(&file, image).unwrap();
    m.stage_worker(id, file.clone()).unwrap();
    assert!(m.busy());
    settle(&mut m);
    assert!(m.diagnostic.is_empty(), "{}", m.diagnostic);
    assert_eq!(std::fs::read(&path).unwrap(), original);
    let worker = m.worker_for(id).unwrap();
    assert_eq!(
        super::super::runtime_images::stored_bytes(&path, worker).unwrap(),
        Some(image.len() as u64)
    );

    let (inventory, source) = storage::load_base(&path).unwrap();
    let next = storage::prepare(&inventory, Change::Remove(id.into())).unwrap();
    storage::publish(&path, source, &next).unwrap();
    m.stage_worker(id, file).unwrap();
    settle(&mut m);
    assert!(m.diagnostic.contains("inventory changed"));
    assert!(
        super::super::runtime_images::stored_bytes(&path, m.worker_for(id).unwrap())
            .unwrap()
            .is_none()
    );
    super::super::ACTIVE.with(|slot| slot.take());
}

#[test]
fn official_web_runtime_review_publishes_through_the_package_inventory() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let file = dir.path().join("guest.json");
    std::fs::write(
        &file,
        include_str!("../../../../../docs/extensions/examples/web-shots.json"),
    )
    .unwrap();
    let mut manager = Manager::from_path(path.clone(), AppUiLocale::EnUs).unwrap();
    pick(&mut manager, &file);
    send_access(&mut manager, Intent::Confirm);
    let original = storage::load(&path).unwrap().publication;
    send_access(&mut manager, Intent::OfficialWeb(false));
    let Page::Review(review) = &manager.page else {
        panic!("official runtime change requires review");
    };
    assert_eq!(review.id, super::super::provider::OFFICIAL_WEB_ID);
    assert!(review.next.inventory.web_runtime.disabled);
    assert!(!storage::load(&path).unwrap().web_runtime.disabled);
    let lines = manager.runtime_review(&review.next, &review.id);
    assert!(
        lines.iter().any(|line| line.contains("studio.web-shots#shots")
            && line.contains(&manager.labels.text("extension-off")))
    );
    let approval = request(manager.token, Intent::Confirm);
    manager.handle(&approval, &NoopPlatformService).unwrap();
    assert!(manager.diagnostic.is_empty());
    let disabled = storage::load(&path).unwrap();
    assert!(disabled.web_runtime.disabled);
    assert_ne!(disabled.publication, original);
    assert!(disabled.find("studio.web-shots").unwrap().enabled);
    send_access(&mut manager, Intent::OfficialWeb(true));
    send_access(&mut manager, Intent::Confirm);
    let enabled = storage::load(&path).unwrap();
    assert!(!enabled.web_runtime.disabled);
    assert_ne!(enabled.publication, disabled.publication);
    assert!(manager.handle(&approval, &NoopPlatformService).is_err());
    super::super::ACTIVE.with(|slot| slot.take());
}

#[cfg(windows)]
#[test]
#[ignore = "requires the actual official Web runtime archive"]
fn official_web_archive_import_uses_manager_file_task_and_recovers_owned_staging() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let archive = std::env::var_os("MONDRIAN_WEB_ARCHIVE")
        .expect("set the verified official Web ZIP fixture");
    let info = super::super::provider::official_web_deployment(
        &path,
        &super::super::manifest::OfficialWebSettings::default(),
    );
    let offer = info.selected_offer().unwrap();
    let root = dir.path().join("runtime-web");
    let stale = root.join(format!(
        ".stage-electron-{}-{}-AbCdEf123456",
        offer.version, offer.arch
    ));
    std::fs::create_dir_all(&stale).unwrap();
    std::fs::write(stale.join("partial"), b"staged").unwrap();
    std::fs::write(root.join("keep.txt"), b"unrelated").unwrap();
    let mut manager = Manager::from_path(path.clone(), AppUiLocale::EnUs).unwrap();
    manager
        .stage_official_web(offer.version.to_owned(), PathBuf::from(archive))
        .unwrap();
    let wait = |manager: &mut Manager| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        while manager.busy() {
            assert!(
                std::time::Instant::now() < deadline,
                "official runtime operation stalled"
            );
            if !manager.poll() {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        assert!(manager.diagnostic.is_empty(), "{}", manager.diagnostic);
    };
    wait(&mut manager);
    assert!(super::super::official_web_windows::installed(
        &path,
        Some(offer.version)
    ));
    assert!(!stale.exists());
    assert_eq!(std::fs::read(root.join("keep.txt")).unwrap(), b"unrelated");
    assert!(
        !path.exists(),
        "artifact import must not change guest inventory"
    );
    let download_stage = root.join(format!(
        ".download-electron-{}-{}-AbCdEf123456",
        offer.version, offer.arch
    ));
    std::fs::create_dir(&download_stage).unwrap();
    send_access(
        &mut manager,
        Intent::OfficialWebDownload(offer.version.to_owned()),
    );
    wait(&mut manager);
    assert!(!download_stage.exists());
    assert!(!path.exists(), "downloading cannot grant new permissions");
    let rollback = std::env::var_os("MONDRIAN_WEB_ROLLBACK_ARCHIVE")
        .expect("set the verified retained official Web ZIP fixture");
    let alternate = info.releases.iter().find(|r| r.version != offer.version).unwrap();
    manager
        .stage_official_web(alternate.version.to_owned(), PathBuf::from(rollback))
        .unwrap();
    wait(&mut manager);
    assert!(!path.exists());
    send_access(
        &mut manager,
        Intent::OfficialWebSelect(alternate.version.to_owned()),
    );
    wait(&mut manager);
    assert!(!path.exists(), "checking another release is not consent");
    send_access(&mut manager, Intent::Confirm);
    assert_eq!(
        storage::load(&path).unwrap().web_runtime.selected.as_deref(),
        Some(alternate.version)
    );
    send_access(&mut manager, Intent::OfficialWebRollback);
    wait(&mut manager);
    send_access(&mut manager, Intent::Confirm);
    assert_eq!(
        storage::load(&path).unwrap().web_runtime.selected.as_deref(),
        Some(offer.version)
    );
    send_access(
        &mut manager,
        Intent::OfficialWebRemove(alternate.version.to_owned()),
    );
    send_access(&mut manager, Intent::Confirm);
    wait(&mut manager);
    assert!(!super::super::official_web_windows::installed(
        &path,
        Some(alternate.version)
    ));
    assert!(super::super::official_web_windows::installed(
        &path,
        Some(offer.version)
    ));
    assert!(storage::load(&path).unwrap().web_runtime.previous.is_none());
    assert_eq!(std::fs::read(root.join("keep.txt")).unwrap(), b"unrelated");
    super::super::ACTIVE.with(|slot| slot.take());
}

#[test]
fn download_progress_updates_in_place_and_cancel_retires_the_task() {
    use std::sync::mpsc;
    use std::time::Duration;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let home = tempfile::tempdir().unwrap();
    let mut m = Manager::from_path(home.path().join("inventory"), AppUiLocale::EnUs).unwrap();
    let loaded = Arc::new(AtomicU64::new(0));
    let (finished, rx) = mpsc::channel();
    let (started, entered) = mpsc::channel();
    let pending = Pending::start(&super::super::admission::FILES, move |stop| {
        let _ = started.send(());
        while !stop.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(2));
        }
        let _ = finished.send(());
        Ok(0u64)
    })
    .unwrap();
    entered.recv_timeout(Duration::from_secs(2)).unwrap();
    m.page = Page::StagingArtifact(
        pending,
        "extension-web-downloading",
        Some(DownloadProgress {
            loaded: loaded.clone(),
            total: 1000,
            shown: 0,
            label: None,
        }),
    );
    m.rebuild();
    let original = m.token;
    let Page::StagingArtifact(_, _, Some(progress)) = &m.page else {
        panic!("missing progress");
    };
    let id = progress.label.unwrap();
    loaded.store(500, Ordering::Relaxed);
    assert!(m.poll());
    assert_eq!(m.token, original);
    let node = WidgetTreeView::new(&mut m.view).get(id).unwrap().accessibility().unwrap();
    assert!(node.name.unwrap().starts_with("50%"));
    assert!(!m.poll());
    m.handle(&request(original, Intent::Cancel), &NoopPlatformService).unwrap();
    assert!(!m.busy());
    rx.recv_timeout(Duration::from_secs(2)).unwrap();
    super::super::ACTIVE.with(|slot| slot.take());
}
