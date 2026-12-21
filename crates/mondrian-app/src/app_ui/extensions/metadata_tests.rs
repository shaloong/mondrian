use super::*;
use crate::app_ui::extensions::{activity, manifest::Permission, review};
use mondrian_platform::{
    ClipboardError, ClipboardRead, ClipboardWrite, FileDialogError, FileDialogOutcome, FileFilter,
    FileRevealError, PlatformService,
};
use std::{
    fs,
    path::PathBuf,
    time::{Duration, Instant},
};

const TOOL: &str = include_str!("../../../../../docs/extensions/examples/shot-data.json");
pub(super) const DATA: &str =
    include_str!("../../../../../docs/extensions/examples/shot-data-input.json");
const PERMISSIONS: &[&str] = &["--allow-edit", "--allow-metadata"];
const KEY: &str = "studio.shot-data#apply";

// Substitute only the OS file selection. Disk, validation, dispatch, review
// and authoring (including the optional guest) use the product code.
pub(super) enum Desktop {
    Picker(&'static str, Option<Vec<PathBuf>>),
    Clipboard(std::sync::Arc<std::sync::Mutex<Vec<String>>>),
    ReloadOnPrepare(PathBuf),
    Deferred(std::sync::Mutex<Option<ClipboardRead>>),
    DeferredWrite(std::sync::Mutex<Option<ClipboardWrite>>),
    Save {
        key: &'static str,
        path: Option<PathBuf>,
        reload: Option<PathBuf>,
    },
}
pub(super) use Desktop::Picker;

impl PlatformService for Desktop {
    fn open_file_dialog(
        &self,
        title: &str,
        _: &[FileFilter],
    ) -> std::result::Result<FileDialogOutcome<Vec<PathBuf>>, FileDialogError> {
        let Picker(key, paths) = self else { panic!() };
        assert!(title.contains(*key));
        Ok(paths
            .clone()
            .map(FileDialogOutcome::Selected)
            .unwrap_or(FileDialogOutcome::Cancelled))
    }
    fn save_file_dialog(
        &self,
        title: &str,
        default_name: &str,
        filters: &[FileFilter],
    ) -> std::result::Result<FileDialogOutcome<PathBuf>, FileDialogError> {
        let Self::Save { key, path, reload } = self else {
            panic!("unexpected save dialog")
        };
        assert!(title.contains(key));
        assert_eq!(
            default_name,
            if *key == LIST_KEY {
                "shot-list.json"
            } else {
                "shot-settings.json"
            }
        );
        assert_eq!(filters.len(), 1);
        if let Some(inventory) = reload {
            activate(snapshot(inventory));
        }
        Ok(path
            .clone()
            .map(FileDialogOutcome::Selected)
            .unwrap_or(FileDialogOutcome::Cancelled))
    }
    fn reveal_in_file_manager(&self, _: &Path) -> std::result::Result<(), FileRevealError> {
        panic!()
    }
    fn clipboard_copy(&self, text: &str) -> std::result::Result<(), ClipboardError> {
        let Desktop::Clipboard(writes) = self else {
            panic!()
        };
        writes.lock().unwrap().push(text.to_owned());
        Ok(())
    }
    fn clipboard_paste(&self) -> std::result::Result<Option<String>, ClipboardError> {
        panic!("extension paste must never read synchronously")
    }
    fn clipboard_writer(&self) -> std::result::Result<ClipboardWrite, ClipboardError> {
        match self {
            Self::Clipboard(writes) => {
                let writes = writes.clone();
                Ok(Box::new(move |text| {
                    writes.lock().unwrap().push(text.to_owned());
                    Ok(())
                }))
            }
            Self::ReloadOnPrepare(path) => {
                activate(snapshot(path));
                Ok(Box::new(|_| panic!("retired clipboard writer ran")))
            }
            Self::DeferredWrite(writer) => {
                Ok(writer.lock().unwrap().take().expect("second clipboard write"))
            }
            _ => panic!("unexpected clipboard write"),
        }
    }
    fn clipboard_reader(&self) -> std::result::Result<ClipboardRead, ClipboardError> {
        match self {
            Desktop::Clipboard(writes) => {
                let writes = writes.clone();
                Ok(Box::new(move || Ok(writes.lock().unwrap().last().cloned())))
            }
            Desktop::ReloadOnPrepare(path) => {
                activate(snapshot(path));
                Ok(Box::new(|| panic!("retired clipboard reader ran")))
            }
            Desktop::Deferred(read) => {
                Ok(read.lock().unwrap().take().expect("reader already consumed"))
            }
            _ => panic!("unexpected clipboard read"),
        }
    }
}

fn last_use(id: &str, permission: Permission) -> Option<String> {
    let labels = review::labels(AppUiLocale::EnUs).unwrap();
    activity::summary(&current().unwrap(), id, permission, &labels)
}

fn assert_result(id: &str, permission: Permission, key: &str) {
    let result = last_use(id, permission).expect("missing service use");
    let labels = review::labels(AppUiLocale::EnUs).unwrap();
    assert!(result.ends_with(&labels.text(key)), "{result}");
}

fn poll_job(host: &mut AppUiHost, bounds: Rect) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while host.root().has_extension_job() {
        assert!(Instant::now() < deadline);
        let _ = host.poll_background_tasks(bounds);
        std::thread::sleep(Duration::from_millis(3));
    }
}

