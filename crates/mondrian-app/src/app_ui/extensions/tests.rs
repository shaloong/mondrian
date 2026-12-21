use super::plan::Operation;
use super::*;
use crate::app_ui::{
    action_queue::PendingUiActions, host::AppUiHost, localization::AppUiLocalePreference,
    menu_bar::default_menu_items_for_app_state, preferences_store::AppUiPreferences,
};
use mondrian_editor_state::state::WorkspacePreset;
use mondrian_platform::NoopPlatformService;
use mondrian_ui_core::{types::Rect, Widget};
use mondrian_ui_widgets::menu::MenuItemKind;
use serde_json::{json, Value};
use std::path::Path;

const TOOLS: &str = include_str!("../../../../../docs/extensions/examples/review-tools.json");
const FRENCH: &str = include_str!("../../../../../docs/extensions/examples/language-fr.json");
const TRANSLATOR: &str = include_str!("../../../../../docs/extensions/examples/review-fr.json");

fn install(path: &Path, package: &str, flags: &[&str]) -> Result<()> {
    let file = path.with_extension("package");
    std::fs::write(&file, package)?;
    let mut args = vec![OsString::from("install"), file.into_os_string()];
    args.extend(flags.iter().map(OsString::from));
    cli::manage(path, &args)?;
    Ok(())
}

fn snapshot(path: &Path) -> Snapshot {
    let (snapshot, recovery) = storage::inspect(path, None).unwrap();
    assert!(
        recovery.is_none(),
        "test inventory must be a valid publication"
    );
    snapshot
}

#[test]
fn inventory_is_atomic_and_stable_across_updates_and_disable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store");
    assert!(install(&path, TRANSLATOR, &["--allow-language"]).is_err());
    assert!(!path.exists());
    install(&path, TOOLS, &[]).unwrap();
    install(&path, TRANSLATOR, &["--allow-language"]).unwrap();
    let before = std::fs::read(&path).unwrap();
    let run = |op: &str, id: &str| cli::manage(&path, &[op.into(), id.into()]);
    assert!(run("disable", "studio.review-tools").is_err());
    assert!(run("remove", "studio.review-tools").is_err());
    assert!(install(&path, TOOLS, &[]).is_err());
    let mut update: Value = serde_json::from_str(TOOLS).unwrap();
    update["revision"] = 2.into();
    update["requires"] = json!([{"id":"studio.review-fr","minimum":1}]);
    assert!(install(&path, &update.to_string(), &[]).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), before);
    run("disable", "studio.review-fr").unwrap();
    run("disable", "studio.review-tools").unwrap();
    update["requires"] = json!([]);
    install(&path, &update.to_string(), &[]).unwrap();
    assert!(snapshot(&path).inventory.packages.iter().all(|p| !p.enabled));
    run("enable", "studio.review-tools").unwrap();
    run("remove", "studio.review-fr").unwrap();
    run("remove", "studio.review-tools").unwrap();
    assert!(snapshot(&path).inventory.packages.is_empty());
}

#[test]
fn rejects_untrusted_identifiers_authority_and_invalid_composition() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let mut p: Value = serde_json::from_str(TOOLS).unwrap();
    for id in [
        "mondrian.host",
        "user..test",
        "acme.Test",
        "acme.#cmd",
        "../folder",
        "single",
    ] {
        p["id"] = json!(id);
        assert!(install(&path, &p.to_string(), &[]).is_err(), "{id}");
    }
    p["id"] = json!("studio.review-tools");
    for steps in [
        json!(["file.save_project"]),
        json!(["app.quit"]),
        json!(["edit.cut"]),
        json!(["transport.go_to_end", "edit.duplicate"]),
        json!([{"offset_frames":3,"extra":1}]),
        json!([]),
    ] {
        p["commands"][0]["steps"] = steps;
        assert!(install(&path, &p.to_string(), &["--allow-edit"]).is_err());
    }
    p["commands"][0]["steps"] = json!(["edit.duplicate"]);
    assert!(install(&path, &p.to_string(), &[]).is_err());
    install(&path, &p.to_string(), &["--allow-edit"]).unwrap();
    p["revision"] = 2.into();
    assert!(install(&path, &p.to_string(), &[]).is_err());
    p["windows"][0]["id"] = json!("review");
    assert!(install(&path, &p.to_string(), &["--allow-edit"]).is_err());
}

