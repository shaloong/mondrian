use super::*;
use crate::app_ui::extensions::{broker, layout};
const SOURCE: &str = include_str!("../../../../../docs/extensions/examples/transform-panel.json");
const GRANTS: &[&str] = &["--allow-edit", "--allow-selection"];

fn call(state: &AppState, id: &str) -> Invocation {
    let Action::Custom { payload, .. } =
        current().unwrap().action(state, format!("studio.transform#{id}"), None)
    else {
        panic!()
    };
    serde_json::from_value(payload).unwrap()
}

#[test]
fn selection_and_edit_are_distinct_grants_and_layout_is_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    for flags in [&[][..], &GRANTS[0..1], &GRANTS[1..]] {
        assert!(install(&path, SOURCE, flags).is_err());
    }
    let mut p: Value = serde_json::from_str(SOURCE).unwrap();
    let original = p.clone();
    for bad in [
        json!({"row":[]}),
        json!({"button":"unknown"}),
        json!({"value":"project_path"}),
        json!({"row":vec![json!({"button":"inset"});9]}),
        json!({"column":vec![json!({"row":vec![json!({"value":"opacity"});8]});4]}),
        json!({"row":[{"row":[{"row":[{"row":[{"row":[{"button":"inset"}]}]}]}]}]}),
    ] {
        p["windows"][0]["layout"] = bad;
        assert!(install(&path, &p.to_string(), GRANTS).is_err());
    }
    p = original;
    p["windows"][0]["buttons"] = json!(["inset"]);
    assert!(install(&path, &p.to_string(), GRANTS).is_err());
    p["windows"][0]["buttons"] = json!([]);
    p["windows"][0]["dock"] = json!(false);
    assert!(install(&path, &p.to_string(), GRANTS).is_err());
    p["windows"][0]["dock"] = json!(true);
    p["commands"][2]["steps"] = json!([{"command":"smaller"},{"set":{"scale":[1,1]}}]);
    assert!(install(&path, &p.to_string(), GRANTS).is_err());
    p["commands"] = json!([{"id":"go","title":"Go","steps":["panel.timeline"]}]);
    p["translations"] = json!([]);
    p["windows"][0]["layout"] = json!({"column":[{"value":"scale"},{"button":"go"}]});
    assert!(install(&path, &p.to_string(), &["--allow-edit"]).is_err());
    install(&path, &p.to_string(), &["--allow-selection"]).unwrap();
}

#[test]
fn broker_rejects_stale_and_out_of_scope_replies_before_mutation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    install(&path, SOURCE, GRANTS).unwrap();
    activate(snapshot(&path)).unwrap();
    let (mut state, selected) = selected_clip_state();
    let revision = state.project_author_generation();
    let invocation = call(&state, "inset");
    let begin = |state: &AppState| broker::Request::begin(&invocation, state, None).unwrap();
    let selection = serde_json::to_value(begin(&state).selection).unwrap();
    assert_eq!(selection.as_object().unwrap().len(), 2);
    assert_eq!(selection["values"].as_array().unwrap().len(), 2);
    assert!(selection["values"][0]["scale"].is_array());
    assert!(selection["values"][1]["opacity"].is_number());
    assert!(serde_json::from_value::<broker::Proposal>(
        json!({"api":1,"writes":[],"clip":"other"})
    )
    .is_err());
    for bad in [
        json!({"api":0,"writes":[{"scale":[1,1]},{"opacity":0.5}]}),
        json!({"api":1,"writes":[{"scale":[1,1]}]}),
        json!({"api":1,"writes":[{"scale":[1,1]},{"opacity":1.2}]}),
        json!({"api":1,"writes":[{"scale":[1,1]},{"position":[2,3]}]}),
        json!({"api":1,"writes":[{"scale":[1,1]},{"scale":[2,3]}]}),
    ] {
        assert!(begin(&state)
            .finish(&state, None, serde_json::from_value(bad).unwrap())
            .is_err());
    }
    let reply = begin(&state).evaluate().unwrap();
    let request = begin(&state);
    state.selection.selected_clips.clear();
    assert!(request.finish(&state, None, reply).is_err());
    state.selection.selected_clips.push(selected);
    let reply = begin(&state).evaluate().unwrap();
    let request = begin(&state);
    storage::manage(&path, &["disable".into(), "studio.transform".into()]).unwrap();
    activate(snapshot(&path)).unwrap();
    assert!(request.finish(&state, None, reply).is_err());
    assert_eq!(state.project_author_generation(), revision);
    ACTIVE.with(|slot| slot.take());
}