#[test]
fn grants_do_not_imply_file_or_selection_access_and_import_owns_the_batch() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    for flags in [GRANTS, &["--allow-edit"][..], &["--allow-metadata"][..]] {
        assert!(install(&path, TOOL, flags).is_err());
    }
    for step in [
        json!([{"import":[]}]),
        json!([{"import":["scale","scale"]}]),
        json!([{"import":["opacity"],"path":"other.json"}]),
        json!([{"import":["scale"]},{"set":{"opacity":1.0}}]),
        json!([{"set":{"opacity":1.0}},{"import":["scale"]}]),
    ] {
        let mut p: Value = serde_json::from_str(TOOL).unwrap();
        p["commands"][0]["steps"] = step;
        assert!(install(&path, &p.to_string(), PERMISSIONS).is_err());
    }
    assert!(!path.exists());
    install(&path, TOOL, PERMISSIONS).unwrap();
    let snap = snapshot(&path);
    let grants = &snap.inventory.packages[0];
    assert!(
        grants.allow_metadata
            && grants.allow_edit
            && !grants.allow_selection
            && !grants.allow_compute
    );
    let (state, _) = two_clips();
    activate(snap);
    let Action::Custom { payload, .. } = current().unwrap().action(&state, KEY.into(), None) else {
        panic!()
    };
    let invocation = serde_json::from_value(payload).unwrap();
    let request = broker::Request::begin(&invocation, &state, None).unwrap();
    assert!(request
        .selections
        .iter()
        .all(|row| serde_json::to_value(row).unwrap()["values"] == json!([])));
    assert!(request.evaluate().is_err());
    let action = current().unwrap().action(&state, KEY.into(), None);
    let Some(Request::Compute(task)) = resolve(&action, &state, AppUiLocale::EnUs, None).unwrap()
    else {
        panic!("expected a metadata task")
    };
    cli::manage(
        &path,
        &[
            "revoke".into(),
            "studio.shot-data".into(),
            "metadata".into(),
        ],
    )
    .unwrap();
    activate(snapshot(&path));
    assert!(request.revalidate(&state, None).is_err());
    // A resolved command may lose its grant before admission. Even showing
    // the picker is forbidden. Picker asserts its title if called.
    let forbidden = Picker("picker must not open", None);
    assert!(task.start(&state, &forbidden, AppUiLocale::EnUs).is_err());
    ACTIVE.with(|slot| slot.take());
}

#[test]
fn file_review_cannot_commit_malformed_stale_or_reopened_data() {
    exercise(false);
}

#[test]
#[ignore = "requires a built sibling mondrian-extension-worker"]
fn guest_receives_only_declared_file_values_after_the_read_stage() {
    exercise(true);
}