#[test]
fn language_packs_use_stable_preferences_and_scoped_translations() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    assert!(install(&path, FRENCH, &[]).is_err());
    let invalid = FRENCH.replace("Fichier", "{ menu-edit }");
    assert!(install(&path, &invalid, &["--allow-language"]).is_err());
    install(&path, FRENCH, &["--allow-language"]).unwrap();
    install(&path, TOOLS, &[]).unwrap();
    assert!(install(&path, TRANSLATOR, &[]).is_err());
    install(&path, TRANSLATOR, &["--allow-language"]).unwrap();
    assert_eq!(activate(snapshot(&path)), LanguageUpdate::Current);
    let tag = Tag::try_from("fr-FR".to_owned()).unwrap();
    let preference = AppUiLocalePreference::Pack(tag);
    let locale = preference.resolve(None);
    assert_eq!(locale, AppUiLocale::Pack(tag));
    assert_eq!(AppUiLocalePreference::System.resolve(Some("fr_FR")), locale);
    assert_eq!(review::labels(locale).unwrap().locale(), AppUiLocale::EnUs);
    let localizer = Localizer::new(locale).unwrap();
    assert_eq!(localizer.text("menu-file"), "Fichier");
    assert_eq!(
        localizer.text("timeline-empty-no-sequence"),
        Localizer::new(AppUiLocale::ZhCn).unwrap().text("timeline-empty-no-sequence")
    );
    let id = "extension:studio.review-tools#toolbox";
    assert_eq!(menu_label(locale, id).unwrap(), "Outils de révision");
    assert_eq!(menu_label(AppUiLocale::ZhCn, id).unwrap(), "审片工具");
    assert_eq!(menu_label(AppUiLocale::EnUs, id).unwrap(), "Review tools");
    let conflict = TRANSLATOR.replace("studio.review-fr", "studio.other");
    assert!(install(&path, &conflict, &["--allow-language"]).is_err());
    cli::manage(&path, &["disable".into(), "studio.review-fr".into()]).unwrap();
    assert_eq!(activate(snapshot(&path)), LanguageUpdate::Current);
    assert_eq!(menu_label(locale, id).unwrap(), "Review tools");
    cli::manage(&path, &["disable".into(), "studio.language-fr".into()]).unwrap();
    // Pending language resources must not keep unrelated commands live.
    cli::manage(&path, &["disable".into(), "studio.review-tools".into()]).unwrap();
    let old = current().unwrap();
    assert_eq!(activate(snapshot(&path)), LanguageUpdate::RestartRequired);
    assert_ne!(current().unwrap().token, old.token);
    assert!(menu_label(locale, id).is_none());
    assert_eq!(Localizer::new(locale).unwrap().text("menu-file"), "Fichier");
    ACTIVE.with(|slot| slot.take());
    let saved = serde_json::to_vec(&preference).unwrap();
    let restored: AppUiLocalePreference = serde_json::from_slice(&saved).unwrap();
    assert_eq!(restored, preference);
    assert_eq!(restored.resolve(None), AppUiLocale::ZhCn);
}

#[test]
fn stale_menu_and_dialog_tickets_fail_closed_and_seek_uses_the_sequence_grid() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    install(&path, TOOLS, &[]).unwrap();
    assert_eq!(activate(snapshot(&path)), LanguageUpdate::Current);
    let mut state = AppState::new();
    state.test_set_sequence(Some(mondrian_timeline::Sequence::new("review")));
    let action = |id: &str, ticket| {
        current().unwrap().action(&state, format!("studio.review-tools#{id}"), ticket)
    };
    let locale = AppUiLocale::EnUs;
    let open = action("toolbox", None);
    let Some(Request::Open(window)) = resolve(&open, &state, locale, None).unwrap() else {
        panic!("expected window")
    };
    let button = action("next", Some(window.ticket));
    assert!(resolve(&button, &state, locale, Some(Uuid::new_v4())).is_err());
    let Some(Request::Run(run)) = resolve(&button, &state, locale, Some(window.ticket)).unwrap()
    else {
        panic!("expected action")
    };
    assert!(run.recorded.is_none());
    let [Action::Seek(target)] = run.actions.as_slice() else {
        panic!("expected seek")
    };
    assert_eq!(
        target.time_base,
        state.active_sequence().unwrap().time_base()
    );
    assert_eq!(target.frame, state.current_frame() + 12);
    assert_eq!(activate(snapshot(&path)), LanguageUpdate::Current);
    assert!(resolve(&button, &state, locale, Some(window.ticket)).is_err());
    assert!(resolve(&open, &state, locale, None).is_err());
    let fresh = action("toolbox", None);
    state.test_advance_project_generation();
    assert!(resolve(&fresh, &state, locale, None).is_err());
    ACTIVE.with(|slot| slot.take());
}

