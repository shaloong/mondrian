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
    let path = dir.path().join("timing");
    p["windows"][0]["layout"] = json!({"value":"timeline_start"});
    assert!(install(&path, &p.to_string(), &[]).is_err());
    install(&path, &p.to_string(), &["--allow-selection"]).unwrap();
    let s = snapshot(&path);
    let pkg = &s.inventory.packages[0].package;
    let (state, _) = selected_clip_state();
    let l = Localizer::new(AppUiLocale::EnUs).unwrap();
    let layout::Content::Value(text) = layout::project(&s, pkg, &pkg.windows[0], &state, &l) else {
        panic!()
    };
    assert!(text.starts_with(&l.text("extension-timeline-start")) && !text.ends_with('—'));
    let path = dir.path().join("invalid");
    p["commands"][0]["steps"] = json!([{"set":{"timeline_start":1}}]);
    assert!(install(&path, &p.to_string(), GRANTS).is_err());
}

#[test]
fn broker_rejects_stale_and_out_of_scope_replies_before_mutation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    install(&path, SOURCE, GRANTS).unwrap();
    assert_eq!(activate(snapshot(&path)), LanguageUpdate::Current);
    let (mut state, selected) = selected_clip_state();
    let revision = state.project_author_generation();
    let invocation = call(&state, "inset");
    let begin = |state: &AppState| broker::Request::begin(&invocation, state, None).unwrap();
    let selection = serde_json::to_value(&begin(&state).selections[0]).unwrap();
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
            .finish(&state, None, vec![serde_json::from_value(bad).unwrap()])
            .is_err());
    }
    let reply = begin(&state).evaluate().unwrap();
    let request = begin(&state);
    state.selection.selected_clips.clear();
    assert!(request.finish(&state, None, reply).is_err());
    state.selection.selected_clips.push(selected);
    let reply = begin(&state).evaluate().unwrap();
    let request = begin(&state);
    cli::manage(&path, &["disable".into(), "studio.transform".into()]).unwrap();
    assert_eq!(activate(snapshot(&path)), LanguageUpdate::Current);
    assert!(request.finish(&state, None, reply).is_err());
    assert_eq!(state.project_author_generation(), revision);
    ACTIVE.with(|slot| slot.take());
}

fn sample(state: &AppState) -> [broker::Setting; 2] {
    let seq = state.active_sequence().unwrap();
    let clip = seq.find_clip(state.selection.selected_clips[0].clip_id).unwrap();
    let time = state.current_timeline_time().unwrap().unwrap_or(seq.playhead);
    let visual = broker::Visual::at(clip, time).unwrap();
    [broker::Field::Scale, broker::Field::Opacity].map(|field| visual.sample(field).unwrap())
}

fn check_inset(wasm: bool) {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    install(&path, SOURCE, GRANTS).unwrap();
    assert_eq!(activate(snapshot(&path)), LanguageUpdate::Current);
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
        let reply = vec![run_wasm(&request.selections[0])];
        request.finish(&host.app_state(), None, reply).unwrap()
    } else {
        let p = &snapshot.inventory.packages[0].package;
        let l = Localizer::new(AppUiLocale::ZhCn).unwrap();
        let content = layout::project(&snapshot, p, &p.windows[0], &host.app_state(), &l);
        let panel = super::dock::panel_id("studio.transform", "tools");
        run(
            &mut host,
            Action::FocusPanel(mondrian_editor_state::state::PanelKind::Extension(panel)),
        );
        let mount = panel_surface(host.root().dock(), panel).expect("mounted transform panel");
        let _widget = content.widget(mount);
        let layout::Content::Column(nodes) = content else {
            panic!()
        };
        assert!(matches!(&nodes[0],layout::Content::Value(v) if v.contains('%')));
        assert!(matches!(&nodes[1],layout::Content::Row(row) if row.len()==2));
        let layout::Content::Button(layout::Control { id, row: (title, _, true) }) = &nodes[3]
        else {
            panic!()
        };
        assert_eq!(title, "缩小并淡化");
        assert_eq!(id, "inset");
        super::dock::invoke(mount, id)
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

// Use distinct source values and consecutive placements. A result applied to
// the wrong clip or an implementation that reuses the first value must fail.
fn two_clips() -> (AppState, [crate::app::SelectedClipRef; 2]) {
    use mondrian_core::{
        types::{AssetId, Color},
        FramePosition, TimelineTime,
    };
    use mondrian_timeline::{Clip, Sequence};
    let mut state = AppState::new();
    let mut sequence = Sequence::new("multi");
    let duration =
        TimelineTime::from_frame_position(FramePosition::new(20, sequence.time_base())).unwrap();
    let targets = [(TimelineTime::ZERO, 2.), (duration, 4.)].map(|(start, scale)| {
        let mut clip = Clip::new_solid_color(
            AssetId::new(),
            Color::from_rgba8(40, 50, 60, 255),
            start,
            duration,
        )
        .unwrap();
        clip.transform.set_scale([scale, scale].into());
        let selected = crate::app::SelectedClipRef {
            track_id: sequence.video_tracks[0].id,
            clip_id: clip.id,
            is_video_track: true,
        };
        sequence.video_tracks[0].add_clip(clip).unwrap();
        selected
    });
    state.test_set_sequence(Some(sequence));
    state.selection.selected_clips = targets.to_vec();
    (state, targets)
}

fn multi_roundtrip(worker: Option<&Path>) {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    install(&path, SOURCE, GRANTS).unwrap();
    assert_eq!(activate(snapshot(&path)), LanguageUpdate::Current);
    let (mut state, targets) = two_clips();
    let snap = current().unwrap();
    let action = snap.action(&state, "studio.transform#smaller".into(), None);
    let single = snap.action(&state, "studio.transform#inset".into(), None);
    assert!(resolve(&single, &state, AppUiLocale::EnUs, None).is_err());
    let invocation = call(&state, "smaller");
    let begin = |state: &AppState| broker::Request::begin(&invocation, state, None).unwrap();
    let revision = state.project_author_generation();
    let mut partial = begin(&state).evaluate().unwrap();
    partial.pop();
    assert!(begin(&state).finish(&state, None, partial).is_err());
    let mut invalid = begin(&state).evaluate().unwrap();
    invalid[1] = serde_json::from_value(json!({"api":1,"writes":[{"opacity":0.2}]})).unwrap();
    assert!(begin(&state).finish(&state, None, invalid).is_err());
    let request = begin(&state);
    let reply = request.evaluate().unwrap();
    state.selection.selected_clips.reverse();
    assert!(request.finish(&state, None, reply).is_err());
    state.selection.selected_clips = vec![targets[0], targets[0]];
    assert!(resolve(&action, &state, AppUiLocale::EnUs, None).is_err());
    state.selection.selected_clips = targets.to_vec();
    assert_eq!(state.project_author_generation(), revision);

    let action = if let Some(worker) = worker {
        let request = begin(&state);
        let inputs = request
            .selections
            .iter()
            .flat_map(|s| {
                let v = serde_json::to_value(s).unwrap();
                serde_json::from_value::<[f32; 2]>(v["values"][0]["scale"].clone()).unwrap()
            })
            .collect::<Vec<_>>();
        // (func (export "transform") (param i32 f32) (result f32)
        //   local.get 1 f32.const 0.5 f32.mul)
        let module=b"\0asm\x01\0\0\0\x01\x07\x01\x60\x02\x7f\x7d\x01\x7d\x03\x02\x01\0\x07\x0d\x01\x09transform\0\0\x0a\x0c\x01\x0a\0\x20\x01\x43\0\0\0\x3f\x94\x0b";
        let result = mondrian_extension_runtime::evaluate(
            worker,
            module,
            2,
            &inputs,
            &std::sync::atomic::AtomicBool::new(false),
        )
        .unwrap();
        let proposals = result
            .chunks_exact(2)
            .map(|scale| {
                serde_json::from_value(json!({"api":1,"writes":[{"scale":scale}]})).unwrap()
            })
            .collect();
        request.finish(&state, None, proposals).unwrap()
    } else {
        action
    };
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        dir.path().join("prefs"),
    );
    let pending = PendingUiActions::default();
    let run = |host: &mut AppUiHost, action| {
        pending.push(action);
        host.drain_pending_actions(
            &pending,
            Rect::new(0., 0., 1280., 720.),
            &NoopPlatformService,
        );
        targets.map(|t| {
            host.app_state()
                .active_sequence()
                .unwrap()
                .find_clip(t.clip_id)
                .unwrap()
                .transform
                .get_scale(mondrian_core::TimelineTime::ZERO)
                .x
        })
    };
    assert_eq!(run(&mut host, action), [1., 2.]);
    assert_eq!(run(&mut host, Action::Undo), [2., 4.]);
    assert_eq!(run(&mut host, Action::Redo), [1., 2.]);
    ACTIVE.with(|slot| slot.take());
}

#[test]
fn multiple_clips_commit_once_and_reject_partial_or_reordered_replies() {
    multi_roundtrip(None);
}

#[test]
#[ignore = "requires a built mondrian-extension-worker"]
fn controlled_worker_to_multiple_clips() {
    let binary = std::env::var_os("MONDRIAN_EXTENSION_WORKER").unwrap();
    multi_roundtrip(Some(Path::new(&binary)));
}

#[test]
fn preview_is_host_owned_cancelable_and_confirms_one_atomic_edit() {
    use crate::app_ui::action_queue::PendingUiActions;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    install(&path, SOURCE, GRANTS).unwrap();
    assert_eq!(activate(snapshot(&path)), LanguageUpdate::Current);
    let (mut state, targets) = two_clips();
    let revision = state.project_author_generation();
    let snap = current().unwrap();
    let action = snap.action(&state, "studio.transform#review".into(), None);
    let open = |state: &AppState| {
        let Some(Request::Preview(dialog)) =
            resolve(&action, state, AppUiLocale::ZhCn, None).unwrap()
        else {
            panic!()
        };
        dialog
    };
    let cancelled = open(&state);
    let stale = cancelled.approval();
    drop(cancelled);
    let mut dialog = open(&state);
    dialog.view.layout(Rect::new(0., 0., 530., 320.));
    let apply = dialog.approval();
    assert!(dialog.confirm(&stale, &state).is_err());
    assert_eq!(state.project_author_generation(), revision);
    state.selection.selected_clips.reverse();
    assert!(dialog.confirm(&apply, &state).is_err());
    state.selection.selected_clips = targets.to_vec();
    assert_eq!(activate(snapshot(&path)), LanguageUpdate::Current);
    assert!(dialog.confirm(&apply, &state).is_err());
    assert_eq!(state.project_author_generation(), revision);
    let action = current().unwrap().action(&state, "studio.transform#review".into(), None);
    let Some(Request::Preview(mut dialog)) =
        resolve(&action, &state, AppUiLocale::EnUs, None).unwrap()
    else {
        panic!()
    };
    let apply = dialog.approval();
    let steps = dialog.confirm(&apply, &state).unwrap();
    assert!(dialog.confirm(&apply, &state).is_err());
    assert_eq!(steps.len(), 1);
    assert_eq!(state.project_author_generation(), revision);
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        dir.path().join("prefs"),
    );
    let pending = PendingUiActions::default();
    let read = |host: &AppUiHost| {
        targets.map(|t| {
            let state = host.app_state();
            let tr = &state.active_sequence().unwrap().find_clip(t.clip_id).unwrap().transform;
            let time = mondrian_core::TimelineTime::ZERO;
            (tr.get_scale(time).x, tr.evaluate_opacity(time))
        })
    };
    let before = read(&host);
    let bounds = Rect::new(0., 0., 1100., 720.);
    for step in steps {
        pending.push(step);
    }
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert_eq!(
        read(&host),
        before.map(|(scale, opacity)| (scale * 0.5, opacity * 0.8))
    );
    // Committed edits belong to the project. Neither history nor reopening
    // the saved sequence should need the package or replay its invocation.
    let edited = host.app_state().active_sequence().unwrap().clone();
    let archive = dir.path().join("review.mdp");
    host.with_validation_app_state_mut(|state| state.save_project_file_as(archive.clone()))
        .unwrap();
    let retired =
        current()
            .unwrap()
            .action(&host.app_state(), "studio.transform#review".into(), None);
    assert!(matches!(
        resolve(&retired, &host.app_state(), AppUiLocale::EnUs, None).unwrap(),
        Some(Request::Preview(_))
    ));
    cli::manage(&path, &["remove".into(), "studio.transform".into()]).unwrap();
    assert_eq!(activate(snapshot(&path)), LanguageUpdate::Current);
    assert!(current().unwrap().active_package("studio.transform").is_none());
    assert!(resolve(&retired, &host.app_state(), AppUiLocale::EnUs, None).is_err());
    pending.push(Action::Undo);
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert_eq!(read(&host), before);
    pending.push(Action::Redo);
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    let check = |state: &AppState| {
        assert!(state.active_sequence().unwrap().author_state_eq_ignoring_revision(&edited));
    };
    check(&host.app_state());
    drop(host);

    let mut reopened = AppState::new();
    reopened.open_project_file(archive).unwrap();
    check(&reopened);
    assert!(!reopened.can_undo_action() && !reopened.can_redo_action());
    reopened.selection.selected_clips = targets.to_vec();
    assert!(resolve(&retired, &reopened, AppUiLocale::EnUs, None).is_err());
    ACTIVE.with(|slot| slot.take());
}

#[test]
fn preview_is_inherited_by_callers_and_requires_an_edit() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let mut p: Value = serde_json::from_str(SOURCE).unwrap();
    p["commands"].as_array_mut().unwrap().push(json!({
        "id":"check","title":"Check","steps":["panel.timeline"],"preview":true
    }));
    assert!(install(&path, &p.to_string(), GRANTS).is_err());
    *p["commands"].as_array_mut().unwrap().last_mut().unwrap() = json!({
        "id":"check","title":"Check","steps":["panel.timeline",{"command":"review"}]
    });
    install(&path, &p.to_string(), GRANTS).unwrap();
    assert_eq!(activate(snapshot(&path)), LanguageUpdate::Current);
    let (state, _) = selected_clip_state();
    let action = current().unwrap().action(&state, "studio.transform#check".into(), None);
    assert!(matches!(
        resolve(&action, &state, AppUiLocale::EnUs, None).unwrap(),
        Some(Request::Preview(_))
    ));
    ACTIVE.with(|slot| slot.take());
}

const MODULE: &str = include_str!("../../../../../docs/extensions/examples/wasm-scale.json");
const COMPUTE_GRANTS: &[&str] = &["--allow-selection", "--allow-edit", "--allow-compute"];

#[test]
fn compute_is_separately_granted_and_cannot_mix_with_other_writes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    for omit in 0..COMPUTE_GRANTS.len() {
        let mut grants = COMPUTE_GRANTS.to_vec();
        grants.remove(omit);
        assert!(install(&path, MODULE, &grants).is_err());
        assert!(!path.exists());
    }
    let original: Value = serde_json::from_str(MODULE).unwrap();
    for bad in [
        json!({"set":{"opacity":0.5}}),
        json!({"adjust":{"rotation_degrees":90}}),
        original["commands"][0]["steps"][0].clone(),
    ] {
        let mut p = original.clone();
        p["commands"][0]["steps"].as_array_mut().unwrap().push(bad);
        assert!(install(&path, &p.to_string(), COMPUTE_GRANTS).is_err());
    }
    for fields in [json!([]), json!(["scale", "scale"]), json!(["project"])] {
        let mut p = original.clone();
        p["commands"][0]["steps"][0]["wasm"]["fields"] = fields;
        assert!(install(&path, &p.to_string(), COMPUTE_GRANTS).is_err());
    }
    install(&path, MODULE, COMPUTE_GRANTS).unwrap();
    let mut update = original;
    update["revision"] = 2.into();
    assert!(install(&path, &update.to_string(), GRANTS).is_err());
    assert_eq!(snapshot(&path).inventory.packages[0].package.revision, 1);
}

#[test]
#[ignore = "requires a built sibling mondrian-extension-worker"]
fn package_computes_off_thread_then_requires_host_review() {
    verify_guest_review(MODULE, "studio.scale#reduce", 1.0);
}