fn exercise(wasm: bool) {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let file = dir.path().join("input.json");
    let mut package: Value = serde_json::from_str(TOOL).unwrap();
    let mut flags = PERMISSIONS.to_vec();
    if wasm {
        let module: Value = serde_json::from_str(MODULE).unwrap();
        let step = &mut package["commands"][0]["steps"][0];
        *step = module["commands"][0]["steps"][0].clone();
        step["wasm"]["fields"] = json!(["scale", "opacity"]);
        step["wasm"]["input"] = json!("metadata");
        assert!(install(&path, &package.to_string(), &flags).is_err());
        assert!(install(&path, &package.to_string(), COMPUTE_GRANTS).is_err());
        flags.push("--allow-compute");
    }
    install(&path, &package.to_string(), &flags).unwrap();
    activate(snapshot(&path));
    let (state, targets) = two_clips();
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        dir.path().join("prefs"),
    );
    let bounds = Rect::new(0., 0., 1280., 720.);
    let run = |host: &mut AppUiHost, action, platform: &dyn PlatformService| {
        let pending = PendingUiActions::default();
        pending.push(action);
        host.drain_pending_actions(&pending, bounds, platform);
    };
    let start = |host: &mut AppUiHost, picker: &Desktop| {
        let action = current().unwrap().action(&host.app_state(), KEY.into(), None);
        run(host, action, picker);
    };
    let poll = |host: &mut AppUiHost| poll_job(host, bounds);
    let read = |host: &AppUiHost| {
        targets.map(|target| {
            let state = host.app_state();
            let t = &state.active_sequence().unwrap().find_clip(target.clip_id).unwrap().transform;
            let zero = mondrian_core::TimelineTime::ZERO;
            let scale = t.get_scale(zero);
            (scale.x, scale.y, t.evaluate_opacity(zero))
        })
    };
    let before = read(&host);
    fs::write(&file, DATA).unwrap();
    for picker in [
        Picker(KEY, None),
        Picker(KEY, Some(vec![file.clone(), file.clone()])),
        Picker(KEY, Some(vec!["relative.json".into()])),
    ] {
        start(&mut host, &picker);
        assert!(!host.root().has_extension_job());
        assert!(host.root().extension_preview_action().is_none());
    }
    let picker = Picker(KEY, Some(vec![file.clone()]));
    start(&mut host, &picker);
    assert!(host.root().has_extension_job());
    run(
        &mut host,
        crate::app::ui_actions::app_shell_close_modal_action(),
        &NoopPlatformService,
    );
    poll(&mut host);
    assert!(host.root().extension_preview_action().is_none());
    start(&mut host, &picker);
    activate(snapshot(&path));
    poll(&mut host);
    assert!(host.root().extension_preview_action().is_none());
    let data: Value = serde_json::from_str(DATA).unwrap();
    let malformed = |at: &str, value: Value| {
        let mut copy = data.clone();
        *copy.pointer_mut(at).unwrap() = value;
        copy.to_string()
    };
    for malformed in [
        malformed("/api", json!(2)),
        json!({"api":1,"rows":data["rows"],"path":"other.json"}).to_string(),
        malformed("/rows/1/1", json!({"opacity":2.0})),
        malformed("/rows/1/0", json!({"anchor":[0,1]})),
        format!("{{\"api\":1,\"api\":1,\"rows\":{}}}", data["rows"]),
        json!({"api":1,"rows":[[{"scale":[1,1]},{"opacity":0.5}]]}).to_string(),
        format!("{DATA}{}", " ".repeat(16 * 1024)),
    ] {
        assert_ne!(malformed, DATA);
        fs::write(&file, malformed).unwrap();
        start(&mut host, &picker);
        assert!(host.root().has_extension_job());
        poll(&mut host);
        assert!(host.root().extension_preview_action().is_none());
        assert_eq!(read(&host), before);
    }
    fs::write(&file, DATA).unwrap();
    #[cfg(unix)]
    {
        let link = file.with_extension("link");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        start(&mut host, &Picker(KEY, Some(vec![link])));
        poll(&mut host);
        assert!(host.root().extension_preview_action().is_none());
    }
    start(&mut host, &picker);
    poll(&mut host);
    let confirm = host.root().extension_preview_action().expect("expected a valid preview");
    assert_result(
        "studio.shot-data",
        Permission::Metadata,
        "extension-use-completed",
    );
    if wasm {
        assert_result(
            "studio.shot-data",
            Permission::Compute,
            "extension-use-completed",
        );
    } else {
        assert!(last_use("studio.shot-data", Permission::Compute).is_none());
    }
    assert_eq!(read(&host), before);
    fs::remove_file(file).unwrap();
    run(&mut host, confirm.clone(), &NoopPlatformService);
    let factor = if wasm { 0.5 } else { 1. };
    assert_eq!(
        read(&host),
        [
            (1.5 * factor, 1.5 * factor, 0.75 * factor),
            (0.75 * factor, 0.75 * factor, 0.5 * factor)
        ]
    );
    run(&mut host, confirm, &NoopPlatformService);
    run(&mut host, Action::Undo, &NoopPlatformService);
    assert_eq!(read(&host), before);
    ACTIVE.with(|slot| slot.take());
}

#[test]
fn clipboard_export_is_scoped_to_declared_fields_and_a_live_selection() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let tool = include_str!("../../../../../docs/extensions/examples/copy-shots.json");
    let grants = &["--allow-selection", "--allow-copy"];
    let copy = json!({"copy_settings":["scale"]});
    for steps in [
        json!([{"copy_settings":[]}]),
        json!([{"copy_settings":["scale","scale"]}]),
        json!([{"copy_settings":["timeline_start"]}]),
        json!([copy, copy]),
        json!([copy, "panel.timeline"]),
        json!(["panel.timeline", copy]),
        json!([copy, {"set":{"opacity":0.5}}]),
    ] {
        let mut bad: Value = serde_json::from_str(tool).unwrap();
        bad["commands"][0]["steps"] = steps;
        let flags: &[&str] = if bad["commands"][0]["steps"][1].get("set").is_some() {
            &["--allow-edit", "--allow-selection", "--allow-copy"]
        } else {
            grants
        };
        assert!(install(&path, &bad.to_string(), flags).is_err());
    }
    install(&path, tool, grants).unwrap();
    activate(snapshot(&path));
    let (mut state, targets) = two_clips();
    let key = "studio.copy-shots#copy";
    let stale = current().unwrap().action(&state, key.into(), None);
    state.selection.selected_clips.reverse();
    assert!(resolve(&stale, &state, AppUiLocale::EnUs, None).is_err());
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        dir.path().join("prefs"),
    );
    let desktop = Desktop::Clipboard(Default::default());
    let action = current().unwrap().action(&host.app_state(), key.into(), None);
    let revision = host.app_state().project_author_generation();
    let pending = PendingUiActions::default();
    pending.push(action.clone());
    host.drain_pending_actions(&pending, Rect::new(0., 0., 1280., 720.), &desktop);
    assert!(host.root().has_extension_copy());
    poll_job(&mut host, Rect::new(0., 0., 1280., 720.));
    let Desktop::Clipboard(writes) = desktop else {
        unreachable!()
    };
    let writes = writes.lock().unwrap();
    assert_eq!(writes.len(), 1);
    let state = host.app_state();
    assert_eq!(state.project_author_generation(), revision);
    let dest = dir.path().join("copied.json");
    fs::write(&dest, &writes[0]).unwrap();
    let rows = crate::app_ui::extensions::compute::read_metadata(&dest).unwrap();
    assert_eq!(rows.len(), targets.len());
    for (target, actual) in targets.iter().rev().zip(rows) {
        let clip = state.active_sequence().unwrap().find_clip(target.clip_id).unwrap();
        let time = mondrian_core::TimelineTime::ZERO;
        assert_eq!(
            actual,
            [
                broker::Setting::Scale(clip.transform.get_scale(time).into()),
                broker::Setting::Opacity(clip.transform.evaluate_opacity(time)),
            ]
        );
    }
    cli::manage(
        &path,
        &["revoke".into(), "studio.copy-shots".into(), "copy".into()],
    )
    .unwrap();
    activate(snapshot(&path));
    assert!(resolve(&action, &state, AppUiLocale::EnUs, None).is_err());
    ACTIVE.with(|slot| slot.take());
}