#[test]
fn actual_menu_and_asset_context_dispatch_through_the_workbench() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    install(&path, TOOLS, &[]).unwrap();
    assert_eq!(activate(snapshot(&path)), LanguageUpdate::Current);
    let mut state = AppState::new();
    state.test_set_sequence(Some(mondrian_timeline::Sequence::new("Review")));
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        dir.path().join("preferences"),
    );
    let mut assets = Vec::new();
    append(
        &mut assets,
        Slot::Assets,
        &host.app_state(),
        AppUiLocale::EnUs,
    );
    let MenuItemKind::Submenu { children } = &assets[0].kind else {
        panic!("missing context menu")
    };
    let command = children[0].action().unwrap().clone();
    let menus = default_menu_items_for_app_state(&host.app_state());
    let window = menus
        .iter()
        .flat_map(|(_, items)| items)
        .find_map(|item| match &item.kind {
            MenuItemKind::Submenu { children } => children
                .iter()
                .filter_map(MenuItem::action)
                .find(|a| is_request(a) && **a != command)
                .cloned(),
            _ => None,
        })
        .expect("registered window");
    let pending = PendingUiActions::default();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 720.0);
    pending.push(command);
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert_eq!(host.root().workspace_preset(), WorkspacePreset::Color);
    let previous = host.root().child_count();
    pending.push(window);
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert_eq!(host.root().child_count(), previous + 1);
    pending.push(crate::app::ui_actions::app_shell_close_modal_action());
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert_eq!(host.root().child_count(), previous);
    ACTIVE.with(|slot| slot.take());
}

fn selected_clip_state() -> (AppState, crate::app::SelectedClipRef) {
    use mondrian_core::{
        types::{AssetId, Color},
        FramePosition, TimelineTime,
    };
    use mondrian_timeline::{Clip, Sequence};
    let mut state = AppState::new();
    let mut sequence = Sequence::new("cut");
    let duration =
        TimelineTime::from_frame_position(FramePosition::new(20, sequence.time_base())).unwrap();
    let clip = Clip::new_solid_color(
        AssetId::new(),
        Color::from_rgba8(16, 32, 64, 255),
        TimelineTime::ZERO,
        duration,
    )
    .unwrap();
    let selected = crate::app::SelectedClipRef {
        track_id: sequence.video_tracks[0].id,
        is_video_track: true,
        clip_id: clip.id,
    };
    sequence.video_tracks[0].add_clip(clip).unwrap();
    state.test_set_sequence(Some(sequence));
    state.selection.selected_clips = vec![selected];
    (state, selected)
}

#[test]
fn approved_edit_uses_the_existing_authoring_session_and_one_undo() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let package = json!({"api":1,"id":"studio.cut","revision":1,"commands":[{"id":"copy-shot","title":"Duplicate selected clip","steps":["panel.timeline","edit.duplicate"],"when":"selection","menus":["edit"]}]});
    install(&path, &package.to_string(), &["--allow-edit"]).unwrap();
    assert_eq!(activate(snapshot(&path)), LanguageUpdate::Current);
    let (state, selected) = selected_clip_state();
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        dir.path().join("prefs"),
    );
    let pending = PendingUiActions::default();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 720.0);
    let action = current()
        .unwrap()
        .action(&host.app_state(), "studio.cut#copy-shot".into(), None);
    pending.push(action.clone());
    pending.push(action);
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert_eq!(
        host.app_state().active_sequence().unwrap().video_tracks[0].clips.len(),
        2
    );
    pending.push(Action::Undo);
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    let state = host.app_state();
    let clips = &state.active_sequence().unwrap().video_tracks[0].clips;
    assert_eq!(clips.len(), 1);
    assert_eq!(clips[0].id, selected.clip_id);
    ACTIVE.with(|slot| slot.take());
}