#[test]
#[ignore = "requires Rust wasm32v1-none, Python, the editor and the extension worker"]
fn rust_sdk_builds_a_reviewable_multi_field_tool() {
    let package = build_guest("rust-inset", "studio.inset");
    verify_guest_review(&package, "studio.inset#inset", 0.8);
}

#[test]
#[ignore = "requires Rust wasm32v1-none, Python, the editor and the extension worker"]
fn rust_batch_v1_matches_the_first_clip_in_one_review() {
    let package = build_guest("rust-match", "studio.match");
    verify_guest_batch(&package, "studio.match#match", |before| {
        assert_ne!(before[0].0, before[1].0);
        before.map(|(_, _, opacity)| (before[0].0, before[0].1, opacity))
    });
}

#[test]
#[ignore = "requires Rust wasm32v1-none, Python, the editor and the extension worker"]
fn rust_batch_matches_the_earliest_clip_even_with_reversed_selection() {
    let package = build_guest("rust-earliest", "studio.earliest");
    verify_time_projection(&package);
    let (mut state, targets) = two_clips();
    state.selection.selected_clips.reverse();
    verify_guest_selection(
        &package,
        "studio.earliest#match",
        state,
        targets,
        |before| {
            assert_ne!(before[0].0, before[1].0);
            before.map(|(_, _, opacity)| (before[0].0, before[0].1, opacity))
        },
    );
}

fn verify_time_projection(package: &str) {
    use mondrian_extension_runtime::batch::{self, Time};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let mut pkg: Value = serde_json::from_str(package).unwrap();
    pkg["commands"][0]["steps"][0]["wasm"]["abi"]["batch_v1"]["reads"] =
        json!(["timeline_end", "timeline_start", "duration"]);
    let pkg = pkg.to_string();
    assert!(install(&path, &pkg, &["--allow-edit", "--allow-compute"]).is_err());
    install(&path, &pkg, COMPUTE_GRANTS).unwrap();
    activate(snapshot(&path));
    let (state, targets) = two_clips();
    let Action::Custom { payload, .. } =
        current().unwrap().action(&state, "studio.earliest#match".into(), None)
    else {
        panic!()
    };
    let call: Invocation = serde_json::from_value(payload).unwrap();
    let input = broker::Request::begin(&call, &state, None).unwrap().components().unwrap();
    assert_eq!(input.layout.time_mask(), batch::TIMES);
    assert_eq!(input.timing.len(), targets.len());
    assert_eq!(input.values, vec![0.; batch::WIDTH * targets.len()]);
    let exact = |t: mondrian_core::TimelineTime| Time::new(t.numerator(), t.denominator());
    for (row, target) in input.timing.iter().zip(targets) {
        let clip = state.active_sequence().unwrap().find_clip(target.clip_id).unwrap();
        assert_eq!(row.timeline_start, exact(clip.position));
        assert_eq!(row.timeline_end, exact(clip.end_position().unwrap()));
        assert_eq!(row.duration, exact(clip.duration));
    }
    ACTIVE.with(|slot| slot.take());
}

fn build_guest(example: &str, id: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let output = dir.path().join("rust package.json");
    let editor = crate::app::extension_worker_path()
        .unwrap()
        .with_file_name(format!("mondrian{}", std::env::consts::EXE_SUFFIX));
    let build = std::process::Command::new(
        std::env::var_os("MONDRIAN_TEST_PYTHON").unwrap_or_else(|| "python3".into()),
    )
    .current_dir(&root)
    .env("APPDATA", dir.path())
    .arg("-B")
    .arg("sdk/extensions/build.py")
    .arg(format!("docs/extensions/examples/{example}/template.json"))
    .arg(&output)
    .arg("--editor")
    .arg(editor)
    .output()
    .unwrap();
    assert!(
        build.status.success(),
        "{}",
        String::from_utf8_lossy(&build.stderr)
    );
    let report: Value = serde_json::from_slice(&build.stdout).unwrap();
    assert_eq!(report["id"], id);
    assert!(!dir.path().join("mondrian/workbench-extensions.json").exists());
    std::fs::read_to_string(output).unwrap()
}

fn verify_guest_review(package: &str, key: &str, opacity_factor: f32) {
    verify_guest_batch(package, key, |before| {
        before.map(|(x, y, opacity)| (x * 0.5, y * 0.5, opacity * opacity_factor))
    });
}

type ClipValues = [(f32, f32, f32); 2];

fn verify_guest_batch(package: &str, key: &str, expected: impl FnOnce(ClipValues) -> ClipValues) {
    let (state, targets) = two_clips();
    verify_guest_selection(package, key, state, targets, expected);
}

fn verify_guest_selection(
    package: &str,
    key: &str,
    state: AppState,
    targets: [crate::app::SelectedClipRef; 2],
    expected: impl FnOnce(ClipValues) -> ClipValues,
) {
    use crate::app::ui_actions::app_shell_close_modal_action;
    use std::time::{Duration, Instant};
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    install(&path, package, COMPUTE_GRANTS).unwrap();
    assert_eq!(activate(snapshot(&path)), LanguageUpdate::Current);
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        dir.path().join("prefs"),
    );
    let pending = PendingUiActions::default();
    let bounds = Rect::new(0., 0., 1280., 720.);
    let run = |host: &mut AppUiHost, action| {
        pending.push(action);
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    };
    let poll = |host: &mut AppUiHost, phase: &str| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while host.root().has_extension_job() {
            assert!(
                Instant::now() < deadline,
                "extension job stalled during {phase}"
            );
            let _ = host.poll_background_tasks(bounds);
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let read = |host: &AppUiHost| {
        targets.map(|t| {
            let state = host.app_state();
            let transform =
                &state.active_sequence().unwrap().find_clip(t.clip_id).unwrap().transform;
            let zero = mondrian_core::TimelineTime::ZERO;
            let scale = transform.get_scale(zero);
            (scale.x, scale.y, transform.evaluate_opacity(zero))
        })
    };
    let before = read(&host);
    let start = |host: &mut AppUiHost| {
        let action = current().unwrap().action(&host.app_state(), key.into(), None);
        run(host, action);
        assert!(host.root().has_extension_job());
    };
    start(&mut host);
    run(&mut host, app_shell_close_modal_action());
    poll(&mut host, "cancellation");
    assert!(host.root().extension_preview_action().is_none());
    assert_eq!(read(&host), before);
    start(&mut host);
    assert_eq!(activate(snapshot(&path)), LanguageUpdate::Current);
    poll(&mut host, "inventory replacement");
    assert!(host.root().extension_preview_action().is_none());
    assert_eq!(read(&host), before);
    start(&mut host);
    poll(&mut host, "preview");
    assert_eq!(read(&host), before);
    let approval = host.root().extension_preview_action().expect("expected host review");
    run(&mut host, approval.clone());
    assert_eq!(read(&host), expected(before));
    run(&mut host, approval);
    run(&mut host, Action::Undo);
    assert_eq!(read(&host), before);
    ACTIVE.with(|slot| slot.take());
}

#[test]
fn regranting_the_same_revision_never_revives_an_outstanding_request() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    install(&path, SOURCE, GRANTS).unwrap();
    assert_eq!(activate(snapshot(&path)), LanguageUpdate::Current);
    let (state, _) = selected_clip_state();
    let invocation = call(&state, "inset");
    let request = broker::Request::begin(&invocation, &state, None).unwrap();
    let reply = request.evaluate().unwrap();
    let revision = state.project_author_generation();
    cli::manage(
        &path,
        &[
            "revoke".into(),
            "studio.transform".into(),
            "selection".into(),
        ],
    )
    .unwrap();
    assert_eq!(activate(snapshot(&path)), LanguageUpdate::Current);
    assert!(broker::Request::begin(&invocation, &state, None).is_err());
    cli::manage(
        &path,
        &[
            "enable".into(),
            "studio.transform".into(),
            "--allow-selection".into(),
        ],
    )
    .unwrap();
    assert_eq!(activate(snapshot(&path)), LanguageUpdate::Current);
    assert!(request.finish(&state, None, reply).is_err());
    assert!(broker::Request::begin(&call(&state, "inset"), &state, None).is_ok());
    assert_eq!(state.project_author_generation(), revision);
    ACTIVE.with(|slot| slot.take());
}

#[path = "metadata_tests.rs"]
mod metadata;
#[path = "network_tests.rs"]
mod network;

#[path = "fault_tests.rs"]
mod faults;

#[test]
fn batch_read_scope_is_independent_of_write_scope() {
    use mondrian_extension_runtime::{batch, Layout};
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let mut package: Value = serde_json::from_str(MODULE).unwrap();
    for reads in [json!([]), json!(["scale", "scale"]), json!(["path"])] {
        package["commands"][0]["steps"][0]["wasm"]["abi"] = json!({"batch_v1":{"reads":reads}});
        assert!(install(&path, &package.to_string(), COMPUTE_GRANTS).is_err());
    }
    // The broker test supplies its own proposal but the installed module must
    // still export the real batch ABI. Both functions return zero.
    let mut module =
        b"\0asm\x01\0\0\0\x01\x0c\x02\x60\0\x01\x7f\x60\x03\x7f\x7f\x7f\x01\x7f".to_vec();
    module.extend(b"\x03\x03\x02\0\x01\x05\x04\x01\x01\x01\x01");
    module.extend(b"\x07\x23\x03\x06memory\x02\0\x09buffer_v1\0\0\x0apropose_v1\0\x01");
    module.extend(b"\x0a\x0b\x02\x04\0\x41\0\x0b\x04\0\x41\0\x0b");
    package["commands"][0]["steps"][0]["wasm"]["module"] = json!(module);
    package["commands"][0]["steps"][0]["wasm"]["abi"] = json!({"batch_v1":{"reads":["opacity"]}});
    install(&path, &package.to_string(), COMPUTE_GRANTS).unwrap();
    assert_eq!(activate(snapshot(&path)), LanguageUpdate::Current);
    let (state, targets) = two_clips();
    let Action::Custom { payload, .. } =
        current().unwrap().action(&state, "studio.scale#reduce".into(), None)
    else {
        panic!()
    };
    let call: Invocation = serde_json::from_value(payload).unwrap();
    let request = broker::Request::begin(&call, &state, None).unwrap();
    let broker::Components { layout, values, timing } = request.components().unwrap();
    assert!(timing.is_empty());
    assert_eq!(
        layout,
        Layout::BatchV1 { reads: batch::OPACITY, writes: batch::SCALE }
    );
    assert_eq!(values.len(), targets.len() * batch::WIDTH);
    for (row, target) in values.chunks_exact(batch::WIDTH).zip(targets) {
        let clip = state.active_sequence().unwrap().find_clip(target.clip_id).unwrap();
        let opacity = clip.transform.evaluate_opacity(mondrian_core::TimelineTime::ZERO);
        assert_eq!(
            row,
            batch::Clip { opacity: Some(opacity), ..Default::default() }.pack()
        );
    }
    let mut reply = batch::Clip { scale: Some([1., 1.]), ..Default::default() }
        .pack()
        .repeat(targets.len());
    assert!(request.decode_components(reply.clone()).is_ok());
    *reply.last_mut().unwrap() = 0.5;
    assert!(request.decode_components(reply).is_err());
    ACTIVE.with(|slot| slot.take());
}

fn panel_surface(widget: &dyn Widget, id: uuid::Uuid) -> Option<uuid::Uuid> {
    if widget.panel_kind() == Some(mondrian_editor_state::state::PanelKind::Extension(id)) {
        return Some(widget.child(0)?.id().0);
    }
    (0..widget.child_count()).find_map(|index| panel_surface(widget.child(index)?, id))
}

#[test]
fn dock_actions_require_the_live_mount_and_an_enabled_local_command() {
    use mondrian_editor_state::state::PanelKind;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let mut pkg: Value = serde_json::from_str(SOURCE).unwrap();
    pkg["windows"][0]["layout"] = json!({"row":[{"button":"turn"},{"button":"smaller"}]});
    install(&path, &pkg.to_string(), GRANTS).unwrap();
    assert_eq!(activate(snapshot(&path)), LanguageUpdate::Current);
    let (state, _) = two_clips();
    let localizer = Localizer::new(AppUiLocale::EnUs).unwrap();
    let mut views = DockViews::project(&state, &localizer);
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        dir.path().join("prefs"),
    );
    let id = super::dock::panel_id("studio.transform", "tools");
    let panel = PanelKind::Extension(id);
    let dispatch = |views: &mut DockViews, host: &AppUiHost, action: &Action| {
        views.resolve(
            [host.root() as &dyn Widget],
            action,
            &host.app_state(),
            AppUiLocale::EnUs,
            None,
        )
    };
    host.root_mut().focus_panel(panel);
    let first = panel_surface(host.root().dock(), id).unwrap();
    let queued = super::dock::invoke(first, "smaller");
    let Action::Custom { payload, .. } = &queued else {
        panic!()
    };
    assert_eq!(
        payload,
        &json!({"surface":first,"message":{"api":1,"command":"smaller"}})
    );
    // A single-selection command is visible but disabled for this pair. A valid
    // command elsewhere in the package is also not callable from this mount.
    for denied in ["turn", "larger", "studio.transform#smaller", "reload", ""] {
        assert!(dispatch(&mut views, &host, &super::dock::invoke(first, denied)).is_err());
    }
    for malformed in [
        json!({"api":2,"command":"smaller"}),
        json!({"api":1,"command":"smaller","target":[]}),
        json!({"api":1,"command":"smaller","surface":first}),
    ] {
        let mut invalid = queued.clone();
        let Action::Custom { payload, .. } = &mut invalid else {
            panic!()
        };
        payload["message"] = malformed;
        assert!(dispatch(&mut views, &host, &invalid).is_err());
    }
    host.root_mut().toggle_panel(panel);
    assert!(dispatch(&mut views, &host, &queued).is_err());
    host.root_mut().focus_panel(panel);
    let second = panel_surface(host.root().dock(), id).unwrap();
    assert_ne!(first, second);
    assert!(dispatch(&mut views, &host, &queued).is_err());
    let current = super::dock::invoke(second, "smaller");
    assert!(matches!(
        dispatch(&mut views, &host, &current),
        Ok(Some(Request::Run(_)))
    ));
    assert!(dispatch(&mut views, &host, &current).is_err());
    let mut views = DockViews::project(&host.app_state(), &localizer);
    assert_eq!(activate(snapshot(&path)), LanguageUpdate::Current);
    assert!(dispatch(&mut views, &host, &current).is_err());
    ACTIVE.with(|slot| slot.take());
}

#[path = "web_tests.rs"]
mod web_tests;

fn mixed_selection() -> AppState {
    use crate::app::SelectedClipRef;
    use mondrian_core::{
        types::AssetId, Rational, SmpteCountingMode, TimelineDisplaySettings, TimelineTime,
    };
    use mondrian_timeline::{Clip, Sequence};

    let mut sequence = Sequence::new("Timing");
    sequence.settings.frame_rate = Rational::new(24, 1);
    sequence.settings.timeline_display =
        TimelineDisplaySettings::timecode(SmpteCountingMode::NonDropFrame, 24 * 60 * 60);
    let mut state = AppState::new();
    let mut selected = Vec::new();
    for video in [false, true] {
        let track = if video {
            &mut sequence.video_tracks[0]
        } else {
            &mut sequence.audio_tracks[0]
        };
        let start = if video {
            TimelineTime::new(1, 2).unwrap()
        } else {
            TimelineTime::ZERO
        };
        let mut clip = Clip::new(AssetId::new(), start, TimelineTime::new(3, 2).unwrap()).unwrap();
        clip.transform.set_scale([1.5, 1.5].into());
        selected.push(SelectedClipRef {
            clip_id: clip.id,
            track_id: track.id,
            is_video_track: video,
        });
        track.add_clip(clip).unwrap();
        track.is_locked = video;
    }
    state.test_set_sequence(Some(sequence));
    state.selection.selected_clips = selected;
    state
}