const PASTE: &str = include_str!("../../../../../docs/extensions/examples/paste-shots.json");
const PASTE_KEY: &str = "studio.paste-shots#paste";
const PASTE_GRANTS: &[&str] = &["--allow-edit", "--allow-paste"];

#[test]
fn paste_rejects_undeclared_sources_and_stale_requests_before_clipboard_access() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let step = json!({"paste_settings":["scale","opacity"]});
    for steps in [
        json!([{"paste_settings":[]}]),
        json!([{"paste_settings":["scale","scale"]}]),
        json!([step,{"set":{"position":[0,0]}}]),
        json!([step, step]),
        json!(["panel.timeline", step]),
    ] {
        let mut bad: Value = serde_json::from_str(PASTE).unwrap();
        bad["commands"][0]["steps"] = steps;
        assert!(install(&path, &bad.to_string(), PASTE_GRANTS).is_err());
    }
    let mut wasm: Value = serde_json::from_str(MODULE).unwrap();
    wasm["commands"][0]["steps"][0]["wasm"]["input"] = json!("clipboard");
    assert!(serde_json::from_value::<manifest::Package>(wasm).is_err());
    install(&path, PASTE, PASTE_GRANTS).unwrap();
    activate(snapshot(&path));
    let (state, _) = two_clips();
    let bind = || {
        let action = current().unwrap().action(&state, PASTE_KEY.into(), None);
        let Some(Request::Compute(request)) =
            resolve(&action, &state, AppUiLocale::EnUs, None).unwrap()
        else {
            panic!()
        };
        request
    };
    let clipboard = Desktop::Clipboard(Default::default());
    for text in [
        r#"{"api":1,"rows":[],"private-content":1}"#.to_owned(),
        json!({"api":1,"rows":[[{"scale":[1,1]},{"opacity":0.75}]]}).to_string(),
        format!("{DATA}{}", " ".repeat(broker::SHOT_DATA_MAX as usize)),
        DATA.replace("opacity", "rotation_degrees"),
    ] {
        clipboard.clipboard_copy(&text).unwrap();
        let (mut job, _) = bind().start(&state, &clipboard, AppUiLocale::EnUs).unwrap().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !job.poll(&state) {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        let error = job.advance(&state, AppUiLocale::EnUs).err().expect("invalid input accepted");
        assert!(!format!("{error:#}").contains("private-content"));
        assert_result(
            "studio.paste-shots",
            Permission::Paste,
            "extension-use-failed",
        );
        assert!(!last_use("studio.paste-shots", Permission::Paste)
            .unwrap()
            .contains("private-content"));
    }
    let stale = bind();
    cli::manage(
        &path,
        &["revoke".into(), "studio.paste-shots".into(), "paste".into()],
    )
    .unwrap();
    activate(snapshot(&path));
    assert!(stale.start(&state, &Picker("forbidden", None), AppUiLocale::EnUs).is_err());
    ACTIVE.with(|slot| slot.take());
}

#[test]
fn clipboard_paste_owns_its_preview_and_one_undo_even_without_preview_flag() {
    clipboard_roundtrip(&Desktop::Clipboard(Default::default()));
}

#[test]
#[ignore = "run only on an isolated desktop, replaces clipboard contents"]
fn isolated_system_clipboard_transfers_shot_settings_between_projects() {
    assert_eq!(
        std::env::var("MONDRIAN_TEST_ISOLATED_CLIPBOARD").as_deref(),
        Ok("1")
    );
    clipboard_roundtrip(&mondrian_platform::SystemPlatformService);
}

