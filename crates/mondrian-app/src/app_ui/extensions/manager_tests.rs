use super::*;
use mondrian_platform::NoopPlatformService;
use mondrian_ui_core::{
    types::{Point, Rect},
    Widget,
};
const SHOT: &[u8] = include_bytes!("../../../../../docs/extensions/examples/shot-panel.json");

#[test]
fn recovery_requires_the_reviewed_invalid_bytes_and_never_overwrites_a_backup() {
    use std::fs;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let original = b"broken inventory";
    fs::write(&path, original).unwrap();
    let mut m = Manager::from_path(path.clone(), AppUiLocale::EnUs).unwrap();
    let first = m.recovery.as_ref().unwrap().backup().to_owned();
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
    let occupied = m.recovery.as_ref().unwrap().backup().to_owned();
    fs::write(&occupied, b"keep").unwrap();
    m.handle(&request(m.token, Intent::Recover), &NoopPlatformService).unwrap();
    assert!(!m.diagnostic.is_empty());
    assert_eq!(fs::read(&path).unwrap(), replacement);
    assert_eq!(fs::read(&occupied).unwrap(), b"keep");
    m.handle(&request(m.token, Intent::Refresh), &NoopPlatformService).unwrap();
    let backup = m.recovery.as_ref().unwrap().backup().to_owned();
    let reset = request(m.token, Intent::Recover);
    m.handle(&reset, &NoopPlatformService).unwrap();
    assert!(m.diagnostic.is_empty(), "{}", m.diagnostic);
    assert!(m.recovery.is_none());
    assert_eq!(fs::read(&backup).unwrap(), replacement);
    assert!(storage::load(&path).unwrap().packages.is_empty());
    assert!(m.handle(&reset, &NoopPlatformService).is_err());
    assert!(m.apply(Intent::Recover, &NoopPlatformService).is_err());

    let input = dir.path().join("shot.json");
    fs::write(&input, SHOT).unwrap();
    m.pick(&input).unwrap();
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
    m.pick(&input).unwrap();
    m.apply(Intent::Confirm, &NoopPlatformService).unwrap();
    let old = super::super::current().unwrap();
    assert!(!old.plans.is_empty());
    let mut bad = storage::load(&path).unwrap();
    bad.packages[0].allow_edit = false;
    fs::write(&path, serde_json::to_vec(&bad).unwrap()).unwrap();
    m.apply(Intent::Refresh, &NoopPlatformService).unwrap();
    assert!(m.recovery.is_some());
    let next = super::super::current().unwrap();
    assert_ne!(old.token, next.token);
    assert!(next.plans.is_empty());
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
    m.pick(&input).unwrap();
    assert!(!path.exists());
    assert!(m.pending.as_ref().unwrap().next.inventory.packages[0].allow_edit);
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
    assert_eq!(m.query, "shot");
    m.handle(
        &request(m.token, Intent::Remove("studio.shots".into())),
        &NoopPlatformService,
    )
    .unwrap();
    storage::manage(&path, &["disable".into(), "studio.shots".into()]).unwrap();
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
            manager.pick(&input).unwrap();
            manager.rebuild();
        }
        for bounds in [
            Rect::new(0., 0., 1600., 900.),
            Rect::new(0., 0., 550., 340.),
        ] {
            manager.view.layout(bounds);
            let content = manager.view.surface.content_rect(manager.view.surface.card_rect(bounds));
            let bottom = Point::new(content.x + 5., content.y + content.height - 4.);
            assert!(manager.view.footer.hit_test(bottom));
            assert!(!manager.view.list.hit_test(bottom));
        }
    }
    super::super::ACTIVE.with(|slot| slot.take());
}