#[test]
fn timing_projection_separates_sequence_origin_duration_and_edit_eligibility() {
    use crate::app_ui::extensions::query;
    let mut state = mixed_selection();
    let l = Localizer::new(AppUiLocale::EnUs).unwrap();
    let queries: [query::Query; 4] = serde_json::from_value(json!([
        "timeline_start",
        "timeline_end",
        "duration",
        "scale"
    ]))
    .unwrap();
    assert!(query::rows(&state, 1).is_none());
    let rows = query::rows(&state, 2).unwrap();
    assert_eq!(rows.len(), 2);
    for (row, expected) in rows.iter().zip([
        ["01:00:00:00", "01:00:01:12", "00:00:01:12", "—"],
        [
            "01:00:00:12",
            "01:00:02:00",
            "00:00:01:12",
            "150.0%, 150.0%",
        ],
    ]) {
        for (query, suffix) in queries.iter().zip(expected) {
            let value = query.display(&l, Some(row));
            assert!(value.ends_with(suffix), "{value}");
        }
    }
    state.selection.selected_clips.remove(0);
    assert!(query::rows(&state, 1).is_some());
    assert!(broker::ClipTarget::capture_up_to(&state, 1, broker::Access::Edit).is_none());
    state.selection.selected_clips.push(state.selection.selected_clips[0]);
    assert!(query::rows(&state, 2).is_none());
    state.selection.selected_clips.pop();
    state.selection.selected_clips[0].is_video_track = false;
    assert!(query::rows(&state, 1).is_none());
}

#[test]
fn external_inventory_update_retires_an_open_preview_and_queued_confirmation() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    install(&path, SOURCE, GRANTS).unwrap();
    activate(read_inventory(&path).unwrap().0);
    let (state, _) = two_clips();
    let revision = state.project_author_generation();
    let pending = PendingUiActions::default();
    pending.push(current().unwrap().action(&state, "studio.transform#review".into(), None));
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        dir.path().join("prefs"),
    );
    let bounds = Rect::new(0., 0., 1100., 720.);
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    pending.push(host.root().extension_preview_action().unwrap());
    // Change the file between editor startup and the reader's first scan.
    cli::manage(
        &path,
        &["revoke".into(), "studio.transform".into(), "edit".into()],
    )
    .unwrap();
    let (wake, receiver) = std::sync::mpsc::channel();
    let monitor = Monitor::open(path, move || wake.send(()).is_ok()).unwrap();
    receiver.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
    let mut panels = web::Panels::new(4096);
    assert!(host.refresh_extensions(&monitor, &mut panels, bounds));
    assert!(host.root().extension_preview_action().is_none());
    assert!(!host.refresh_extensions(&monitor, &mut panels, bounds));
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert_eq!(host.app_state().project_author_generation(), revision);
    ACTIVE.with(|slot| slot.take());
}

#[test]
fn assigned_extension_shortcut_uses_current_selection_and_expires_on_reload() {
    use crate::app::ui_actions::{
        app_shell_preferences_shortcut_rebound_action, PreferencesShortcutReboundPayload,
    };
    use crate::app_ui::{
        menu_bar::default_menu_items_for_app_state_with_shortcut_overrides,
        preferences_dialog::AppUiPreferencesModel,
        preferences_store::load_app_ui_preferences_from,
        shortcuts::{register_shortcuts, AppUiShortcutBinding, AppUiShortcutKey},
    };
    use mondrian_ui_core::{
        shortcut::{ShortcutContext, ShortcutManager},
        types::WidgetId,
    };
    use mondrian_ui_events::EventRouter;

    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let prefs = dir.path().join("preferences");
    let mut package: Value = serde_json::from_str(SOURCE).unwrap();
    let commands = package["commands"].as_array_mut().unwrap();
    for (name, slot) in [("review", "edit"), ("smaller", "assets")] {
        let command = commands.iter_mut().find(|c| c["id"] == name).unwrap();
        command["menus"] = json!([slot]);
    }
    install(&path, &package.to_string(), GRANTS).unwrap();
    activate(read_inventory(&path).unwrap().0);
    let id = "studio.transform#review";
    let rows = AppUiPreferencesModel::default().shortcut_rows;
    assert!(rows.iter().any(|r| r.id == id && r.disabled));
    assert!(rows.iter().any(|r| r.id == "studio.transform#tools"));
    assert!(shortcuts::action("studio.transform#smaller").is_none());
    assert!(shortcuts::action("studio.transform#inset").is_none());

    let (state, _) = two_clips();
    let mut host =
        AppUiHost::new_with_preferences_path(state, AppUiPreferences::default(), prefs.clone());
    let binding = AppUiShortcutBinding {
        key: AppUiShortcutKey::J,
        ctrl: true,
        shift: true,
        alt: true,
        meta: false,
    };
    let pending = PendingUiActions::default();
    pending.push(app_shell_preferences_shortcut_rebound_action(
        PreferencesShortcutReboundPayload {
            id: id.to_owned(),
            key: binding.key.preference_name().to_owned(),
            ctrl: binding.ctrl,
            shift: binding.shift,
            alt: binding.alt,
            meta: binding.meta,
        },
    ));
    let bounds = Rect::new(0., 0., 1100., 720.);
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    let overrides = load_app_ui_preferences_from(&prefs).shortcut_overrides;
    assert!(overrides.iter().any(|v| v.id == id && v.binding == Some(binding)));
    let menu =
        default_menu_items_for_app_state_with_shortcut_overrides(&host.app_state(), &overrides);
    let hint = menu.iter().flat_map(|(_, rows)| rows).find_map(|r| {
        let MenuItemKind::Submenu { children } = &r.kind else {
            return None;
        };
        children
            .iter()
            .find(|item| item.action().and_then(shortcuts::menu_key) == Some(id))
            .and_then(|item| item.shortcut.clone())
    });
    assert_eq!(hint, Some(binding.label()));
    let dispatch = || {
        let mut router = EventRouter::new(WidgetId::new());
        register_shortcuts(&mut router, &overrides);
        let core = binding.to_core();
        router
            .shortcut_manager()
            .resolve(core.key, core.modifiers, ShortcutContext::default())
    };
    let mut stale = dispatch().unwrap();
    activate(read_inventory(&path).unwrap().0);
    assert!(!shortcuts::bind(&mut stale, &host.app_state()));
    let live = dispatch().unwrap();
    let mut bound = live.clone();
    assert!(shortcuts::bind(&mut bound, &host.app_state()));
    assert!(resolve(
        &bound,
        &host.app_state(),
        AppUiLocale::EnUs,
        Some(Uuid::new_v4())
    )
    .is_err());
    let (other, _) = two_clips();
    assert!(resolve(&bound, &other, AppUiLocale::EnUs, None).is_err());
    pending.push(live);
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    assert!(host.root().extension_preview_action().is_some());
    cli::manage(&path, &["disable".into(), "studio.transform".into()]).unwrap();
    activate(read_inventory(&path).unwrap().0);
    assert!(dispatch().is_none());
    assert_eq!(
        load_app_ui_preferences_from(&prefs).shortcut_overrides,
        overrides
    );
    ACTIVE.with(|slot| slot.take());
}

#[test]
fn timeline_clip_menu_uses_the_refreshed_selection_and_retains_keyboard_routing() {
    use crate::app_ui::shell::find_timeline_view;
    use mondrian_ui_core::{
        tree::WidgetTreeView, types::*, widget::collect_accessibility_nodes, TreeWalker, UiEvent,
    };
    use mondrian_ui_events::EventRouter;
    use mondrian_ui_widgets::TimelineClipRef;

    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let mut package: Value = serde_json::from_str(SOURCE).unwrap();
    let commands = package["commands"].as_array_mut().unwrap();
    commands.iter_mut().find(|c| c["id"] == "review").unwrap()["menus"] = json!(["timeline-clip"]);
    install(&path, &package.to_string(), GRANTS).unwrap();
    activate(snapshot(&path));
    let bounds = Rect::new(0., 0., 1600., 1000.);
    for preserve in [false, true] {
        let (mut state, targets) = two_clips();
        if !preserve {
            state.selection.selected_clips.truncate(1);
        }
        let original = targets.map(|s| {
            state
                .active_sequence()
                .unwrap()
                .find_clip(s.clip_id)
                .unwrap()
                .transform
                .get_scale(mondrian_core::TimelineTime::ZERO)
                .x
        });
        let mut host = AppUiHost::new_with_preferences_path(
            state,
            AppUiPreferences::default(),
            dir.path().join("prefs"),
        );
        TreeWalker::layout(host.active_root_mut(), bounds);
        let mut router = EventRouter::new(host.active_root().id());
        let pending = PendingUiActions::default();
        let mut send = |host: &mut AppUiHost, event| {
            router.route(
                event,
                &mut WidgetTreeView::new(host.active_root_mut()),
                &|a| pending.push(a),
            );
            host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        };
        let timeline = find_timeline_view(host.active_root()).unwrap();
        let track_index = host.app_state().active_sequence().unwrap().video_tracks.len() - 1;
        let position = timeline
            .clip_bounds(TimelineClipRef { track_index, clip_index: 1 })
            .unwrap()
            .center();
        send(
            &mut host,
            UiEvent::MouseDown {
                button: MouseButton::Right,
                position,
                modifiers: Modifiers::none(),
            },
        );
        send(
            &mut host,
            UiEvent::MouseUp {
                button: MouseButton::Right,
                position,
                modifiers: Modifiers::none(),
            },
        );
        let expected = if preserve {
            &targets[..]
        } else {
            &targets[1..]
        };
        assert_eq!(host.app_state().selected_clips(), expected);
        let nodes = collect_accessibility_nodes(find_timeline_view(host.active_root()).unwrap());
        assert!(
            nodes.iter().any(|node| node.name.as_deref() == Some("studio.transform")),
            "{nodes:?}"
        );
        for key in [KeyCode::End, KeyCode::Right, KeyCode::Enter] {
            send(
                &mut host,
                UiEvent::KeyDown { key, modifiers: Modifiers::none() },
            );
        }
        pending.push(host.root().extension_preview_action().expect("clip context review"));
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        let state = host.app_state();
        let seq = state.active_sequence().unwrap();
        for (i, target) in targets.iter().enumerate() {
            let clip = seq.find_clip(target.clip_id).unwrap();

            let factor = if expected.contains(target) { 0.5 } else { 1. };
            assert_eq!(
                clip.transform.get_scale(mondrian_core::TimelineTime::ZERO).x,
                original[i] * factor
            );
        }
    }
    ACTIVE.with(|slot| slot.take());
}

#[test]
fn queued_structural_context_edit_cannot_follow_a_selection_change() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let package = json!({"api":1,"id":"studio.cut","revision":1,"commands":[
        {"id":"remove","title":"Remove","menus":["timeline-clip"],"steps":["edit.delete_selection"]}
    ]});
    install(&path, &package.to_string(), &["--allow-edit"]).unwrap();
    activate(snapshot(&path));
    let (mut state, targets) = two_clips();
    state.select_clip_by_id(targets[0].clip_id).unwrap();
    let mut menu = Vec::new();
    append(&mut menu, Slot::TimelineClip, &state, AppUiLocale::EnUs);
    let MenuItemKind::Submenu { children } = &menu[0].kind else {
        panic!()
    };
    let action = children[0].action().unwrap();
    assert!(matches!(
        resolve(action, &state, AppUiLocale::EnUs, None).unwrap(),
        Some(Request::Run(_))
    ));
    state.select_clip_by_id(targets[1].clip_id).unwrap();
    assert!(resolve(action, &state, AppUiLocale::EnUs, None).is_err());
    ACTIVE.with(|slot| slot.take());
}

#[test]
fn public_editor_commands_reuse_domain_availability_grants_and_undo() {
    use crate::app::ui_actions::{
        timeline_set_selected_clips_enabled_action, viewer_cycle_zoom_action,
    };
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let package = json!({"api":1,"id":"studio.editor-commands","revision":1,
    "optional_permissions":["edit"],"commands":[
        {"id":"disable","title":"Disable","menus":["timeline-clip"],
         "steps":["panel.timeline","timeline.disable_selection"],"when":"selection"},
        {"id":"enable","title":"Enable","steps":["timeline.enable_selection"],"when":"selection"},
        {"id":"zoom","title":"Zoom","menus":["view"],
         "steps":["panel.viewer","viewer.cycle_zoom"]}
    ]});
    // Neither a second project mutation nor internal I/O is a public
    // composable command, even with the edit permission.
    for bad in [
        json!(["timeline.disable_selection", "timeline.enable_selection"]),
        json!(["file.open_project"]),
    ] {
        let mut invalid = package.clone();
        invalid["commands"][0]["steps"] = bad;
        assert!(install(&path, &invalid.to_string(), &["--allow-edit"]).is_err());
    }
    install(&path, &package.to_string(), &[]).unwrap();
    activate(snapshot(&path));
    let (state, targets) = two_clips();
    let read = |s: &AppState| {
        targets.map(|t| s.active_sequence().unwrap().find_clip(t.clip_id).unwrap().is_disabled)
    };
    let before = read(&state);
    let action = |state: &AppState, id: &str| {
        current().unwrap().action(state, format!("studio.editor-commands#{id}"), None)
    };
    assert!(resolve(&action(&state, "disable"), &state, AppUiLocale::EnUs, None).is_err());
    let Some(Request::Run(zoom)) =
        resolve(&action(&state, "zoom"), &state, AppUiLocale::EnUs, None).unwrap()
    else {
        panic!("viewer action missing")
    };
    assert_eq!(zoom.actions.last(), Some(&viewer_cycle_zoom_action()));
    let mut ui = ScriptUi::new(state, dir.path(), &path);
    cli::manage(
        &path,
        &[
            "grant".into(),
            "studio.editor-commands".into(),
            "edit".into(),
        ],
    )
    .unwrap();
    activate(snapshot(&path));
    let state = ui.host.app_state();
    let disable = action(&state, "disable");
    let Some(Request::Run(run)) = resolve(&disable, &state, AppUiLocale::EnUs, None).unwrap()
    else {
        panic!("typed timeline action missing")
    };
    assert_eq!(
        run.actions.last(),
        Some(&timeline_set_selected_clips_enabled_action(false))
    );
    drop(state);
    ui.run(disable, &NoopPlatformService);
    assert_eq!(read(&ui.host.app_state()), [true; 2]);
    ui.run(Action::Undo, &NoopPlatformService);
    assert_eq!(read(&ui.host.app_state()), before);
    ui.run(Action::Redo, &NoopPlatformService);
    assert_eq!(read(&ui.host.app_state()), [true; 2]);
    let enable = action(&ui.host.app_state(), "enable");
    ui.run(enable, &NoopPlatformService);
    assert_eq!(read(&ui.host.app_state()), [false; 2]);
    ui.run(Action::Undo, &NoopPlatformService);
    assert_eq!(read(&ui.host.app_state()), [true; 2]);
    ACTIVE.with(|slot| slot.take());
}