fn clipboard_roundtrip(platform: &dyn PlatformService) {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let copy = include_str!("../../../../../docs/extensions/examples/copy-shots.json");
    install(&path, copy, &["--allow-selection", "--allow-copy"]).unwrap();
    let mut paste: Value = serde_json::from_str(PASTE).unwrap();
    paste["commands"][0]["preview"] = json!(false);
    install(&path, &paste.to_string(), PASTE_GRANTS).unwrap();
    activate(snapshot(&path));
    let run = |host: &mut AppUiHost, action, platform: &dyn PlatformService| {
        let pending = PendingUiActions::default();
        pending.push(action);
        host.drain_pending_actions(&pending, Rect::new(0., 0., 1280., 720.), platform);
    };
    let invoke = |host: &mut AppUiHost, key: &str| {
        let action = current().unwrap().action(&host.app_state(), key.into(), None);
        run(host, action, platform);
    };
    let host = |state, name: &str| {
        AppUiHost::new_with_preferences_path(
            state,
            AppUiPreferences::default(),
            dir.path().join(name),
        )
    };
    let (mut source, _) = two_clips();
    source.selection.selected_clips.reverse();
    let mut source = host(source, "source");
    let (destination, targets) = two_clips();
    let mut dest = host(destination, "destination");
    let read = |host: &AppUiHost| {
        targets.map(|target| {
            let state = host.app_state();
            let t = &state.active_sequence().unwrap().find_clip(target.clip_id).unwrap().transform;
            let scale = t.get_scale(mondrian_core::TimelineTime::ZERO);
            (scale.x, scale.y)
        })
    };
    let before = read(&dest);
    let expected = [before[1], before[0]];
    assert_ne!(before, expected);
    invoke(&mut source, "studio.copy-shots#copy");
    poll_job(&mut source, Rect::new(0., 0., 1280., 720.));
    invoke(&mut dest, PASTE_KEY);
    poll_job(&mut dest, Rect::new(0., 0., 1280., 720.));
    let cancelled = dest.root().extension_preview_action().unwrap();
    run(
        &mut dest,
        crate::app::ui_actions::app_shell_close_modal_action(),
        platform,
    );
    invoke(&mut dest, PASTE_KEY);
    poll_job(&mut dest, Rect::new(0., 0., 1280., 720.));
    let confirm = dest.root().extension_preview_action().unwrap();
    assert_eq!(read(&dest), before);
    platform.clipboard_copy("unrelated clipboard text").unwrap();
    run(&mut dest, confirm.clone(), &NoopPlatformService);
    assert_eq!(read(&dest), expected);
    run(&mut dest, confirm, &NoopPlatformService);
    run(&mut dest, Action::Undo, &NoopPlatformService);
    run(&mut dest, cancelled, &NoopPlatformService);
    assert_eq!(read(&dest), before);
    ACTIVE.with(|slot| slot.take());
}

const SAVE_TOOL: &str = include_str!("../../../../../docs/extensions/examples/save-shots.json");
const SAVE_KEY: &str = "studio.save-shots#save";
pub(super) const LIST_TOOL: &str =
    include_str!("../../../../../docs/extensions/examples/shot-list.json");
pub(super) const LIST_KEY: &str = "studio.shot-list#export";
pub(super) const SAVE_GRANTS: &[&str] = &["--allow-selection", "--allow-save"];

#[test]
fn save_owns_one_output_and_revalidates_even_after_a_native_dialog() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let output = dir.path().join("output.json");
    let save = json!({"save_settings":["scale"]});
    for steps in [
        json!([{"save_settings":[]}]),
        json!([{"save_settings":["opacity","opacity"]}]),
        json!([{"save_settings":["scale"],"path":"untrusted.json"}]),
        json!([save, save]),
        json!([save, "panel.timeline"]),
        json!(["panel.timeline", save]),
        json!([save,{"copy_settings":["opacity"]}]),
        json!([save,{"set":{"opacity":0.5}}]),
    ] {
        let mut pkg: Value = serde_json::from_str(SAVE_TOOL).unwrap();
        let mut grants = SAVE_GRANTS.to_vec();
        if steps[1].get("copy_settings").is_some() {
            grants.push("--allow-copy");
        }
        if steps[1].get("set").is_some() {
            grants.push("--allow-edit");
        }
        pkg["commands"][0]["steps"] = steps;
        assert!(install(&path, &pkg.to_string(), &grants).is_err());
        assert!(!path.exists());
    }
    install(&path, SAVE_TOOL, SAVE_GRANTS).unwrap();
    activate(snapshot(&path));
    let (state, _) = two_clips();
    let prepare = || {
        let action = current().unwrap().action(&state, SAVE_KEY.into(), None);
        let Some(Request::SaveJson(task)) =
            resolve(&action, &state, AppUiLocale::EnUs, None).unwrap()
        else {
            panic!()
        };
        task
    };
    let start = |picker: Desktop| prepare().start(&state, None, AppUiLocale::EnUs, &picker);
    assert!(
        start(Desktop::Save { key: SAVE_KEY, path: None, reload: None })
            .unwrap()
            .is_none()
    );
    for invalid in [
        PathBuf::from("relative.json"),
        dir.path().join("file.txt"),
        dir.path().join("sub/../out.json"),
    ] {
        assert!(start(Desktop::Save { key: SAVE_KEY, path: Some(invalid), reload: None }).is_err());
    }
    assert!(start(Desktop::Save {
        key: SAVE_KEY,
        path: Some(output.clone()),
        reload: Some(path.clone())
    })
    .is_err());
    let stale = prepare();
    cli::manage(
        &path,
        &["revoke".into(), "studio.save-shots".into(), "save".into()],
    )
    .unwrap();
    activate(snapshot(&path));
    assert!(stale
        .start(
            &state,
            None,
            AppUiLocale::EnUs,
            &Desktop::Clipboard(Default::default())
        )
        .is_err());
    assert!(!output.exists());
    ACTIVE.with(|slot| slot.take());
}