#[test]
fn local_recipes_inherit_conditions_and_cannot_hide_edits_or_cycles() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let mut package = json!({
        "id":"studio.recipes","api":1,"revision":1,
        "commands":[
            {"id":"review","title":"Review","steps":[{"command":"setup"},{"offset_frames":1}],"menus":["view"]},
            {"id":"setup","title":"Setup","steps":["workspace.color","panel.viewer"],"when":"selection"}
        ]
    });
    install(&path, &package.to_string(), &[]).unwrap();
    let snapshot = snapshot(&path);
    let plan = snapshot.plans.get("studio.recipes#review").unwrap();
    assert!(plan.selection);
    assert!(
        matches!(plan.operations.as_slice(),[Operation::Builtin(a),Operation::Builtin(b),Operation::Seek(1)] if a.id == "workspace.color" && b.id == "panel.viewer")
    );
    assert!(!available(
        &snapshot,
        "studio.recipes#review",
        &AppState::new()
    ));
    package["revision"] = json!(2);
    let previous = std::fs::read(&path).unwrap();
    for invalid in [
        json!([{"command":"review"}]),
        json!([{"command":"other.missing#cmd"}]),
        json!(["edit.delete_selection"]),
        json!([
            "panel.viewer",
            "panel.viewer",
            "panel.viewer",
            "panel.viewer",
            "panel.viewer",
            "panel.viewer",
            "panel.viewer"
        ]),
    ] {
        package["commands"][1]["steps"] = invalid;
        assert!(install(&path, &package.to_string(), &["--allow-edit"]).is_err());
    }
    assert_eq!(std::fs::read(&path).unwrap(), previous);
    package["commands"][0]["steps"] = json!([{"command":"setup"}]);
    package["commands"][1]["steps"] = json!(["edit.delete_selection"]);
    assert!(install(&path, &package.to_string(), &["--allow-language"]).is_err());
    install(&path, &package.to_string(), &["--allow-edit"]).unwrap();
}

#[test]
fn clip_recipe_binds_the_selection_and_commits_multiple_properties_once() {
    use mondrian_core::automation::PropertyValue;
    use mondrian_timeline::clip::Transform2D;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let mut package = json!({"id":"studio.shot","api":1,"revision":1,"commands":[
        {"id":"look","title":"Look","steps":[{"set":{"opacity":0.3}},{"set":{"rotation_degrees":15.0}}],"menus":["edit"]}]});
    assert!(install(&path, &package.to_string(), &[]).is_err());
    install(&path, &package.to_string(), &["--allow-edit"]).unwrap();
    package["revision"] = 2.into();
    for bad in [
        json!({"set":{"opacity":0.7}}),
        json!("edit.duplicate"),
        json!({"set":{"opacity":2.0}}),
    ] {
        package["commands"][0]["steps"][1] = bad;
        assert!(install(&path, &package.to_string(), &["--allow-edit"]).is_err());
    }
    assert_eq!(activate(snapshot(&path)), LanguageUpdate::Current);
    let (mut state, selected) = selected_clip_state();
    let action = current().unwrap().action(&state, "studio.shot#look".into(), None);
    state.selection.selected_clips.clear();
    assert!(resolve(&action, &state, AppUiLocale::ZhCn, None).is_err());
    state.selection.selected_clips.push(selected);
    let read = |state: &AppState| {
        let bag = state
            .active_sequence()
            .unwrap()
            .find_clip(selected.clip_id)
            .unwrap()
            .intrinsic_parameter_bag();
        [Transform2D::OPACITY_PATH, Transform2D::ROTATION_PATH].map(|path| {
            let addr = bag.address_for_path(path).unwrap();
            bag.property_by_address(&addr).unwrap().1.static_value().clone()
        })
    };
    let before = read(&state);
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        dir.path().join("prefs"),
    );
    let pending = PendingUiActions::default();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 720.0);
    pending.push(action);
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    let after = [PropertyValue::Float(0.3), PropertyValue::Float(15.0)];
    assert_eq!(read(&host.app_state()), after);
    pending.push(Action::Undo);
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert_eq!(read(&host.app_state()), before);
    pending.push(Action::Redo);
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert_eq!(read(&host.app_state()), after);
    ACTIVE.with(|slot| slot.take());
}