fn sample(state: &AppState) -> [broker::Setting; 2] {
    let target = broker::EditTarget::capture(state).unwrap();
    [broker::Field::Scale, broker::Field::Opacity].map(|field| target.sample(state, field).unwrap())
}

fn check_inset(wasm: bool) {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    install(&path, SOURCE, GRANTS).unwrap();
    activate(snapshot(&path)).unwrap();
    let (state, _) = selected_clip_state();
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        dir.path().join("prefs"),
    );
    let pending = PendingUiActions::default();
    let bounds = Rect::new(0., 0., 1280., 720.);
    let run = |host: &mut AppUiHost, a: Action| {
        pending.push(a);
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    };
    let snapshot = current().unwrap();
    let larger = snapshot.action(&host.app_state(), "studio.transform#larger".into(), None);
    run(&mut host, larger);
    let before = sample(&host.app_state());
    let [broker::Setting::Scale([x, y]), broker::Setting::Opacity(a)] = before else {
        panic!()
    };
    let action = if wasm {
        let request =
            broker::Request::begin(&call(&host.app_state(), "inset"), &host.app_state(), None)
                .unwrap();
        let reply = run_wasm(&request.selection);
        request.finish(&host.app_state(), None, reply).unwrap()
    } else {
        let p = &snapshot.inventory.packages[0].package;
        let l = Localizer::new(AppUiLocale::ZhCn).unwrap();
        let content = layout::project(&snapshot, p, &p.windows[0], &host.app_state(), &l);
        let _widget = content.widget();
        let layout::Content::Column(nodes) = content else {
            panic!()
        };
        assert!(matches!(&nodes[0],layout::Content::Value(v) if v.contains('%')));
        assert!(matches!(&nodes[1],layout::Content::Row(row) if row.len()==2));
        let layout::Content::Button((title, invoke, true)) = &nodes[3] else {
            panic!()
        };
        assert_eq!(title, "缩小并淡化");
        invoke.clone()
    };
    run(&mut host, action);
    let after = [
        broker::Setting::Scale([x * 0.5, y * 0.5]),
        broker::Setting::Opacity(a * 0.8),
    ];
    assert_eq!(sample(&host.app_state()), after);
    run(&mut host, Action::Undo);
    assert_eq!(sample(&host.app_state()), before);
    run(&mut host, Action::Redo);
    assert_eq!(sample(&host.app_state()), after);
    ACTIVE.with(|slot| slot.take());
}

#[test]
fn panel_reads_live_values_and_adjusts_them_in_one_undo_step() {
    check_inset(false);
}

#[test]
#[ignore = "requires Python with wasmtime 51.0.0"]
fn wasm_selection_to_authoring_roundtrip() {
    check_inset(true);
}

fn run_wasm(selection: &broker::Selection) -> broker::Proposal {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    let script =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/probe_extension_wasm.py");
    let mut child =
        Command::new(std::env::var_os("MONDRIAN_TEST_PYTHON").unwrap_or_else(|| "python3".into()))
            .arg("-B")
            .arg(script)
            .arg("--author")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&serde_json::to_vec(selection).unwrap())
        .unwrap();
    let reply = child.wait_with_output().unwrap();
    assert!(reply.status.success() && reply.stdout.len() <= 4096);
    serde_json::from_slice(&reply.stdout).unwrap()
}
