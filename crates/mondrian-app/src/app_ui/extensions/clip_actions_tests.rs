use super::*;
use crate::app_ui::panels::{inspector_panel, InspectorPanelModel};
use mondrian_core::TimelineTime;

const SHOT: &str = include_str!("../../../../../docs/extensions/examples/shot-panel.json");
const FILE: &str = include_str!("../../../../../docs/extensions/examples/shot-data.json");

#[test]
fn inspector_uses_the_broker_for_builtin_and_selected_actions() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let (state, target) = selected_clip_state();
    let labels = Localizer::new(AppUiLocale::ZhCn).unwrap();
    let buttons = |state: &AppState| {
        let model = InspectorPanelModel::from_app_state(state, &labels);
        let mut panel = inspector_panel(&model, &labels);
        panel.layout(Rect::new(0., 0., 330., 900.));
        model.clip_actions.unwrap()
    };
    let (mut host, pending) = (
        AppUiHost::new_with_preferences_path(
            state,
            AppUiPreferences::default(),
            dir.path().join("prefs"),
        ),
        PendingUiActions::default(),
    );
    let run = |host: &mut AppUiHost, action| {
        pending.push(action);
        host.drain_pending_actions(
            &pending,
            Rect::new(0., 0., 1200., 760.),
            &NoopPlatformService,
        );
    };
    let read = |host: &AppUiHost| {
        let state = host.app_state();
        let transform =
            &state.active_sequence().unwrap().find_clip(target.clip_id).unwrap().transform;
        (
            transform.get_rotation_degrees(TimelineTime::ZERO),
            transform.get_scale(TimelineTime::ZERO).x,
            transform.evaluate_opacity(TimelineTime::ZERO),
        )
    };
    activate(snapshot(&path));
    let before = read(&host);
    let builtin = buttons(&host.app_state());
    assert_eq!(builtin.owner, clip_actions::DEFAULT);
    assert_eq!(builtin.buttons[0].0, "旋转 90°");
    assert!(builtin.buttons[0].2);
    run(&mut host, builtin.buttons[0].1.clone());
    assert_eq!(read(&host), (before.0 + 90., before.1, before.2));
    let confirmation = buttons(&host.app_state()).buttons[1].1.clone();
    assert!(matches!(
        resolve(&confirmation, &host.app_state(), AppUiLocale::ZhCn, None).unwrap(),
        Some(Request::Preview(_))
    ));
    run(&mut host, Action::Undo);
    assert_eq!(read(&host), before);
    install(&path, SHOT, &["--allow-edit"]).unwrap();
    install(&path, FILE, &["--allow-edit", "--allow-metadata"]).unwrap();
    let update = |args: &[&str]| {
        cli::manage(&path, &args.iter().map(OsString::from).collect::<Vec<_>>()).unwrap();
        activate(snapshot(&path));
        buttons(&host.app_state())
    };
    assert_eq!(
        update(&["clip-actions", "studio.shot-data"]).owner,
        "studio.shot-data"
    );
    let selected = update(&["clip-actions", "studio.shots"]);
    assert_eq!(selected.owner, "studio.shots");
    assert_eq!(selected.buttons.len(), 2);
    assert!(resolve(&confirmation, &host.app_state(), AppUiLocale::ZhCn, None).is_err());
    let action = selected.buttons[0].1.clone();
    run(&mut host, action.clone());
    assert_eq!(read(&host), (before.0, 0.5, 0.8));
    run(&mut host, Action::Undo);
    assert_eq!(read(&host), before);
    cli::manage(&path, &["disable".into(), "studio.shots".into()]).unwrap();
    activate(snapshot(&path));
    assert_eq!(buttons(&host.app_state()).owner, clip_actions::DEFAULT);
    assert!(resolve(&action, &host.app_state(), AppUiLocale::ZhCn, None).is_err());
    ACTIVE.with(|slot| slot.take());
}

#[test]
fn provider_is_opt_in_and_cannot_survive_replacement_or_indirect_revocation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let run = |op: &str, id: &str| cli::manage(&path, &[op.into(), id.into()]);
    let pick = |id: &str| run("clip-actions", id);
    let selected = || storage::load(&path).unwrap().clip_actions;
    let mut p: Value = serde_json::from_str(SHOT).unwrap();
    for invalid in [json!(["unknown"]), json!(["restore", "restore"])] {
        p["clip_actions"] = invalid;
        assert!(install(&path, &p.to_string(), &["--allow-edit"]).is_err());
    }
    p["clip_actions"] = json!(["restore"]);
    p["commands"][1]["steps"] = json!(["edit.delete_selection"]);
    assert!(install(&path, &p.to_string(), &["--allow-edit"]).is_err());
    p = serde_json::from_str(SHOT).unwrap();
    p["requires"] = json!([{"id":"studio.shot-data","minimum":1}]);
    install(&path, FILE, &["--allow-edit", "--allow-metadata"]).unwrap();
    install(&path, &p.to_string(), &["--allow-edit"]).unwrap();
    assert_eq!(selected(), None);
    pick("studio.shots").unwrap();
    pick("missing.owner").unwrap_err();
    assert_eq!(selected().as_deref(), Some("studio.shots"));
    pick("default").unwrap();
    assert_eq!(selected(), None);
    pick("studio.shots").unwrap();
    p["revision"] = 2.into();
    install(&path, &p.to_string(), &["--allow-edit"]).unwrap();
    assert_eq!(selected(), None);
    pick("studio.shots").unwrap();
    run("revoke", "studio.shot-data").unwrap();
    assert_eq!(selected(), None);
    pick("studio.shots").unwrap_err();
}