#[test]
fn public_parameterized_actions_use_product_domains_and_permissions() {
    use mondrian_assets::AssetLibrary;
    use mondrian_core::types::{AssetSource, GeneratedAssetKind};
    use mondrian_export::BuiltinExportPreset;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let (mut state, _) = two_clips();
    let previous_scale = state.active_sequence().unwrap().settings.preview.resolution_scale;
    let scale = if previous_scale == 0.25 { 0.5 } else { 0.25 };
    let preset = if state.export_draft.selected_builtin_preset == BuiltinExportPreset::Proxy720p {
        BuiltinExportPreset::PngSequence
    } else {
        BuiltinExportPreset::Proxy720p
    };
    let package = json!({"api":1,"id":"studio.product-actions","revision":1,
    "optional_permissions":["edit"],"commands":[
        {"id":"folder","title":"New root folder","menus":["assets"],
         "steps":[{"action":{"type":"create_asset_folder"}}]},
        {"id":"solid","title":"New solid","steps":[{"action":{"type":"create_solid_color_asset"}}]},
        {"id":"layer","title":"New adjustment","steps":[{"action":{"type":"create_adjustment_layer_asset"}}]},
        {"id":"quality","title":"Viewer quality","menus":["view"],
         "steps":["panel.viewer",{"action":{"type":"set_viewer_preview_resolution","scale":scale}}]},
        {"id":"draft","title":"Delivery preset","menus":["edit"],
         "steps":["panel.export",{"action":{"type":"set_export_preset","preset":preset}}]}
    ]});
    for steps in [
        json!([{"action":{"type":"create_asset_folder","parent_folder_id":"unknown"}}]),
        json!([{"action":{"type":"set_viewer_preview_resolution","scale":0.0}}]),
        json!([{"action":{"type":"set_export_preset","preset":"unknown"}}]),
        json!([{"action":{"type":"create_solid_color_asset"}},{"action":{"type":"create_asset_folder"}}]),
        json!([{"action":{"type":"create_asset_folder"}},"panel.assets"]),
        json!([{"action":{"type":"enqueue_export","path":"output.mp4"}}]),
    ] {
        let mut invalid = package.clone();
        invalid["commands"][0]["steps"] = steps;
        assert!(
            install(&path, &invalid.to_string(), &[]).is_err(),
            "{invalid}"
        );
    }
    install(&path, &package.to_string(), &[]).unwrap();
    activate(snapshot(&path));
    let key = |id: &str| format!("studio.product-actions#{id}");
    let action = |state: &AppState, id: &str| current().unwrap().action(state, key(id), None);
    assert!(resolve(&action(&state, "quality"), &state, AppUiLocale::EnUs, None).is_err());
    cli::manage(
        &path,
        &[
            "grant".into(),
            "studio.product-actions".into(),
            "edit".into(),
        ],
    )
    .unwrap();
    activate(snapshot(&path));
    // An edit grant does not manufacture a library or an active sequence.
    let empty = AppState::new();
    assert!(empty.asset_library().is_none());
    for id in ["folder", "quality"] {
        assert!(!available(&current().unwrap(), &key(id), &empty));
        assert!(resolve(&action(&empty, id), &empty, AppUiLocale::EnUs, None).is_err());
    }
    state.test_set_asset_library(Some(
        AssetLibrary::open(dir.path().join("library")).unwrap(),
    ));
    let mut ui = ScriptUi::new(state, dir.path(), &path);
    for id in ["folder", "solid", "layer", "quality", "draft"] {
        let request = action(&ui.host.app_state(), id);
        ui.run(request, &NoopPlatformService);
    }
    {
        let state = ui.host.app_state();
        let library = state.asset_library().unwrap();
        let folders = library.list_folders().unwrap();
        assert_eq!(folders.len(), 1);
        assert!(folders[0].parent_id.is_none());
        let assets = library.list_assets().unwrap();
        assert_eq!(assets.len(), 2);
        for kind in [
            GeneratedAssetKind::SolidColor,
            GeneratedAssetKind::AdjustmentLayer,
        ] {
            assert!(
                assets
                    .iter()
                    .any(|a| a.folder_id.is_none()
                        && a.source == AssetSource::Generated(kind.clone()))
            );
        }
        assert_eq!(
            state.active_sequence().unwrap().settings.preview.resolution_scale,
            scale
        );
        assert_eq!(state.export_draft.selected_builtin_preset, preset);
        assert_eq!(state.export_draft.preset, preset.preset());
        assert!(state.export_jobs_snapshot().is_empty());
        assert!(state.export_draft.output_path.is_empty());
    }
    ui.run(Action::Undo, &NoopPlatformService);
    assert_eq!(
        ui.host.app_state().active_sequence().unwrap().settings.preview.resolution_scale,
        previous_scale
    );
    assert_eq!(
        ui.host.app_state().export_draft.selected_builtin_preset,
        preset
    );
    ui.run(Action::Redo, &NoopPlatformService);
    assert_eq!(
        ui.host.app_state().active_sequence().unwrap().settings.preview.resolution_scale,
        scale
    );
    let old = action(&ui.host.app_state(), "folder");
    cli::manage(
        &path,
        &[
            "revoke".into(),
            "studio.product-actions".into(),
            "edit".into(),
        ],
    )
    .unwrap();
    activate(snapshot(&path));
    assert!(resolve(&old, &ui.host.app_state(), AppUiLocale::EnUs, None).is_err());
    ACTIVE.with(|slot| slot.take());
}

const SCRIPT: &str = include_str!("../../../../../docs/extensions/examples/javascript-match.json");

#[test]
fn javascript_uses_the_same_grants_and_declared_batch_schema() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    for omit in 0..COMPUTE_GRANTS.len() {
        let mut grants = COMPUTE_GRANTS.to_vec();
        grants.remove(omit);
        assert!(install(&path, SCRIPT, &grants).is_err());
        assert!(!path.exists());
    }
    let original: Value = serde_json::from_str(SCRIPT).unwrap();
    for (pointer, value) in [
        ("/api", json!(2)),
        ("/reads", json!(["scale", "scale"])),
        ("/reads", json!(["project"])),
        ("/fields", json!([])),
        ("/fields", json!(["scale", "scale"])),
        ("/source", json!(" ")),
        ("/source", json!("\0")),
    ] {
        let mut package = original.clone();
        *package["commands"][0]["steps"][0]["javascript"].pointer_mut(pointer).unwrap() = value;
        assert!(
            install(&path, &package.to_string(), COMPUTE_GRANTS).is_err(),
            "{pointer}"
        );
    }
    let mut mixed = original.clone();
    mixed["commands"][0]["steps"]
        .as_array_mut()
        .unwrap()
        .push(json!({"set":{"opacity":0.5}}));
    assert!(install(&path, &mixed.to_string(), COMPUTE_GRANTS).is_err());
    install(&path, SCRIPT, COMPUTE_GRANTS).unwrap();
    activate(snapshot(&path));
    let (state, _) = two_clips();
    let action = current().unwrap().action(&state, "studio.javascript-match#match".into(), None);
    assert!(matches!(
        resolve(&action, &state, AppUiLocale::EnUs, None).unwrap(),
        Some(Request::Compute(_))
    ));
    ACTIVE.with(|slot| slot.take());
}

#[test]
#[ignore = "requires the actual matching Worker and platform native runtime isolation"]
fn javascript_matches_earliest_shot_through_workbench_and_undo() {
    let (mut state, targets) = two_clips();
    state.selection.selected_clips.reverse();
    verify_guest_selection(
        SCRIPT,
        "studio.javascript-match#match",
        state,
        targets,
        |before| {
            assert_ne!(before[0].0, before[1].0);
            before.map(|(_, _, opacity)| (before[0].0, before[0].1, opacity))
        },
    );
}