#[test]
fn native_save_publishes_importable_settings_once_without_overwriting() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    install(&path, SAVE_TOOL, SAVE_GRANTS).unwrap();
    activate(snapshot(&path));
    let (mut state, targets) = two_clips();
    state.selection.selected_clips.reverse();
    let revision = state.project_author_generation();
    let action = current().unwrap().action(&state, SAVE_KEY.into(), None);
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        dir.path().join("prefs"),
    );
    let bounds = Rect::new(0., 0., 1280., 720.);
    let output = dir.path().join("镜头设置.JSON");
    let picker = Desktop::Save {
        key: SAVE_KEY,
        path: Some(output.clone()),
        reload: None,
    };
    let pending = PendingUiActions::default();
    pending.push(action.clone());
    pending.push(crate::app::ui_actions::app_shell_quit_action());
    assert!(!host.drain_pending_actions(&pending, bounds, &picker).quit);
    assert!(host.root().has_extension_save());
    // A second dispatch cannot present another chooser before the host
    // observes completion, even if the OS finished writing immediately.
    pending.push(action.clone());
    host.drain_pending_actions(&pending, bounds, &Desktop::Clipboard(Default::default()));
    let deadline = Instant::now() + Duration::from_secs(10);
    while host.root().has_extension_save() {
        assert!(Instant::now() < deadline);
        let _ = host.poll_background_tasks(bounds);
        std::thread::sleep(Duration::from_millis(3));
    }
    {
        let state = host.app_state();
        assert_eq!(state.project_author_generation(), revision);
        let rows = crate::app_ui::extensions::compute::read_metadata(&output).unwrap();
        assert_eq!(rows.len(), targets.len());
        for (target, row) in targets.iter().rev().zip(rows) {
            let clip = state.active_sequence().unwrap().find_clip(target.clip_id).unwrap();
            let time = mondrian_core::TimelineTime::ZERO;
            assert_eq!(
                row,
                [
                    broker::Setting::Scale(clip.transform.get_scale(time).into()),
                    broker::Setting::Opacity(clip.transform.evaluate_opacity(time)),
                ]
            );
        }
    }
    let sentinel = b"keep existing data";
    fs::write(&output, sentinel).unwrap();
    pending.push(action);
    host.drain_pending_actions(&pending, bounds, &picker);
    assert!(host.root().has_extension_save());
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(outcome) = host.root_mut().poll_extension_save() {
            assert_eq!(outcome, Err("status-extension-save-failed"));
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(3));
    }
    assert_eq!(fs::read(&output).unwrap(), sentinel);
    ACTIVE.with(|slot| slot.take());
}

#[test]
fn slow_clipboard_read_is_bounded_and_late_results_cannot_open_a_preview() {
    use std::sync::mpsc;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    install(&path, PASTE, PASTE_GRANTS).unwrap();
    activate(snapshot(&path));
    let (state, _) = two_clips();
    let revision = state.project_author_generation();
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        dir.path().join("prefs"),
    );
    let bounds = Rect::new(0., 0., 1280., 720.);
    let pending = PendingUiActions::default();
    let timeout = Duration::from_secs(10);
    for revoke in [false, true] {
        let (started, start) = mpsc::channel();
        let (release, blocked) = mpsc::channel();
        let reader: ClipboardRead = Box::new(move || {
            started.send(std::thread::current().id()).unwrap();
            blocked.recv_timeout(timeout).unwrap();
            Ok(Some(DATA.to_owned()))
        });
        let desktop = Desktop::Deferred(std::sync::Mutex::new(Some(reader)));
        let request = current().unwrap().action(&host.app_state(), PASTE_KEY.into(), None);
        pending.push(request.clone());
        host.drain_pending_actions(&pending, bounds, &desktop);
        assert_ne!(
            start.recv_timeout(timeout).unwrap(),
            std::thread::current().id()
        );
        assert!(host.root().has_extension_job());
        if revoke {
            cli::manage(
                &path,
                &["revoke".into(), "studio.paste-shots".into(), "paste".into()],
            )
            .unwrap();
            activate(snapshot(&path));
        } else {
            pending.push(crate::app::ui_actions::app_shell_close_modal_action());
            host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        }
        poll_job(&mut host, bounds);
        assert!(clipboard_busy());
        assert!(host.root().extension_preview_action().is_none());
        if !revoke {
            assert_result(
                "studio.paste-shots",
                Permission::Paste,
                "extension-use-cancelled",
            );
            // A cancelled operation still owns the OS slot. A second read
            // would consume the same one-shot reader and panic.
            pending.push(request);
            host.drain_pending_actions(&pending, bounds, &desktop);
            assert!(!host.root().has_extension_job());
            pending.push(crate::app::ui_actions::app_shell_quit_action());
            assert!(!host.drain_pending_actions(&pending, bounds, &desktop).quit);
        }
        release.send(()).unwrap();
        let deadline = Instant::now() + timeout;
        while clipboard_busy() {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        host.poll_background_tasks(bounds);
        assert!(host.root().extension_preview_action().is_none());
        assert_eq!(host.app_state().project_author_generation(), revision);
    }
    ACTIVE.with(|slot| slot.take());
}