#[test]
fn docked_tool_follows_layout_reorder_reload_and_removal() {
    use crate::app_ui::workspace_layout::{AppUiWorkspaceLayout, DockDropArea};
    use mondrian_editor_state::state::PanelKind;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let source = include_str!("../../../../../docs/extensions/examples/shot-panel.json");
    install(&path, source, &["--allow-edit"]).unwrap();
    assert_eq!(activate(snapshot(&path)), LanguageUpdate::Current);
    let (state, _) = selected_clip_state();
    let panel = PanelKind::Extension(dock::panel_id("studio.shots", "shots"));
    let action = current().unwrap().action(&state, "studio.shots#shots".into(), None);
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        dir.path().join("prefs"),
    );
    let pending = PendingUiActions::default();
    let bounds = Rect::new(0.0, 0.0, 1280.0, 720.0);
    pending.push(action.clone());
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    let layout = host.root().workspace_layout().unwrap();
    assert!(layout.is_panel_active(panel));
    // No mouse release between these actions. Each change must survive a
    // preferences reload even when the requested tab was already mounted.
    let saved = || {
        let prefs = crate::app_ui::preferences_store::load_app_ui_preferences_from(
            &dir.path().join("prefs"),
        );
        assert_eq!(prefs.workspace_preset, WorkspacePreset::Custom);
        prefs.custom_workspace_layout.unwrap()
    };
    assert!(saved().is_panel_active(panel));
    let neighbor = if layout.contains_panel(PanelKind::Inspector) {
        PanelKind::Inspector
    } else {
        PanelKind::Assets
    };
    pending.push(Action::FocusPanel(neighbor));
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert!(saved().is_panel_active(neighbor));
    assert!(!saved().is_panel_active(panel));
    pending.push(action.clone());
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert!(saved().is_panel_active(panel));
    let moved = layout.relocate_panel(panel, PanelKind::Timeline, DockDropArea::Right).unwrap();
    let serialized = serde_json::to_vec(&moved).unwrap();
    let restored = serde_json::from_slice::<AppUiWorkspaceLayout>(&serialized)
        .unwrap()
        .sanitized()
        .unwrap();
    assert!(restored.is_panel_active(panel));
    let localizer = Localizer::new(AppUiLocale::EnUs).unwrap();
    let id = dock::panel_id("studio.shots", "shots");
    assert_eq!(
        DockViews::project(&host.app_state(), &localizer).title(id),
        "Shot tools"
    );
    cli::manage(&path, &["disable".into(), "studio.shots".into()]).unwrap();
    assert_eq!(activate(snapshot(&path)), LanguageUpdate::Current);
    assert!(resolve(&action, &host.app_state(), AppUiLocale::EnUs, None).is_err());
    let missing = DockViews::project(&host.app_state(), &localizer);
    assert_eq!(missing.title(id), localizer.text("extension-missing"));
    cli::manage(&path, &["enable".into(), "studio.shots".into()]).unwrap();
    assert_eq!(activate(snapshot(&path)), LanguageUpdate::Current);
    assert_eq!(
        DockViews::project(&host.app_state(), &localizer).title(id),
        "Shot tools"
    );
    ACTIVE.with(|slot| slot.take());
}

#[path = "authoring_tests.rs"]
mod authoring;
#[path = "native_provider_bench.rs"]
mod native_provider_bench;

#[test]
fn rollback_never_changes_package_identity_or_publishes_a_broken_candidate() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    install(&path, TOOLS, &[]).unwrap();
    let mut next: Value = serde_json::from_str(TOOLS).unwrap();
    next["revision"] = 2.into();
    install(&path, &next.to_string(), &[]).unwrap();
    let id = storage::load(&path).unwrap().packages[0].package.id.clone();
    let rollback = || storage::Change::Rollback(id.clone());
    let mut raw: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    raw["packages"][0]["previous"]["id"] = "studio.other".into();
    let current: Inventory = serde_json::from_value(raw).unwrap();
    assert!(storage::prepare(&current, rollback()).is_err());
    assert!(Snapshot::compile(current).is_err());
    let mut raw: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    raw["packages"][0]["previous"]["commands"][0]["steps"] = json!([]);
    let current: Inventory = serde_json::from_value(raw).unwrap();
    // A retained package never registers its contributions. It has to pass
    // validation against current rules before it can run again.
    assert!(Snapshot::compile(current.clone()).is_ok());
    assert!(storage::prepare(&current, rollback()).is_err());
    let fresh = storage::load(&path).unwrap();
    assert_eq!(fresh.packages[0].package.revision, 2);
    assert_eq!(
        storage::prepare(&fresh, rollback()).unwrap().inventory.packages[0]
            .package
            .revision,
        1
    );
}

#[path = "clip_actions_tests.rs"]
mod clip_actions_tests;

#[path = "permission_tests.rs"]
mod permissions;