#[test]
#[ignore = "requires the actual matching Worker and platform native runtime isolation"]
fn javascript_error_retires_private_instance_without_editing_or_suspending_package() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let mut package: Value = serde_json::from_str(SCRIPT).unwrap();
    package["commands"][0]["steps"][0]["javascript"]["source"]=json!(
        "function transform(clips) { console.log('ran'); throw new Error('intentional script error'); }"
    );
    install(&path, &package.to_string(), COMPUTE_GRANTS).unwrap();
    activate(snapshot(&path));
    let (state, _) = two_clips();
    let before = state.project_author_generation();
    let action = current().unwrap().action(&state, "studio.javascript-match#match".into(), None);
    let Some(Request::Compute(task)) = resolve(&action, &state, AppUiLocale::EnUs, None).unwrap()
    else {
        panic!("script request missing")
    };
    let (mut job, _) =
        task.start(&state, &NoopPlatformService, AppUiLocale::EnUs).unwrap().unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !job.poll(&state) {
        assert!(
            std::time::Instant::now() < deadline,
            "script error did not return"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let Err(error) = job.advance(&state, AppUiLocale::EnUs) else {
        panic!("invalid script produced a preview")
    };
    let message = error.to_string();
    assert!(
        message.contains("intentional script error")
            && message.contains("extension.js")
            && message.contains("ran"),
        "{message}"
    );
    assert_eq!(state.project_author_generation(), before);
    let snapshot = current().unwrap();
    assert!(snapshot.active_package("studio.javascript-match").is_some());
    assert!(snapshot.faults.is_empty());
    // The native provider uses one private runtime directory per invocation.
    assert!(std::fs::read_dir(dir.path().join("runtime-instances"))
        .unwrap()
        .next()
        .is_none());
    ACTIVE.with(|slot| slot.take());
}

#[test]
fn public_media_import_uses_the_native_picker_and_existing_asset_job() {
    use mondrian_assets::AssetLibrary;
    use mondrian_core::types::AssetSource;
    use std::sync::atomic::Ordering::Relaxed;
    use std::time::{Duration, Instant};
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("inventory");
    let example = include_str!("../../../../../docs/extensions/examples/media-ingest.json");
    // The command can compose workspace/focus prefixes but cannot schedule a
    // second operation after opening the host picker.
    let mut invalid: Value = serde_json::from_str(example).unwrap();
    invalid["commands"][0]["steps"] = json!(["file.import_media", "panel.assets"]);
    assert!(install(&path, &invalid.to_string(), &["--allow-edit"]).is_err());
    install(&path, example, &[]).unwrap();
    activate(snapshot(&path));
    let (mut state, _) = two_clips();
    state.test_set_asset_library(Some(
        AssetLibrary::open(temp.path().join("library")).unwrap(),
    ));
    let key = "studio.media-ingest#import";
    let action = |state: &AppState| current().unwrap().action(state, key.into(), None);
    assert!(resolve(&action(&state), &state, AppUiLocale::EnUs, None).is_err());
    cli::manage(
        &path,
        &["grant".into(), "studio.media-ingest".into(), "edit".into()],
    )
    .unwrap();
    activate(snapshot(&path));
    assert!(!available(&current().unwrap(), key, &AppState::new()));
    let Some(Request::Run(run)) =
        resolve(&action(&state), &state, AppUiLocale::EnUs, None).unwrap()
    else {
        panic!("media picker operation missing");
    };
    assert_eq!(
        run.actions.last(),
        Some(&crate::app::ui_actions::app_shell_import_media_dialog_action())
    );
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/small/h264-bframes.mp4")
        .canonicalize()
        .unwrap();
    let picker = MediaImportPicker {
        path: fixture.clone(),
        select: std::sync::atomic::AtomicBool::new(false),
        calls: std::sync::atomic::AtomicUsize::new(0),
    };
    let mut ui = ScriptUi::new(state, temp.path(), &path);
    let invoke = action(&ui.host.app_state());
    ui.run(invoke, &picker);
    assert_eq!(picker.calls.load(Relaxed), 1);
    assert_eq!(ui.host.app_state().pending_media_import_batches(), 0);
    assert!(ui.host.app_state().asset_library().unwrap().list_assets().unwrap().is_empty());
    picker.select.store(true, Relaxed);
    let invoke = action(&ui.host.app_state());
    ui.run(invoke, &picker);
    assert_eq!(picker.calls.load(Relaxed), 2);
    let deadline = Instant::now() + Duration::from_secs(15);
    while ui.host.app_state().pending_media_import_batches() != 0 {
        assert!(Instant::now() < deadline, "media import did not settle");
        ui.host.poll_background_tasks(ui.bounds);
        std::thread::sleep(Duration::from_millis(5));
    }
    let assets = ui.host.app_state().asset_library().unwrap().list_assets().unwrap();
    assert_eq!(
        assets.len(),
        1,
        "native picker import result: {:?}",
        ui.host.app_state().status_hint()
    );
    let AssetSource::File(imported) = &assets[0].source else {
        panic!("media asset was not file-backed");
    };
    assert_eq!(imported.canonicalize().unwrap(), fixture);
    assert!(assets[0].folder_id.is_none());
    let old = action(&ui.host.app_state());
    cli::manage(
        &path,
        &["revoke".into(), "studio.media-ingest".into(), "edit".into()],
    )
    .unwrap();
    activate(snapshot(&path));
    assert!(resolve(&old, &ui.host.app_state(), AppUiLocale::EnUs, None).is_err());
    ui.run(old, &picker);
    assert_eq!(picker.calls.load(Relaxed), 2);
    ACTIVE.with(|slot| slot.take());
}

struct MediaImportPicker {
    path: std::path::PathBuf,
    select: std::sync::atomic::AtomicBool,
    calls: std::sync::atomic::AtomicUsize,
}

impl mondrian_platform::PlatformService for MediaImportPicker {
    fn clipboard_copy(&self, _: &str) -> Result<(), mondrian_platform::ClipboardError> {
        Err(mondrian_platform::ClipboardError::Unavailable)
    }
    fn clipboard_paste(&self) -> Result<Option<String>, mondrian_platform::ClipboardError> {
        Err(mondrian_platform::ClipboardError::Unavailable)
    }
    fn open_file_dialog(
        &self,
        _: &str,
        filters: &[mondrian_platform::FileFilter],
    ) -> Result<
        mondrian_platform::FileDialogOutcome<Vec<std::path::PathBuf>>,
        mondrian_platform::FileDialogError,
    > {
        assert!(filters
            .iter()
            .any(|filter| filter.extensions.iter().any(|ext| ext.eq_ignore_ascii_case("mp4"))));
        self.calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(if self.select.load(std::sync::atomic::Ordering::Relaxed) {
            mondrian_platform::FileDialogOutcome::Selected(vec![self.path.clone()])
        } else {
            mondrian_platform::FileDialogOutcome::Cancelled
        })
    }
    fn save_file_dialog(
        &self,
        _: &str,
        _: &str,
        _: &[mondrian_platform::FileFilter],
    ) -> Result<
        mondrian_platform::FileDialogOutcome<std::path::PathBuf>,
        mondrian_platform::FileDialogError,
    > {
        panic!("import does not open a save dialog")
    }
    fn reveal_in_file_manager(&self, _: &Path) -> Result<(), mondrian_platform::FileRevealError> {
        Err(mondrian_platform::FileRevealError::Unavailable)
    }
}

struct ScriptUi {
    host: AppUiHost,
    pending: PendingUiActions,
    bounds: Rect,
}

impl ScriptUi {
    fn new(state: AppState, dir: &Path, path: &Path) -> Self {
        activate(snapshot(path));
        // Button assertions below refer to the English localization, independent
        // of the desktop language on the validation machine.
        let prefs = AppUiPreferences {
            locale_preference: crate::app_ui::localization::AppUiLocalePreference::EnUs,
            ..Default::default()
        };
        let host = AppUiHost::new_with_preferences_path(state, prefs, dir.join("prefs"));
        Self {
            host,
            pending: PendingUiActions::default(),
            bounds: Rect::new(0., 0., 1280., 720.),
        }
    }

    fn run(&mut self, action: Action, platform: &dyn mondrian_platform::PlatformService) {
        self.pending.push(action);
        self.host.drain_pending_actions(&self.pending, self.bounds, platform);
    }

    fn click(&mut self, title: &str, platform: &dyn mondrian_platform::PlatformService) {
        use mondrian_ui_core::{
            tree::WidgetTreeView,
            widget::{collect_accessibility_nodes, AccessibilityRole},
            EventResult, KeyCode, Modifiers, UiEvent,
        };
        let nodes = collect_accessibility_nodes(self.host.root());
        let id = nodes
            .iter()
            .find(|node| {
                node.role == AccessibilityRole::Button && node.name.as_deref() == Some(title)
            })
            .unwrap_or_else(|| {
                panic!(
                    "missing script button {title}; visible buttons: {:?}",
                    nodes
                        .iter()
                        .filter(|node| node.role == AccessibilityRole::Button)
                        .filter_map(|node| node.name.as_deref())
                        .collect::<Vec<_>>()
                )
            })
            .widget_id;
        {
            let mut router = mondrian_ui_events::EventRouter::new(self.host.active_root().id());
            let mut tree = WidgetTreeView::new(self.host.active_root_mut());
            let dispatch = |action| self.pending.push(action);
            assert!(router.focus_widget(&mut tree, id, &dispatch));
            assert_eq!(
                router.route(
                    UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
                    &mut tree,
                    &dispatch
                ),
                EventResult::Handled
            );
        }
        self.host.drain_pending_actions(&self.pending, self.bounds, platform);
    }

    fn choose_language(
        &mut self,
        current: &str,
        index: usize,
        platform: &dyn mondrian_platform::PlatformService,
    ) {
        use mondrian_ui_core::{
            tree::WidgetTreeView,
            widget::{collect_accessibility_nodes, AccessibilityRole},
            EventResult, KeyCode, Modifiers, UiEvent,
        };
        let id = collect_accessibility_nodes(self.host.root())
            .into_iter()
            .find(|node| {
                node.role == AccessibilityRole::Menu && node.name.as_deref() == Some(current)
            })
            .expect("script language selector")
            .widget_id;
        {
            let mut router = mondrian_ui_events::EventRouter::new(self.host.active_root().id());
            let mut tree = WidgetTreeView::new(self.host.active_root_mut());
            let dispatch = |action| self.pending.push(action);
            assert!(router.focus_widget(&mut tree, id, &dispatch));
            let keys = std::iter::once(KeyCode::Enter)
                .chain(std::iter::repeat_n(KeyCode::Down, index))
                .chain(std::iter::once(KeyCode::Enter));
            for key in keys {
                assert_eq!(
                    router.route(
                        UiEvent::KeyDown { key, modifiers: Modifiers::none() },
                        &mut tree,
                        &dispatch
                    ),
                    EventResult::Handled
                );
            }
        }
        self.host.drain_pending_actions(&self.pending, self.bounds, platform);
    }

    fn source(&self) -> String {
        use mondrian_ui_core::widget::{
            collect_accessibility_nodes, AccessibilityRole, AccessibilityValue,
        };
        let input = collect_accessibility_nodes(self.host.root())
            .into_iter()
            .find(|node| {
                node.role == AccessibilityRole::MultilineTextInput && !node.state.read_only
            })
            .expect("native script input");
        let Some(AccessibilityValue::Text(source)) = input.value else {
            panic!("script editor has no text value")
        };
        source
    }

    fn replace_source(&mut self, source: &str, platform: &dyn mondrian_platform::PlatformService) {
        use mondrian_ui_core::{
            tree::WidgetTreeView,
            widget::{collect_accessibility_nodes, AccessibilityRole},
            EventResult, KeyCode, Modifiers, UiEvent,
        };
        let id = collect_accessibility_nodes(self.host.root())
            .into_iter()
            .find(|node| {
                node.role == AccessibilityRole::MultilineTextInput && !node.state.read_only
            })
            .unwrap()
            .widget_id;
        {
            let mut router = mondrian_ui_events::EventRouter::new(self.host.active_root().id());
            let mut tree = WidgetTreeView::new(self.host.active_root_mut());
            let dispatch = |action| self.pending.push(action);
            assert!(router.focus_widget(&mut tree, id, &dispatch));
            assert_eq!(
                router.route(
                    UiEvent::KeyDown { key: KeyCode::A, modifiers: Modifiers::primary() },
                    &mut tree,
                    &dispatch
                ),
                EventResult::Handled
            );
            assert_eq!(
                router.route(UiEvent::TextInput(source.into()), &mut tree, &dispatch),
                EventResult::Handled
            );
        }
        self.host.drain_pending_actions(&self.pending, self.bounds, platform);
        assert_eq!(self.source(), source);
    }

    fn wait(&mut self) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while self.host.root().has_extension_job() {
            assert!(
                std::time::Instant::now() < deadline,
                "script editor operation stalled"
            );
            let _ = self.host.poll_background_tasks(self.bounds);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}

struct ScriptFiles(std::path::PathBuf);
impl mondrian_platform::PlatformService for ScriptFiles {
    fn clipboard_copy(&self, _: &str) -> Result<(), mondrian_platform::ClipboardError> {
        Err(mondrian_platform::ClipboardError::Unavailable)
    }
    fn clipboard_paste(&self) -> Result<Option<String>, mondrian_platform::ClipboardError> {
        Err(mondrian_platform::ClipboardError::Unavailable)
    }
    fn open_file_dialog(
        &self,
        _: &str,
        filters: &[mondrian_platform::FileFilter],
    ) -> Result<
        mondrian_platform::FileDialogOutcome<Vec<std::path::PathBuf>>,
        mondrian_platform::FileDialogError,
    > {
        assert_eq!(
            filters[0].extensions,
            [self.0.extension().unwrap().to_str().unwrap()]
        );
        Ok(mondrian_platform::FileDialogOutcome::Selected(vec![self
            .0
            .clone()]))
    }
    fn save_file_dialog(
        &self,
        _: &str,
        name: &str,
        filters: &[mondrian_platform::FileFilter],
    ) -> Result<
        mondrian_platform::FileDialogOutcome<std::path::PathBuf>,
        mondrian_platform::FileDialogError,
    > {
        assert_eq!(
            name,
            format!("script.{}", self.0.extension().unwrap().to_str().unwrap())
        );
        assert_eq!(
            filters[0].extensions,
            [self.0.extension().unwrap().to_str().unwrap()]
        );
        Ok(mondrian_platform::FileDialogOutcome::Selected(
            self.0.clone(),
        ))
    }
    fn reveal_in_file_manager(&self, _: &Path) -> Result<(), mondrian_platform::FileRevealError> {
        Err(mondrian_platform::FileRevealError::Unavailable)
    }
}

#[test]
fn script_editor_saves_single_file_and_creates_extension_only_after_manager_consent() {
    use crate::app_ui::extensions::{
        manifest::{Permission, Step},
        ScriptEditor,
    };
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let files = ScriptFiles(dir.path().join("example.js"));
    let mut ui = ScriptUi::new(two_clips().0, dir.path(), &path);
    ui.run(ScriptEditor::open_action(), &files);
    let source = "function transform(clips) { return clips.map(c => ({scale:c.scale})); }";
    ui.replace_source(source, &files);
    ui.click("Save script", &files);
    ui.wait();
    let saved = std::fs::read_to_string(&files.0).unwrap();
    assert!(saved.starts_with("// mondrian-script ") && saved.ends_with(source));
    assert!(!path.exists());
    ui.replace_source("function transform(clips) { return []; }", &files);
    ui.click("Open script", &files);
    ui.wait();
    assert_eq!(ui.source(), source);
    ui.click("Create extension", &files);
    ui.click("Review installation", &files);
    assert!(!path.exists(), "conversion preview is not install consent");
    ui.click("Confirm change", &files);
    let inventory = storage::load(&path).unwrap();
    assert_eq!(inventory.packages.len(), 1);
    let installed = &inventory.packages[0];
    assert!(installed.package.id.starts_with("local.script-"));
    assert!(
        installed.has(Permission::Compute)
            && installed.has(Permission::Edit)
            && installed.has(Permission::Selection)
    );
    let Step::JavaScript { javascript } = &installed.package.commands[0].steps[0] else {
        panic!("expected actual script command")
    };
    assert_eq!(javascript.source, source);
    assert_eq!(
        javascript.reads,
        vec![super::super::query::Query::Transform(broker::Field::Scale)]
    );
    assert_eq!(javascript.fields, vec![broker::Field::Scale]);
    let key = format!("{}#run", installed.package.id);
    assert!(current().unwrap().plans.contains_key(&key));
    assert!(super::super::shortcuts::entries().iter().any(|(entry, _)| entry == &key));
    let mut shortcut = super::super::shortcuts::action(&key).unwrap();
    assert!(super::super::shortcuts::bind(
        &mut shortcut,
        &ui.host.app_state()
    ));
    ACTIVE.with(|slot| slot.take());
}

#[test]
fn temporary_script_approval_binds_selection_and_publication_and_is_single_use() {
    use crate::app_ui::extensions::{draft, manifest::ScriptTransform};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    activate(snapshot(&path));
    let script: ScriptTransform = serde_json::from_value(
        serde_json::from_str::<Value>(SCRIPT).unwrap()["commands"][0]["steps"][0]["javascript"]
            .clone(),
    )
    .unwrap();
    let (mut state, _) = two_clips();
    let review = draft::Run::review(&script, None, &state).unwrap();
    assert!(review.task(&state).is_err());
    state.selection.selected_clips.reverse();
    assert!(review.approve(&state).is_err());
    state.selection.selected_clips.reverse();
    assert!(
        review.approve(&state).is_err(),
        "a failed review cannot revive"
    );
    let fresh = draft::Run::review(&script, None, &state).unwrap();
    fresh.approve(&state).unwrap();
    assert!(fresh.task(&state).is_ok());
    assert!(fresh.task(&state).is_err());
    fresh.revoke();
    let stale = draft::Run::review(&script, None, &state).unwrap();
    std::fs::write(&path, b"external publication").unwrap();
    assert!(stale.approve(&state).is_err());
    ACTIVE.with(|slot| slot.take());
}

#[test]
#[ignore = "requires the actual matching Worker and platform native runtime isolation"]
fn script_editor_runs_temporary_source_previews_and_undoes_without_installing() {
    use crate::app_ui::extensions::ScriptEditor;
    use mondrian_ui_core::widget::{
        collect_accessibility_nodes, AccessibilityRole, AccessibilityValue,
    };
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let (state, targets) = two_clips();
    let mut ui = ScriptUi::new(state, dir.path(), &path);
    let read = |host: &AppUiHost| {
        targets.map(|target| {
            let state = host.app_state();
            let scale = state
                .active_sequence()
                .unwrap()
                .find_clip(target.clip_id)
                .unwrap()
                .transform
                .get_scale(mondrian_core::TimelineTime::ZERO);
            [scale.x, scale.y]
        })
    };
    let before = read(&ui.host);
    ui.run(ScriptEditor::open_action(), &NoopPlatformService);
    let source="function transform(clips) { console.log('draft output'); return clips.map(c => ({scale:c.scale.map(v => v / 4)})); }";
    ui.replace_source(source, &NoopPlatformService);
    ui.click("Review run", &NoopPlatformService);
    assert!(!ui.host.root().has_extension_job());
    ui.click("Cancel", &NoopPlatformService);
    assert_eq!(ui.source(), source);
    ui.click("Review run", &NoopPlatformService);
    ui.click("Run once", &NoopPlatformService);
    assert!(ui.host.root().has_extension_job());
    ui.wait();
    assert_eq!(read(&ui.host), before);
    let approval = ui
        .host
        .root()
        .extension_preview_action()
        .expect("temporary script must use host review");
    assert!(collect_accessibility_nodes(ui.host.root()).iter().any(|node|
        node.role==AccessibilityRole::MultilineTextInput && node.state.read_only
        && node.name.as_deref()==Some("Script output")
        && matches!(&node.value,Some(AccessibilityValue::Text(output)) if output.contains("draft output"))
    ));
    ui.click("Apply changes", &NoopPlatformService);
    assert_eq!(
        read(&ui.host),
        before.map(|scale| scale.map(|value| value / 4.))
    );
    assert_eq!(ui.source(), source);
    assert!(!path.exists());
    assert!(std::fs::read_dir(dir.path().join("runtime-instances"))
        .unwrap()
        .next()
        .is_none());
    ui.run(approval, &NoopPlatformService);
    let applied = before.map(|scale| scale.map(|value| value / 4.));
    assert_eq!(read(&ui.host), applied);
    let failing="function transform(clips) { console.log('before error'); throw new Error('draft error'); }";
    ui.replace_source(failing, &NoopPlatformService);
    ui.click("Review run", &NoopPlatformService);
    ui.click("Run once", &NoopPlatformService);
    ui.wait();
    assert!(ui.host.root().extension_preview_action().is_none());
    assert_eq!(ui.source(), failing);
    assert!(collect_accessibility_nodes(ui.host.root()).iter().any(|node|
        node.role==AccessibilityRole::MultilineTextInput && node.state.read_only
        && node.name.as_deref()==Some("Script diagnostics")
        && matches!(&node.value,Some(AccessibilityValue::Text(output)) if output.contains("draft error") && output.contains("extension.js") && output.contains("before error"))
    ));
    assert_eq!(read(&ui.host), applied);
    let slow = "function transform(clips) { while(true) {} }";
    ui.replace_source(slow, &NoopPlatformService);
    ui.click("Review run", &NoopPlatformService);
    ui.click("Run once", &NoopPlatformService);
    assert!(ui.host.root().has_extension_job());
    ui.run(
        crate::app::ui_actions::app_shell_close_modal_action(),
        &NoopPlatformService,
    );
    ui.wait();
    assert!(ui.host.root().extension_preview_action().is_none());
    assert_eq!(ui.source(), slow);
    assert_eq!(read(&ui.host), applied);
    assert!(std::fs::read_dir(dir.path().join("runtime-instances"))
        .unwrap()
        .next()
        .is_none());
    ui.run(
        crate::app::ui_actions::app_shell_close_modal_action(),
        &NoopPlatformService,
    );
    ui.run(Action::Undo, &NoopPlatformService);
    assert_eq!(read(&ui.host), before);
    ACTIVE.with(|slot| slot.take());
}

#[test]
fn recording_preserves_public_relative_intent_and_rejects_changed_scope() {
    use super::super::macro_recording::Recorder;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    install(&path, SOURCE, GRANTS).unwrap();
    activate(snapshot(&path));
    let (mut state, _) = two_clips();
    let mut recorder = Recorder::start(&state).unwrap();
    let action = current().unwrap().action(&state, "studio.transform#smaller".into(), None);
    let Some(Request::Run(run)) = resolve(&action, &state, AppUiLocale::EnUs, None).unwrap() else {
        panic!("expected a direct command");
    };
    recorder.record(run.recorded.unwrap(), &state);
    state.selection.selected_clips.reverse();
    let another = current().unwrap().action(&state, "studio.transform#larger".into(), None);
    let Some(Request::Run(run)) = resolve(&another, &state, AppUiLocale::EnUs, None).unwrap()
    else {
        panic!("expected a direct command");
    };
    recorder.record(run.recorded.unwrap(), &state);
    let (script, skipped) = recorder.finish(&state).unwrap();
    assert_eq!(skipped, 1);
    assert_eq!(script.fields, vec![broker::Field::Scale]);
    assert_eq!(
        script.reads,
        vec![super::super::query::Query::Transform(broker::Field::Scale)]
    );
    assert!(script.source.contains("transform(clips)") && script.source.contains("clip["));
    ACTIVE.with(|slot| slot.take());
}

#[test]
#[ignore = "requires the actual matching Worker and platform native runtime isolation"]
fn recorded_workbench_macro_replays_relative_commands_with_one_undo() {
    use super::super::macro_recording::toggle_action;
    use mondrian_ui_core::widget::collect_accessibility_nodes;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    install(&path, SOURCE, GRANTS).unwrap();
    let (state, targets) = two_clips();
    let mut ui = ScriptUi::new(state, dir.path(), &path);
    let baseline = std::fs::read(&path).unwrap();
    let read = |host: &AppUiHost| {
        targets.map(|target| {
            let state = host.app_state();
            let clip = state.active_sequence().unwrap().find_clip(target.clip_id).unwrap();
            let scale = clip.transform.get_scale(mondrian_core::TimelineTime::ZERO);
            (
                [scale.x, scale.y],
                clip.transform.evaluate_opacity(mondrian_core::TimelineTime::ZERO),
            )
        })
    };
    let invoke = |ui: &mut ScriptUi, id: &str| {
        let action =
            current()
                .unwrap()
                .action(&ui.host.app_state(), format!("studio.transform#{id}"), None);
        ui.run(action, &NoopPlatformService);
    };
    let original = read(&ui.host);
    ui.run(toggle_action(), &NoopPlatformService);
    assert!(ui.host.root().recording_macro());
    invoke(&mut ui, "smaller");
    let first = read(&ui.host);
    assert_eq!(
        first,
        original.map(|(scale, opacity)| (scale.map(|x| x * 0.5), opacity))
    );
    invoke(&mut ui, "review");
    assert!(ui.host.root().extension_preview_action().is_some());
    ui.click("Cancel", &NoopPlatformService);
    assert_eq!(read(&ui.host), first);
    invoke(&mut ui, "review");
    ui.click("Apply changes", &NoopPlatformService);
    assert_eq!(
        read(&ui.host),
        first.map(|(scale, opacity)| (scale.map(|x| x * 0.5), opacity * 0.8))
    );
    // Undo is not silently turned into a raw replay action. The recording
    // keeps its valid operations and explicitly reports the omitted edit.
    ui.run(Action::Undo, &NoopPlatformService);
    assert_eq!(read(&ui.host), first);
    ui.run(toggle_action(), &NoopPlatformService);
    assert!(!ui.host.root().recording_macro());
    let script = ui.source();
    assert!(script.contains("transform(clips)"));
    assert!(
        collect_accessibility_nodes(ui.host.root()).iter().any(|node| node
            .name
            .as_deref()
            .is_some_and(|s| s.contains("Unsupported operations were omitted")))
    );
    for target in targets {
        let identity = serde_json::to_string(&target.clip_id).unwrap();
        assert!(!script.contains(identity.trim_matches('"')));
    }
    ui.click("Review run", &NoopPlatformService);
    ui.click("Run once", &NoopPlatformService);
    ui.wait();
    assert_eq!(read(&ui.host), first);
    ui.click("Apply changes", &NoopPlatformService);
    let expected = first.map(|(scale, opacity)| (scale.map(|x| (x * 0.5) * 0.5), opacity * 0.8));
    assert_eq!(read(&ui.host), expected);
    ui.run(
        crate::app::ui_actions::app_shell_close_modal_action(),
        &NoopPlatformService,
    );
    ui.run(Action::Undo, &NoopPlatformService);
    assert_eq!(read(&ui.host), first);

    // Compare independent source representations with the recorded macro:
    // identical input scope, one reviewed edit and exact undo on the same state.
    let alternatives = [
        "function transform(clips) { return clips.map(c => ({scale:c.scale.map(v => v/4), opacity:Math.fround(c.opacity*Math.fround(0.8))})); }",
        "function transform(clips) { const result=[]; for (const c of clips) { const scale=[...c.scale]; for(let i=0;i<2;i++){scale[0]=Math.fround(scale[0]*0.5);scale[1]=Math.fround(scale[1]*0.5);} result.push({scale,opacity:Math.fround(c.opacity*Math.fround(0.8))}); } return result; }",
    ];
    let files = ScriptFiles(dir.path().join("equivalent.js"));
    for source in alternatives {
        let header = json!({"api":1,"reads":["scale","opacity"],"fields":["scale","opacity"]});
        std::fs::write(&files.0, format!("// mondrian-script {header}\n{source}")).unwrap();
        ui.run(super::super::ScriptEditor::open_action(), &files);
        ui.click("Open script", &files);
        ui.wait();
        assert_eq!(ui.source(), source);
        ui.click("Review run", &files);
        ui.click("Run once", &files);
        ui.wait();
        assert_eq!(read(&ui.host), first);
        ui.click("Apply changes", &files);
        assert_eq!(read(&ui.host), expected);
        ui.run(
            crate::app::ui_actions::app_shell_close_modal_action(),
            &files,
        );
        ui.run(Action::Undo, &files);
        assert_eq!(read(&ui.host), first);
    }
    assert_eq!(std::fs::read(&path).unwrap(), baseline);
    ACTIVE.with(|slot| slot.take());
}

#[test]
fn macro_recording_includes_only_the_completed_native_parameter_gesture() {
    use super::super::macro_recording::toggle_action;
    use crate::app::{
        parameter_gesture::{ParameterGestureAction, ParameterGestureEdit},
        product_action::{ClipWriteParameterValuesPayload, ParameterValueWrite},
    };
    use mondrian_core::{automation::PropertyValue, AuthoringGestureId};
    use mondrian_timeline::clip::Transform2D;
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let (mut state, targets) = two_clips();
    state.selection.selected_clips = vec![targets[0]];
    let mut ui = ScriptUi::new(state, dir.path(), &path);
    let payload = |ui: &ScriptUi, scale: f32| {
        let state = ui.host.app_state();
        let clip = state.active_sequence().unwrap().find_clip(targets[0].clip_id).unwrap();
        let bag = clip.intrinsic_parameter_bag();
        ParameterGestureEdit::Clip(ClipWriteParameterValuesPayload {
            clip_id: targets[0].clip_id,
            writes: vec![ParameterValueWrite::Value {
                parameter: bag.address_for_path(Transform2D::SCALE_PATH).unwrap(),
                value: PropertyValue::Vec2([scale, scale].into()),
            }],
        })
    };
    ui.run(toggle_action(), &NoopPlatformService);
    // The headless fixture has no captured widget that defers a model
    // refresh. Deliver each real gesture as one input batch so rebuilding
    // the widget tree does not implicitly seal it between events.
    let kept = AuthoringGestureId::new();
    let begin = payload(&ui, 3.0);
    let update = payload(&ui, 5.0);
    for action in [
        ParameterGestureAction::Begin { gesture_id: kept, edit: begin },
        ParameterGestureAction::Update { gesture_id: kept, edit: update },
        ParameterGestureAction::Finish { gesture_id: kept },
    ] {
        ui.pending.push(action.action());
    }
    ui.host.drain_pending_actions(&ui.pending, ui.bounds, &NoopPlatformService);
    let cancelled = AuthoringGestureId::new();
    let edit = payload(&ui, 7.0);
    for action in [
        ParameterGestureAction::Begin { gesture_id: cancelled, edit },
        ParameterGestureAction::Cancel { gesture_id: cancelled },
    ] {
        ui.pending.push(action.action());
    }
    ui.host.drain_pending_actions(&ui.pending, ui.bounds, &NoopPlatformService);
    {
        let state = ui.host.app_state();
        let clip = state.active_sequence().unwrap().find_clip(targets[0].clip_id).unwrap();
        let actual = clip.transform.get_scale(mondrian_core::TimelineTime::ZERO);
        assert_eq!([actual.x, actual.y], [5.0, 5.0]);
    }
    ui.run(toggle_action(), &NoopPlatformService);
    let source = ui.source();
    let compact = source.split_whitespace().collect::<String>();
    assert!(compact.contains("[5.0,5.0]"));
    assert!(!compact.contains("[3.0,3.0]") && !compact.contains("[7.0,7.0]"));
    assert!(!path.exists());
    ACTIVE.with(|slot| slot.take());
}

fn compute_provider_manifest(publisher: &str) -> Value {
    let commands = ["match-earliest-scale", "invalid", "reject", "stall"].map(|source| {
        json!({
            "id":source,"title":source,"menus":["edit"],"when":"selection","multiple":true,
            "steps":[{"runtime":{"api":1,"reads":["scale","timeline_start"],"fields":["scale"],
                "source":source,"provider":{"id":"studio.compute-provider","minimum":1,"publisher":publisher}}}]
        })
    });
    json!({"id":"studio.compute-guest","api":1,"revision":1,"commands":commands})
}

#[test]
fn compute_provider_requires_exact_pin_and_separate_compute_grant() {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use ed25519_dalek::{Signer, SigningKey};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let secret = SigningKey::from_bytes(&[8; 32]);
    let publisher = STANDARD.encode(secret.verifying_key().to_bytes());
    let mut guest = compute_provider_manifest(&publisher);
    guest["clip_actions"] = json!(["match-earliest-scale"]);
    let mut wrong = guest["commands"][0].clone();
    wrong["id"] = json!("wrong-publisher");
    wrong["steps"][0]["runtime"]["provider"]["publisher"] =
        json!(STANDARD.encode(SigningKey::from_bytes(&[9; 32]).verifying_key().to_bytes()));
    let mut newer = guest["commands"][0].clone();
    newer["id"] = json!("newer");
    newer["steps"][0]["runtime"]["provider"]["minimum"] = json!(3);
    let commands = guest["commands"].as_array_mut().unwrap();
    commands.extend([wrong,newer,json!({"id":"composed","title":"Composed","multiple":true,"steps":[{"command":"match-earliest-scale"}]})]);
    for grant in 0..COMPUTE_GRANTS.len() {
        let mut grants = COMPUTE_GRANTS.to_vec();
        grants.remove(grant);
        assert!(install(&path, &guest.to_string(), &grants).is_err());
    }
    install(&path, &guest.to_string(), COMPUTE_GRANTS).unwrap();
    let entry = "studio.compute-guest#match-earliest-scale";
    let status = || {
        let s = snapshot(&path);
        let guest = s.inventory.find("studio.compute-guest").unwrap();
        let bindings = s.command_providers(&guest.package);
        (
            s.command_available(entry),
            bindings["match-earliest-scale"].launch,
        )
    };
    use crate::app_ui::extensions::provider::Blocker;
    assert_eq!(status(), (false, Blocker::MissingProvider));
    let package = |service: &str, revision: u32, secret: &SigningKey| {
        let manifest=json!({"id":"studio.compute-provider","api":1,"revision":revision,
            "runtime_provider":{"service":service,"protocols":[1],"workers":[{"os":std::env::consts::OS,
                "arch":std::env::consts::ARCH,"blake3":"0".repeat(64)}]}}).to_string();
        json!({"publisher":STANDARD.encode(secret.verifying_key().to_bytes()),"manifest":manifest,
            "ed25519":STANDARD.encode(secret.sign(&[b"mondrian.extension.v1\0".as_slice(),manifest.as_bytes()].concat()).to_bytes())})
    };
    install(
        &path,
        &package("web-ui", 1, &secret).to_string(),
        &[
            "--allow-provide-runtime",
            &format!("--publisher={publisher}"),
        ],
    )
    .unwrap();
    assert_eq!(status(), (false, Blocker::WrongService));
    install(
        &path,
        &package("batch-transform", 2, &secret).to_string(),
        &[
            "--allow-provide-runtime",
            &format!("--publisher={publisher}"),
        ],
    )
    .unwrap();
    assert_eq!(status(), (true, Blocker::ReadyToLaunch));
    cli::manage(
        &path,
        &["clip-actions".into(), "studio.compute-guest".into()],
    )
    .unwrap();
    assert_eq!(
        snapshot(&path).inventory.clip_actions.as_deref(),
        Some("studio.compute-guest")
    );
    let s = snapshot(&path);
    let consumer = s.inventory.find("studio.compute-guest").unwrap();
    let bindings = s.command_providers(&consumer.package);
    assert_eq!(
        bindings["wrong-publisher"].launch,
        Blocker::PublisherMismatch
    );
    assert_eq!(bindings["newer"].launch, Blocker::RevisionTooOld);
    assert_eq!(bindings["composed"].launch, Blocker::ReadyToLaunch);
    assert_eq!(s.runtime_consumers("studio.compute-provider").len(), 7);
    cli::manage(
        &path,
        &[
            "revoke".into(),
            "studio.compute-provider".into(),
            "provide-runtime".into(),
        ],
    )
    .unwrap();
    assert_eq!(status(), (false, Blocker::PermissionRequired));
    assert!(snapshot(&path).inventory.clip_actions.is_none());
}

#[test]
#[ignore = "requires the independently compiled and signed batch-transform provider"]
fn native_compute_provider_to_workbench() {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use ed25519_dalek::{Signer, SigningKey};
    use std::time::{Duration, Instant};
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let secret = SigningKey::from_bytes(&[8; 32]);
    let publisher = STANDARD.encode(secret.verifying_key().to_bytes());
    let image = std::path::PathBuf::from(std::env::var_os("MONDRIAN_NATIVE_COMPUTE").unwrap());
    let digest = blake3::hash(&std::fs::read(&image).unwrap()).to_string();
    let provider_id = "studio.compute-provider";
    let manifest=json!({"id":provider_id,"api":1,"revision":1,
        "runtime_provider":{"service":"batch-transform","protocols":[1],"workers":[{"os":std::env::consts::OS,
            "arch":std::env::consts::ARCH,"blake3":digest}]}}).to_string();
    let signed = json!({"publisher":publisher,"manifest":manifest,
        "ed25519":STANDARD.encode(secret.sign(&[b"mondrian.extension.v1\0".as_slice(),manifest.as_bytes()].concat()).to_bytes())});
    install(
        &path,
        &signed.to_string(),
        &[
            "--allow-provide-runtime",
            &format!("--publisher={publisher}"),
        ],
    )
    .unwrap();
    cli::manage(
        &path,
        &[
            "stage-worker".into(),
            provider_id.into(),
            image.as_os_str().to_owned(),
        ],
    )
    .unwrap();
    let benchmark = std::env::var_os("MONDRIAN_NATIVE_BENCHMARK").is_some();
    let mut guest_manifest = compute_provider_manifest(&publisher);
    if benchmark {
        let mut command = guest_manifest["commands"][0].clone();
        command["id"] = json!("benchmark");
        command["title"] = json!("benchmark");
        command["steps"][0]["runtime"]["source"] = json!("benchmark");
        guest_manifest["commands"].as_array_mut().unwrap().push(command);
    }
    install(&path, &guest_manifest.to_string(), COMPUTE_GRANTS).unwrap();

    let (mut state, targets) = two_clips();
    state.selection.selected_clips.reverse();
    let mut ui = ScriptUi::new(state, dir.path(), &path);
    if benchmark {
        let binding = current().unwrap().command_binding("studio.compute-guest#benchmark").unwrap();
        super::native_provider_bench::measure(&binding, &image);
    }
    let read = |state: &AppState| {
        targets.map(|target| {
            state
                .active_sequence()
                .unwrap()
                .find_clip(target.clip_id)
                .unwrap()
                .transform
                .get_scale(mondrian_core::TimelineTime::ZERO)
        })
    };
    let initial = read(&ui.host.app_state());
    assert_ne!(initial[0], initial[1]);
    let invoke = |state: &AppState, command: &str| {
        current()
            .unwrap()
            .action(state, format!("studio.compute-guest#{command}"), None)
    };
    let start = invoke(&ui.host.app_state(), "match-earliest-scale");
    ui.run(start, &NoopPlatformService);
    ui.wait();
    assert_eq!(read(&ui.host.app_state()), initial);
    let review = ui.host.root().extension_preview_action().expect("host preview");
    ui.run(review, &NoopPlatformService);
    assert_eq!(read(&ui.host.app_state()), [initial[0]; 2]);
    ui.run(Action::Undo, &NoopPlatformService);
    assert_eq!(read(&ui.host.app_state()), initial);
    if benchmark {
        let start = Instant::now();
        let action = invoke(&ui.host.app_state(), "benchmark");
        ui.run(action, &NoopPlatformService);
        ui.wait();
        let review = ui.host.root().extension_preview_action().expect("benchmark host preview");
        eprintln!(
            "native-isolation workbench-preview sample_ms={:.3}",
            start.elapsed().as_secs_f64() * 1000.
        );
        assert_eq!(read(&ui.host.app_state()), initial);
        ui.run(review, &NoopPlatformService);
        assert_eq!(read(&ui.host.app_state()), [initial[0]; 2]);
        ui.run(Action::Undo, &NoopPlatformService);
        assert_eq!(read(&ui.host.app_state()), initial);
    }
    let state = ui.host.app_state();
    let instances = dir.path().join("runtime-instances");
    let retired = || std::fs::read_dir(&instances).unwrap().next().is_none();
    let begin = |name| {
        let Some(Request::Compute(task)) =
            resolve(&invoke(&state, name), &state, AppUiLocale::EnUs, None).unwrap()
        else {
            panic!("provider unavailable");
        };
        task.start(&state, &NoopPlatformService, AppUiLocale::EnUs).unwrap().unwrap().0
    };
    let wait = |job: &super::super::compute::Job| {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !job.poll(&state) {
            assert!(Instant::now() < deadline, "provider did not retire");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    for command in ["invalid", "reject"] {
        let mut job = begin(command);
        wait(&job);
        let Err(error) = job.advance(&state, AppUiLocale::EnUs) else {
            panic!("invalid provider reply was accepted");
        };
        let text = error.to_string();
        assert!(
            if command == "reject" {
                text.contains("fixture rejection")
            } else {
                text.contains("InvalidReply")
            },
            "{text}"
        );
        assert!(retired());
        assert!(current().unwrap().faults.is_empty());
    }
    let await_instance = || {
        let deadline = Instant::now() + Duration::from_secs(5);
        while retired() {
            assert!(Instant::now() < deadline, "provider instance did not start");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let mut cancelled = begin("stall");
    await_instance();
    cancelled.cancel();
    wait(&cancelled);
    assert!(cancelled.advance(&state, AppUiLocale::EnUs).is_err());
    assert!(retired());

    let mut job = begin("stall");
    await_instance();
    assert!(!job.poll(&state));
    // Private image creation and platform launch hold the saved-inventory
    // lock. An external CLI can encounter that transient writer conflict.
    // Retry only that conflict, never a rejected publication or grant.
    let publish = |args: &[OsString]| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match cli::manage(&path, args) {
                Ok(_) => break,
                Err(error) if storage::inventory_busy(&error) => {
                    assert!(Instant::now() < deadline, "inventory remained busy");
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("{error:#}"),
            }
        }
    };
    // No monitor wake or UI state change is delivered to this job. A saved
    // provider revoke/regrant must retire the private image independently.
    publish(&[
        "revoke".into(),
        provider_id.into(),
        "provide-runtime".into(),
    ]);
    publish(&[
        "enable".into(),
        provider_id.into(),
        "--allow-provide-runtime".into(),
    ]);
    wait(&job);
    assert!(job.advance(&state, AppUiLocale::EnUs).is_err());
    assert!(retired());
    assert_eq!(read(&state), initial);
    ACTIVE.with(|slot| slot.take());
}

fn native_guest_package(revision: u32, digest: &str, entry: &str, timed: bool) -> Value {
    json!({"id":"studio.native-guest","api":1,"revision":revision,
        "native_worker":{"service":"batch-transform","protocols":[1],"workers":[{
            "os":std::env::consts::OS,"arch":std::env::consts::ARCH,"blake3":digest}]},
        "commands":[{"id":"match","title":"Native match","menus":["edit"],"multiple":true,"when":"selection",
            "steps":[{"native":{"api":1,"entry":entry,
                "reads":if timed {vec!["scale","timeline_start"]} else {vec!["scale"]},
                "fields":["scale"]}}]}]})
}

fn signed_native_guest(package: &Value) -> (String, String) {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use ed25519_dalek::{Signer, SigningKey};
    let secret = SigningKey::from_bytes(&[11; 32]);
    let publisher = STANDARD.encode(secret.verifying_key().to_bytes());
    let manifest = package.to_string();
    let signed = json!({"publisher":publisher,"manifest":manifest,
        "ed25519":STANDARD.encode(secret.sign(&[b"mondrian.extension.v1\0".as_slice(),manifest.as_bytes()].concat()).to_bytes())});
    (signed.to_string(), publisher)
}

#[test]
fn native_guest_approval_is_distinct_and_bound_to_the_signed_revision() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let package = native_guest_package(1, &"0".repeat(64), "match-scale", false);
    let (signed, publisher) = signed_native_guest(&package);
    let key_flag = format!("--publisher={publisher}");
    let grants = [
        COMPUTE_GRANTS,
        &[key_flag.as_str(), "--allow-execute-native"],
    ]
    .concat();
    assert!(install(&path, &package.to_string(), &grants).is_err());
    assert!(install(
        &path,
        &signed,
        &[COMPUTE_GRANTS, &[key_flag.as_str()]].concat()
    )
    .is_err());
    assert!(install(
        &path,
        &signed,
        &[
            COMPUTE_GRANTS,
            &[key_flag.as_str(), "--allow-provide-runtime"]
        ]
        .concat()
    )
    .is_err());
    for invalid in [("entry", json!("path/to/worker")), ("api", json!(2))] {
        let mut invalid_package = package.clone();
        invalid_package["commands"][0]["steps"][0]["native"][invalid.0] = invalid.1;
        assert!(install(&path, &signed_native_guest(&invalid_package).0, &grants).is_err());
    }
    let mut invalid = package.clone();
    invalid["optional_permissions"] = json!(["execute-native"]);
    assert!(install(&path, &signed_native_guest(&invalid).0, &grants).is_err());
    invalid = package.clone();
    invalid["runtime_provider"] = invalid["native_worker"].clone();
    assert!(install(&path, &signed_native_guest(&invalid).0, &grants).is_err());

    install(&path, &signed, &grants).unwrap();
    let s = snapshot(&path);
    let guest = s.inventory.find("studio.native-guest").unwrap();
    use crate::app_ui::extensions::manifest::Permission;
    assert!(guest.has(Permission::ExecuteNative));
    assert!(!guest.has(Permission::ProvideRuntime));
    assert!(s.command_available("studio.native-guest#match"));
    assert_eq!(s.native_commands(&guest.package)["match"], "match-scale");
    let mut update = package;
    update["revision"] = json!(2);
    let (update, _) = signed_native_guest(&update);
    assert!(install(
        &path,
        &update,
        &[COMPUTE_GRANTS, &[key_flag.as_str()]].concat()
    )
    .is_err());
    install(&path, &update, &grants).unwrap();
    let mut inventory = storage::load(&path).unwrap();
    assert_eq!(inventory.packages[0].package.revision, 2);
    // The retained signed image cannot acquire authorization merely by swapping the artifact.
    inventory.packages[0].package = inventory.packages[0].previous.take().unwrap();
    assert!(Snapshot::compile(inventory).is_err());
    assert!(cli::manage(&path, &["rollback".into(), "studio.native-guest".into()]).is_err());
    let args = std::iter::once("rollback")
        .chain(std::iter::once("studio.native-guest"))
        .chain(COMPUTE_GRANTS.iter().copied())
        .chain(["--allow-execute-native"])
        .map(OsString::from)
        .collect::<Vec<_>>();
    cli::manage(&path, &args).unwrap();
    assert_eq!(
        snapshot(&path).inventory.find("studio.native-guest").unwrap().package.revision,
        1
    );
    cli::manage(
        &path,
        &[
            "revoke".into(),
            "studio.native-guest".into(),
            "execute-native".into(),
        ],
    )
    .unwrap();
    assert!(!snapshot(&path).command_available("studio.native-guest#match"));
}

#[test]
#[ignore = "requires signed C, C++ and Rust native workers and an independent protocol failure fixture"]
fn signed_native_guest_to_workbench() {
    use std::time::{Duration, Instant};
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let id = "studio.native-guest";
    let command = "studio.native-guest#match";
    let deploy = |name: &str, revision: u32, entry: &str, timed: bool| {
        let image = std::path::PathBuf::from(std::env::var_os(name).unwrap());
        let digest = blake3::hash(&std::fs::read(&image).unwrap()).to_string();
        let (signed, publisher) =
            signed_native_guest(&native_guest_package(revision, &digest, entry, timed));
        let flag = format!("--publisher={publisher}");
        install(
            &path,
            &signed,
            &[COMPUTE_GRANTS, &[flag.as_str(), "--allow-execute-native"]].concat(),
        )
        .unwrap();
        cli::manage(
            &path,
            &["stage-worker".into(), id.into(), image.into_os_string()],
        )
        .unwrap();
        assert!(cli::manage(&path, &["verify-provider".into(), id.into()]).is_err());
        assert!(cli::manage(&path, &["verify-native".into(), id.into()])
            .unwrap()
            .contains("\"ready\":true"));
    };
    for (index, language) in ["C", "CPP", "RUST"].into_iter().enumerate() {
        deploy(
            &format!("MONDRIAN_NATIVE_GUEST_{language}"),
            (index + 1) as u32,
            "match-scale",
            false,
        );
        let (mut state, targets) = two_clips();
        state.selection.selected_clips.reverse();
        let mut ui = ScriptUi::new(state, dir.path(), &path);
        let read = |s: &AppState| {
            targets.map(|target| {
                s.active_sequence()
                    .unwrap()
                    .find_clip(target.clip_id)
                    .unwrap()
                    .transform
                    .get_scale(mondrian_core::TimelineTime::ZERO)
            })
        };
        let before = read(&ui.host.app_state());
        let action = current().unwrap().action(&ui.host.app_state(), command.into(), None);
        ui.run(action, &NoopPlatformService);
        assert!(
            ui.host.root().has_extension_job(),
            "{language} native command was not admitted: {:?}",
            ui.host.app_state().status_hint()
        );
        ui.wait();
        assert_eq!(read(&ui.host.app_state()), before);
        let review = ui.host.root().extension_preview_action().unwrap_or_else(|| {
            panic!(
                "{language} native preview missing: {:?}",
                ui.host.app_state().status_hint()
            )
        });
        ui.run(review, &NoopPlatformService);
        assert_eq!(read(&ui.host.app_state()), [before[1]; 2], "{language}");
        ui.run(Action::Undo, &NoopPlatformService);
        assert_eq!(read(&ui.host.app_state()), before);
        assert!(std::fs::read_dir(dir.path().join("runtime-instances"))
            .unwrap()
            .next()
            .is_none());
    }
    // Apply the file/network/child-process policy to the direct signed
    // guest role too. The independently compiled fixture greets only after
    // the actual OS boundary checks have succeeded.
    deploy("MONDRIAN_NATIVE_GUEST_POLICY", 4, "match-scale", false);
    deploy("MONDRIAN_NATIVE_COMPUTE", 5, "stall", true);
    activate(snapshot(&path));
    let (state, _) = two_clips();
    let action = current().unwrap().action(&state, command.into(), None);
    let Some(Request::Compute(task)) = resolve(&action, &state, AppUiLocale::EnUs, None).unwrap()
    else {
        panic!()
    };
    let (mut cancelled, _) =
        task.start(&state, &NoopPlatformService, AppUiLocale::EnUs).unwrap().unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while std::fs::read_dir(dir.path().join("runtime-instances"))
        .unwrap()
        .next()
        .is_none()
    {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    cancelled.cancel();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !cancelled.poll(&state) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(cancelled.advance(&state, AppUiLocale::EnUs).is_err());
    assert!(current().unwrap().active_package(id).is_some());
    assert!(current().unwrap().faults.is_empty());
    assert!(std::fs::read_dir(dir.path().join("runtime-instances"))
        .unwrap()
        .next()
        .is_none());
    deploy("MONDRIAN_NATIVE_COMPUTE", 6, "invalid", true);
    activate(snapshot(&path));
    let (state, _) = two_clips();
    let action = current().unwrap().action(&state, command.into(), None);
    let Some(Request::Compute(task)) = resolve(&action, &state, AppUiLocale::EnUs, None).unwrap()
    else {
        panic!()
    };
    let (mut job, _) =
        task.start(&state, &NoopPlatformService, AppUiLocale::EnUs).unwrap().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !job.poll(&state) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(job.advance(&state, AppUiLocale::EnUs).is_err());
    assert!(current().unwrap().active_package(id).is_none());
    assert!(current().unwrap().faults.contains_key(id));
    assert!(snapshot(&path).active_package(id).is_some());
    activate(snapshot(&path));
    assert!(current().unwrap().command_available(command));
    ACTIVE.with(|slot| slot.take());
}

#[test]
#[ignore = "requires a signed bundled native provider and its real sibling data fixture"]
fn native_bundled_provider_to_workbench() {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use ed25519_dalek::{Signer, SigningKey};
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let secret = SigningKey::from_bytes(&[8; 32]);
    let publisher = STANDARD.encode(secret.verifying_key().to_bytes());
    let archive = std::path::PathBuf::from(std::env::var_os("MONDRIAN_NATIVE_BUNDLE").unwrap());
    let size = std::env::var("MONDRIAN_NATIVE_BUNDLE_BYTES").unwrap().parse::<u64>().unwrap();
    let digest = blake3::hash(&std::fs::read(&archive).unwrap()).to_string();
    let manifest=json!({"id":"studio.compute-provider","api":1,"revision":1,
        "runtime_provider":{"service":"batch-transform","protocols":[1],"workers":[{"os":std::env::consts::OS,
            "arch":std::env::consts::ARCH,"blake3":digest,"bundle":{"files":2,"expanded_bytes":size}}]}}).to_string();
    let signed = json!({"publisher":publisher,"manifest":manifest,
        "ed25519":STANDARD.encode(secret.sign(&[b"mondrian.extension.v1\0".as_slice(),manifest.as_bytes()].concat()).to_bytes())});
    install(
        &path,
        &signed.to_string(),
        &[
            "--allow-provide-runtime",
            &format!("--publisher={publisher}"),
        ],
    )
    .unwrap();
    cli::manage(
        &path,
        &[
            "stage-worker".into(),
            "studio.compute-provider".into(),
            archive.into_os_string(),
        ],
    )
    .unwrap();
    install(
        &path,
        &compute_provider_manifest(&publisher).to_string(),
        COMPUTE_GRANTS,
    )
    .unwrap();
    let (mut state, targets) = two_clips();
    state.selection.selected_clips.reverse();
    let mut ui = ScriptUi::new(state, dir.path(), &path);
    let read = |s: &AppState| {
        targets.map(|target| {
            s.active_sequence()
                .unwrap()
                .find_clip(target.clip_id)
                .unwrap()
                .transform
                .get_scale(mondrian_core::TimelineTime::ZERO)
        })
    };
    let before = read(&ui.host.app_state());
    let action = current().unwrap().action(
        &ui.host.app_state(),
        "studio.compute-guest#match-earliest-scale".into(),
        None,
    );
    ui.run(action, &NoopPlatformService);
    assert!(
        ui.host.root().has_extension_job(),
        "{:?}",
        ui.host.app_state().status_hint()
    );
    ui.wait();
    let review = ui.host.root().extension_preview_action().unwrap_or_else(|| {
        panic!(
            "bundle preview missing: {:?}",
            ui.host.app_state().status_hint()
        )
    });
    assert_eq!(read(&ui.host.app_state()), before);
    ui.run(review, &NoopPlatformService);
    assert_eq!(read(&ui.host.app_state()), [before[0]; 2]);
    ui.run(Action::Undo, &NoopPlatformService);
    assert_eq!(read(&ui.host.app_state()), before);
    assert!(std::fs::read_dir(dir.path().join("runtime-instances"))
        .unwrap()
        .next()
        .is_none());
    ACTIVE.with(|slot| slot.take());
}

#[test]
#[ignore = "requires verified base and native dependency CPython runtime bundles"]
fn python_provider_to_workbench() {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use ed25519_dalek::{Signer, SigningKey};
    use std::time::{Duration, Instant};
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let secret = SigningKey::from_bytes(&[14; 32]);
    let publisher = STANDARD.encode(secret.verifying_key().to_bytes());
    let deploy = |id: &str, name: &str| {
        let archive =
            std::path::PathBuf::from(std::env::var_os(format!("MONDRIAN_PYTHON_{name}")).unwrap());
        let metadata: Value =
            serde_json::from_str(&std::env::var(format!("MONDRIAN_PYTHON_{name}_META")).unwrap())
                .unwrap();
        let digest = blake3::hash(&std::fs::read(&archive).unwrap()).to_string();
        let manifest = json!({"id":id,"api":1,"revision":1,
            "runtime_provider":{"service":"batch-transform","protocols":[1],"script_language":metadata["script_language"],"workers":[{
                "os":std::env::consts::OS,"arch":std::env::consts::ARCH,"blake3":digest,
                "bundle":metadata["bundle"]}]}})
        .to_string();
        let signed = json!({"publisher":publisher,"manifest":manifest,
            "ed25519":STANDARD.encode(secret.sign(&[b"mondrian.extension.v1\0".as_slice(),manifest.as_bytes()].concat()).to_bytes())});
        install(
            &path,
            &signed.to_string(),
            &[
                "--allow-provide-runtime",
                &format!("--publisher={publisher}"),
            ],
        )
        .unwrap();
        cli::manage(
            &path,
            &["stage-worker".into(), id.into(), archive.into_os_string()],
        )
        .unwrap();
        assert!(cli::manage(&path, &["verify-provider".into(), id.into()])
            .unwrap()
            .contains("\"ready\":true"));
        digest
    };
    let base = "studio.python-base";
    let deps = "studio.python-deps";
    let pure_digest = deploy(base, "BASE");
    let _deps_digest = deploy(deps, "DEPS");
    let pure = r#"
import importlib.util,math,sys
from fractions import Fraction
assert sys.flags.isolated and sys.flags.no_user_site
assert importlib.util.find_spec("packaging") is None
assert importlib.util.find_spec("markupsafe") is None
def transform(clips):
    first=min(clips,key=lambda clip:Fraction(int(clip["timeline_start"]["numerator"]),int(clip["timeline_start"]["denominator"])))
    print("base",math.isqrt(49))
    return [{"scale":first["scale"]} for _ in clips]
"#;
    let mut with_deps = format!(
        "SECRET = {}\nPORT = {}\n",
        serde_json::to_string(&std::env::var("MONDRIAN_PYTHON_PRIVATE").unwrap()).unwrap(),
        std::env::var("MONDRIAN_PYTHON_PORT").unwrap().parse::<u16>().unwrap()
    );
    with_deps.push_str(r#"
import os,sys,subprocess
from pathlib import Path
from fractions import Fraction
from packaging.version import Version
from markupsafe import escape,_speedups
assert Version("2.1") > Version("2.0")
assert str(escape("<")) == "&lt;"
assert _speedups.__file__.endswith((".so",".pyd"))
assert "MONDRIAN_PYTHON_TEST_SENTINEL" not in os.environ
assert sys.flags.isolated and sys.flags.no_user_site
def must_deny(path,mode):
    try:
        file=open(path,mode)
    except OSError:
        return
    file.close()
    raise RuntimeError("unexpected file authority")
def transform(clips):
    must_deny(SECRET,"rb")
    must_deny(SECRET,"ab")
    payload=Path(sys.executable).parent
    with open(payload/"provider.py","rb") as resource:
        assert resource.read(1)
    must_deny(payload/"provider.py","ab")
    must_deny(payload/"unapproved.txt","xb")
    try:
        import socket
        with socket.socket(socket.AF_INET,socket.SOCK_STREAM) as client:
            client.settimeout(0.2)
            client.connect(("127.0.0.1",PORT))
    except (OSError,ImportError):
        pass
    else:
        raise RuntimeError("unexpected network authority")
    try:
        child=subprocess.Popen([sys.executable],stdin=subprocess.DEVNULL,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
    except OSError:
        pass
    else:
        child.terminate()
        child.wait(timeout=2)
        raise RuntimeError("unexpected child authority")
    first=min(clips,key=lambda clip:Fraction(int(clip["timeline_start"]["numerator"]),int(clip["timeline_start"]["denominator"])))
    print("native wheel and isolated environment")
    return [{"scale":first["scale"]} for _ in clips]
"#);
    let command = |name: &str, provider: &str, code: &str| {
        json!({"id":name,"title":name,"multiple":true,"menus":["edit"],"when":"selection",
            "steps":[{"runtime":{"api":1,"reads":["scale","timeline_start"],"fields":["scale"],"source":code,
                "provider":{"id":provider,"minimum":1,"publisher":publisher}}}]})
    };
    let guest = json!({"id":"studio.python-tools","api":1,"revision":1,
        "commands":[command("base",base,pure),command("deps",deps,&with_deps),
                    command("invalid",deps,"def transform(:")]});
    install(&path, &guest.to_string(), COMPUTE_GRANTS).unwrap();
    let (mut state, targets) = two_clips();
    state.selection.selected_clips.reverse();
    let mut ui = ScriptUi::new(state, dir.path(), &path);
    let read = |s: &AppState| {
        targets.map(|target| {
            s.active_sequence()
                .unwrap()
                .find_clip(target.clip_id)
                .unwrap()
                .transform
                .get_scale(mondrian_core::TimelineTime::ZERO)
        })
    };
    let before = read(&ui.host.app_state());
    let key = |name: &str| format!("studio.python-tools#{name}");
    for name in ["base", "deps"] {
        let action = current().unwrap().action(&ui.host.app_state(), key(name), None);
        ui.run(action, &NoopPlatformService);
        assert!(
            ui.host.root().has_extension_job(),
            "{name}: {:?}",
            ui.host.app_state().status_hint()
        );
        ui.wait();
        assert_eq!(read(&ui.host.app_state()), before);
        let preview = ui
            .host
            .root()
            .extension_preview_action()
            .unwrap_or_else(|| panic!("{name}: {:?}", ui.host.app_state().status_hint()));
        ui.run(preview, &NoopPlatformService);
        assert_eq!(read(&ui.host.app_state()), [before[0]; 2]);
        ui.run(Action::Undo, &NoopPlatformService);
        assert_eq!(read(&ui.host.app_state()), before);
    }
    let state = ui.host.app_state();
    let action = current().unwrap().action(&state, key("invalid"), None);
    let Some(Request::Compute(task)) = resolve(&action, &state, AppUiLocale::EnUs, None).unwrap()
    else {
        panic!()
    };
    let (mut job, _) =
        task.start(&state, &NoopPlatformService, AppUiLocale::EnUs).unwrap().unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while !job.poll(&state) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    let Err(error) = job.advance(&state, AppUiLocale::EnUs) else {
        panic!("invalid Python succeeded")
    };
    assert!(
        error.to_string().contains("SyntaxError") && error.to_string().contains("extension.py"),
        "{error:#}"
    );
    assert!(current().unwrap().faults.is_empty());
    assert_eq!(read(&state), before);
    assert!(std::fs::read_dir(dir.path().join("runtime-instances"))
        .unwrap()
        .next()
        .is_none());
    drop(state);
    // The same provider now serves the native editor and a generated command.
    // Language choices distinguish two independently published environments.
    use super::super::ScriptEditor;
    let files = ScriptFiles(dir.path().join("example.py"));
    let source = r#"from packaging.version import Version
assert Version("2.1") > Version("2.0")
def transform(clips):
    print("Python editor")
    return [{"scale":[value/4 for value in clip["scale"]]} for clip in clips]
"#;
    ui.run(ScriptEditor::open_action(), &files);
    ui.choose_language("JavaScript", 2, &files);
    ui.replace_source(source, &files);
    ui.click("Save script", &files);
    ui.wait();
    let text = std::fs::read_to_string(&files.0).unwrap();
    assert!(text.starts_with("# mondrian-script ") && text.ends_with(source));
    assert!(text.contains(deps));
    ui.choose_language("Python · studio.python-deps", 1, &files);
    ui.click("Open script", &files);
    ui.wait();
    assert_eq!(ui.source(), source);
    ui.click("Review run", &files);
    ui.click("Cancel", &files);
    assert_eq!(ui.source(), source);
    ui.click("Review run", &files);
    ui.click("Run once", &files);
    ui.wait();
    assert_eq!(read(&ui.host.app_state()), before);
    ui.click("Apply changes", &files);
    assert_eq!(read(&ui.host.app_state()), before.map(|scale| scale / 4.));
    assert_eq!(ui.source(), source);
    ui.click("Create extension", &files);
    ui.click("Review installation", &files);
    ui.click("Confirm change", &files);
    let inventory = storage::load(&path).unwrap();
    let installed = inventory
        .packages
        .iter()
        .find(|item| item.package.id.starts_with("local.script-"))
        .unwrap();
    let super::super::manifest::Step::Runtime { runtime } = &installed.package.commands[0].steps[0]
    else {
        panic!("promotion must preserve the selected runtime")
    };
    assert_eq!(runtime.provider.id, deps);
    assert_eq!(runtime.provider.publisher, publisher);
    assert_eq!(runtime.source, source);
    let promoted = format!("{}#run", installed.package.id);
    assert!(current().unwrap().command_available(&promoted));
    ui.run(
        crate::app::ui_actions::app_shell_close_modal_action(),
        &files,
    );
    ui.run(Action::Undo, &files);
    assert_eq!(read(&ui.host.app_state()), before);
    let action = current().unwrap().action(&ui.host.app_state(), promoted, None);
    ui.run(action, &files);
    assert!(
        ui.host.root().has_extension_job(),
        "{:?}",
        ui.host.app_state().status_hint()
    );
    ui.wait();
    let preview = ui.host.root().extension_preview_action().unwrap_or_else(|| {
        panic!(
            "promoted Python preview: {:?}",
            ui.host.app_state().status_hint()
        )
    });
    ui.run(preview, &files);
    assert_eq!(read(&ui.host.app_state()), before.map(|scale| scale / 4.));
    ui.run(Action::Undo, &files);
    assert_eq!(read(&ui.host.app_state()), before);
    // A stale draft review is single-use and cannot revive after the provider
    // publication is removed. The other signed language remains available.
    let language = current()
        .unwrap()
        .editor_languages()
        .into_iter()
        .find(|choice| choice.provider.id == base)
        .unwrap();
    let draft = serde_json::from_value(json!({
        "api":1,"reads":["scale"],"fields":["scale"],"source":pure
    }))
    .unwrap();
    let review =
        super::super::draft::Run::review(&draft, Some(&language), &ui.host.app_state()).unwrap();
    cli::manage(&path, &["remove".into(), base.into()]).unwrap();
    assert!(review.approve(&ui.host.app_state()).is_err());
    activate(snapshot(&path));
    assert!(!current().unwrap().command_available(&key("base")));
    assert!(current().unwrap().command_available(&key("deps")));
    assert!(!dir.path().join("runtime-images").join(pure_digest).exists());
    deploy(base, "BASE");
    activate(snapshot(&path));
    assert!(
        review.approve(&ui.host.app_state()).is_err(),
        "revoked review revived"
    );
    assert!(current().unwrap().command_available(&key("base")));
    let action = current().unwrap().action(&ui.host.app_state(), key("base"), None);
    ui.run(action, &files);
    ui.wait();
    let preview = ui.host.root().extension_preview_action().expect("restored Python provider");
    ui.run(preview, &files);
    assert_eq!(read(&ui.host.app_state()), [before[0]; 2]);
    ui.run(Action::Undo, &files);
    assert_eq!(read(&ui.host.app_state()), before);
    ACTIVE.with(|slot| slot.take());
}

fn install_typescript_provider(path: &Path) -> String {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use ed25519_dalek::{Signer, SigningKey};
    let binary =
        std::path::PathBuf::from(std::env::var_os("MONDRIAN_TYPESCRIPT_PROVIDER").unwrap());
    let digest = blake3::hash(&std::fs::read(&binary).unwrap()).to_string();
    let secret = SigningKey::from_bytes(&[15; 32]);
    let publisher = STANDARD.encode(secret.verifying_key().to_bytes());
    let id = "studio.typescript";
    let manifest = json!({"id":id,"api":1,"revision":1,
    "runtime_provider":{"service":"batch-transform","protocols":[1],
        "script_language":{"name":"TypeScript","extension":"ts","comment":"slash"},
        "workers":[{"os":std::env::consts::OS,"arch":std::env::consts::ARCH,"blake3":digest}]
    }})
    .to_string();
    let signed = json!({"publisher":publisher,"manifest":manifest,
        "ed25519":STANDARD.encode(secret.sign(&[b"mondrian.extension.v1\0".as_slice(),manifest.as_bytes()].concat()).to_bytes())});
    install(
        path,
        &signed.to_string(),
        &[
            "--allow-provide-runtime",
            &format!("--publisher={publisher}"),
        ],
    )
    .unwrap();
    cli::manage(
        path,
        &["stage-worker".into(), id.into(), binary.into_os_string()],
    )
    .unwrap();
    assert!(cli::manage(path, &["verify-provider".into(), id.into()])
        .unwrap()
        .contains("\"ready\":true"));
    publisher
}

#[test]
#[ignore = "requires the matching independently built TypeScript provider executable"]
fn typescript_provider_to_workbench() {
    use super::super::{manifest::Step, ScriptEditor};
    use mondrian_ui_core::widget::{
        collect_accessibility_nodes, AccessibilityRole, AccessibilityValue,
    };
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("inventory");
    let id = "studio.typescript";
    let publisher = install_typescript_provider(&path);

    let (state, targets) = two_clips();
    let mut ui = ScriptUi::new(state, folder.path(), &path);
    let read = |s: &AppState| {
        targets.map(|target| {
            s.active_sequence()
                .unwrap()
                .find_clip(target.clip_id)
                .unwrap()
                .transform
                .get_scale(mondrian_core::TimelineTime::ZERO)
        })
    };
    let before = read(&ui.host.app_state());
    let expected = before.map(|scale| scale / 4.);
    let files = ScriptFiles(folder.path().join("example.ts"));
    let source = r#"interface Clip { scale: [number, number] }
enum Factor { Quarter = 4 }
function transform(clips: Clip[]) {
    if ("require" in globalThis || "process" in globalThis || "fetch" in globalThis) throw new Error("unexpected system API");
    return clips.map(clip => ({scale:clip.scale.map(v => v / Factor.Quarter)}));
}
"#;
    ui.run(ScriptEditor::open_action(), &files);
    ui.choose_language("JavaScript", 1, &files);
    ui.replace_source(source, &files);
    ui.click("Save script", &files);
    ui.wait();
    let saved = std::fs::read_to_string(&files.0).unwrap();
    assert!(
        saved.starts_with("// mondrian-script ") && saved.contains(id) && saved.ends_with(source)
    );
    ui.replace_source("const invalid: = 1;", &files);
    ui.click("Open script", &files);
    ui.wait();
    assert_eq!(ui.source(), source);
    ui.click("Review run", &files);
    ui.click("Run once", &files);
    assert!(ui.host.root().has_extension_job());
    ui.wait();
    assert_eq!(read(&ui.host.app_state()), before);
    ui.click("Apply changes", &files);
    assert_eq!(read(&ui.host.app_state()), expected);
    ui.click("Create extension", &files);
    ui.click("Review installation", &files);
    ui.click("Confirm change", &files);
    let inventory = storage::load(&path).unwrap();
    let installed = inventory
        .packages
        .iter()
        .find(|item| item.package.id.starts_with("local.script-"))
        .unwrap();
    let Step::Runtime { runtime } = &installed.package.commands[0].steps[0] else {
        panic!("expected TypeScript runtime command")
    };
    assert_eq!(runtime.provider.id, id);
    assert_eq!(runtime.provider.publisher, publisher);
    assert_eq!(runtime.source, source);
    let promoted = format!("{}#run", installed.package.id);
    ui.run(
        crate::app::ui_actions::app_shell_close_modal_action(),
        &files,
    );
    ui.run(Action::Undo, &files);
    assert_eq!(read(&ui.host.app_state()), before);
    let action = current().unwrap().action(&ui.host.app_state(), promoted, None);
    ui.run(action, &files);
    ui.wait();
    let preview = ui.host.root().extension_preview_action().unwrap_or_else(|| {
        panic!(
            "published TypeScript: {:?}",
            ui.host.app_state().status_hint()
        )
    });
    ui.run(preview, &files);
    assert_eq!(read(&ui.host.app_state()), expected);
    ui.run(Action::Undo, &files);
    assert_eq!(read(&ui.host.app_state()), before);

    ui.run(ScriptEditor::open_action(), &files);
    ui.choose_language("JavaScript", 1, &files);
    let error_source="interface Clip { scale: [number, number] }\n\nfunction fail(): never {\n    throw new Error('source map fixture');\n}\nfunction transform(clips: Clip[]) { return clips.map(() => fail()); }";
    ui.replace_source(error_source, &files);
    ui.click("Review run", &files);
    ui.click("Run once", &files);
    ui.wait();
    assert!(ui.host.root().extension_preview_action().is_none());
    assert!(collect_accessibility_nodes(ui.host.root()).iter().any(|node|
        node.role==AccessibilityRole::MultilineTextInput && node.state.read_only
        && node.name.as_deref()==Some("Script diagnostics")
        && matches!(&node.value,Some(AccessibilityValue::Text(output)) if output.contains("extension.ts:4:") && output.contains("source map fixture"))
    ));
    assert_eq!(read(&ui.host.app_state()), before);
    assert!(current().unwrap().faults.is_empty());
    ui.replace_source(
        "function transform(_clips: unknown[]) { while (true) {} }",
        &files,
    );
    ui.click("Review run", &files);
    ui.click("Run once", &files);
    assert!(ui.host.root().has_extension_job());
    ui.run(
        crate::app::ui_actions::app_shell_close_modal_action(),
        &files,
    );
    ui.wait();
    assert!(ui.host.root().extension_preview_action().is_none());
    assert_eq!(read(&ui.host.app_state()), before);
    assert!(std::fs::read_dir(folder.path().join("runtime-instances"))
        .unwrap()
        .next()
        .is_none());
    ACTIVE.with(|slot| slot.take());
}