#[test]
fn shot_list_is_a_scoped_ordered_report_not_an_edit_or_a_settings_file() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    for grants in [&SAVE_GRANTS[..1], &SAVE_GRANTS[1..]] {
        assert!(install(&path, LIST_TOOL, grants).is_err());
    }
    for steps in [
        json!([{"save_shot_list":[]}]),
        json!([{"save_shot_list":["track_locked","track_locked"]}]),
        json!([{"save_shot_list":["project_path"]}]),
        json!([{"save_shot_list":["duration"],"path":"x.json"}]),
        json!([{"save_shot_list":["scale"]},{"save_settings":["scale"]}]),
        json!([{"save_shot_list":["track_kind"]},"panel.timeline"]),
        json!([{"copy_settings":["scale"]}]),
    ] {
        let mut package: Value = serde_json::from_str(LIST_TOOL).unwrap();
        let copy = steps[0].get("copy_settings").is_some();
        package["commands"][0]["steps"] = steps;
        let grants = if copy {
            &["--allow-selection", "--allow-copy"][..]
        } else {
            SAVE_GRANTS
        };
        assert!(install(&path, &package.to_string(), grants).is_err());
        assert!(!path.exists());
    }
    let mut pkg: Value = serde_json::from_str(LIST_TOOL).unwrap();
    pkg["commands"][0]["steps"][0]["save_shot_list"] = json!(["duration", "track_locked"]);
    install(&path, &pkg.to_string(), SAVE_GRANTS).unwrap();
    activate(snapshot(&path));
    let mut state = mixed_selection();
    let action = current().unwrap().action(&state, LIST_KEY.into(), None);
    let prepare = |s: &AppState| {
        let Some(Request::SaveJson(task)) = resolve(&action, s, AppUiLocale::EnUs, None).unwrap()
        else {
            panic!()
        };
        task
    };
    let output = dir.path().join("list.json");
    let picker = Desktop::Save {
        key: LIST_KEY,
        path: Some(output.clone()),
        reload: None,
    };
    let pending = prepare(&state);
    state.selection.selected_clips.reverse();
    assert!(pending.start(&state, None, AppUiLocale::EnUs, &picker).is_err());
    assert!(!output.exists());
    state.selection.selected_clips.reverse();
    let revision = state.project_author_generation();
    let publication = prepare(&state)
        .start(&state, None, AppUiLocale::EnUs, &picker)
        .unwrap()
        .unwrap();
    publication.finish().unwrap();
    let owner = LIST_KEY.split_once('#').unwrap().0;
    assert_result(owner, Permission::Save, "extension-use-completed");
    assert!(!last_use(owner, Permission::Save).unwrap().contains("list.json"));
    let data = fs::read(output).unwrap();
    let span = json!({"numerator":"3","denominator":"2"});
    assert_eq!(
        serde_json::from_slice::<Value>(&data).unwrap(),
        json!({
            "api":1,"kind":"shot_list","columns":["duration","track_locked"],
            "rows":[[span,false],[span,true]]
        })
    );
    assert!(broker::decode_shot_data(&data).is_err());
    assert_eq!(revision, state.project_author_generation());
    ACTIVE.with(|slot| slot.take());
}

#[test]
fn issued_copy_leaves_ui_responsive_and_reports_failure_even_after_reload() {
    use std::sync::mpsc;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    install(
        &path,
        include_str!("../../../../../docs/extensions/examples/copy-shots.json"),
        &["--allow-selection", "--allow-copy"],
    )
    .unwrap();
    install(&path, PASTE, PASTE_GRANTS).unwrap();
    activate(snapshot(&path));
    let (state, _) = two_clips();
    let revision = state.project_author_generation();
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        dir.path().join("prefs"),
    );
    let bounds = Rect::new(0., 0., 1280., 720.);
    let pending = PendingUiActions::default();
    let timeout = Duration::from_secs(10);
    let (started, start) = mpsc::channel();
    let (release, blocked) = mpsc::channel();
    let writer: ClipboardWrite = Box::new(move |text| {
        let data: Value = serde_json::from_str(text).unwrap();
        started.send((std::thread::current().id(), data)).unwrap();
        blocked.recv_timeout(timeout).unwrap();
        Err(ClipboardError::WriteFailed)
    });
    let desktop = Desktop::DeferredWrite(std::sync::Mutex::new(Some(writer)));
    let copy = current()
        .unwrap()
        .action(&host.app_state(), "studio.copy-shots#copy".into(), None);
    pending.push(copy.clone());
    host.drain_pending_actions(&pending, bounds, &desktop);
    let (thread, data) = start.recv_timeout(timeout).unwrap();
    assert_ne!(thread, std::thread::current().id());
    assert_eq!(
        data["rows"].as_array().unwrap().len(),
        host.app_state().selection.selected_clips.len()
    );
    assert!(clipboard_busy());
    assert!(host.root().has_extension_job());
    pending.push(copy);
    pending.push(current().unwrap().action(&host.app_state(), PASTE_KEY.into(), None));
    host.drain_pending_actions(&pending, bounds, &desktop);
    assert!(host.root().has_extension_copy());
    assert!(host.root_mut().poll_extension_copy().is_none());
    activate(snapshot(&path));
    host.root_mut().retire_extension_requests();
    pending.push(crate::app::ui_actions::app_shell_quit_action());
    assert!(!host.drain_pending_actions(&pending, bounds, &desktop).quit);
    release.send(()).unwrap();
    let deadline = Instant::now() + timeout;
    while clipboard_busy() {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    // A finished OS call still has an undelivered outcome.
    assert!(host.root().has_extension_copy());
    loop {
        if let Some(status) = host.root_mut().poll_extension_copy() {
            assert_eq!(status, Err("status-extension-copy-failed"));
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert!(!host.root().has_extension_job());
    assert_eq!(host.app_state().project_author_generation(), revision);
    ACTIVE.with(|slot| slot.take());
}

#[test]
fn reload_during_clipboard_preparation_retires_both_directions_before_dispatch() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    install(
        &path,
        include_str!("../../../../../docs/extensions/examples/copy-shots.json"),
        &["--allow-copy", "--allow-selection"],
    )
    .unwrap();
    install(&path, PASTE, PASTE_GRANTS).unwrap();
    activate(snapshot(&path));
    let (mut state, _) = two_clips();
    let desktop = Desktop::ReloadOnPrepare(path.clone());
    let copy = |state: &AppState| {
        let action = current().unwrap().action(state, "studio.copy-shots#copy".into(), None);
        let Some(Request::CopySettings(request)) =
            resolve(&action, state, AppUiLocale::EnUs, None).unwrap()
        else {
            panic!()
        };
        request
    };
    let old = copy(&state);
    state.selection.selected_clips.reverse();
    // This adapter panics if a stale request even prepares the service.
    assert!(old.start(&state, None, &Picker("unreachable", None)).is_err());
    assert!(copy(&state).start(&state, None, &desktop).is_err());
    assert!(!clipboard_busy());
    assert!(last_use("studio.copy-shots", Permission::Copy).is_none());

    let action = current().unwrap().action(&state, PASTE_KEY.into(), None);
    let Some(Request::Compute(task)) = resolve(&action, &state, AppUiLocale::EnUs, None).unwrap()
    else {
        panic!()
    };
    assert!(task.start(&state, &desktop, AppUiLocale::EnUs).is_err());
    assert!(!clipboard_busy());
    assert!(last_use("studio.paste-shots", Permission::Paste).is_none());
    ACTIVE.with(|slot| slot.take());
}

#[test]
fn permission_activity_tracks_dispatch_scope_and_cannot_cross_a_changed_inventory() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let mut pkg: Value = serde_json::from_str(include_str!(
        "../../../../../docs/extensions/examples/copy-shots.json"
    ))
    .unwrap();
    pkg["optional_permissions"] = json!(["copy"]);
    install(&path, &pkg.to_string(), &["--allow-selection"]).unwrap();
    let saved = fs::read(&path).unwrap();
    let base = storage::inspect(&path, None).unwrap().0;
    let (state, _) = two_clips();
    let session = state.authoring_session_id().unwrap();
    let id = "studio.copy-shots";
    let grant = |scope| {
        let mut inventory = base.inventory.clone();
        inventory.packages[0].grant_temporary(Permission::Copy, scope).unwrap();
        activate(base.reproject(inventory).unwrap());
    };
    let send = || {
        let action = current().unwrap().action(&state, format!("{id}#copy"), None);
        let Some(Request::CopySettings(request)) =
            resolve(&action, &state, AppUiLocale::EnUs, None).unwrap()
        else {
            panic!()
        };
        request.start(&state, None, &Desktop::Clipboard(Default::default())).unwrap()
    };
    let finish = |publication| {
        let mut pending = Some(publication);
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(result) = CopyPublication::poll(&mut pending) {
                result.unwrap();
                break;
            }
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
    };
    grant(Some(session));
    let first = send();
    let labels = review::labels(AppUiLocale::EnUs).unwrap();
    let record = last_use(id, Permission::Copy).unwrap();
    assert!(record.contains(&labels.text("extension-use-project")));
    assert_eq!(record.split(" · ").nth(1), Some("copy"));
    let deadline = Instant::now() + Duration::from_secs(10);
    while clipboard_busy() {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    grant(None);
    let second = send();
    finish(first);
    assert_result(id, Permission::Copy, "extension-use-pending");
    finish(second);
    assert_result(id, Permission::Copy, "extension-use-completed");
    assert!(last_use(id, Permission::Copy)
        .unwrap()
        .contains(&labels.text("extension-use-load")));
    assert!(last_use(id, Permission::Selection).is_none());
    assert_eq!(fs::read(&path).unwrap(), saved);
    // Manager reopen rotates the activation but keeps the same saved source.
    activate(storage::inspect(&path, current().as_deref()).unwrap().0);
    assert_result(id, Permission::Copy, "extension-use-completed");
    cli::manage(&path, &["grant".into(), id.into(), "copy".into()]).unwrap();
    activate(storage::inspect(&path, None).unwrap().0);
    assert!(last_use(id, Permission::Copy).is_none());
    finish(send());
    assert!(last_use(id, Permission::Copy)
        .unwrap()
        .contains(&labels.text("extension-use-saved")));
    ACTIVE.with(|slot| slot.take());
}
