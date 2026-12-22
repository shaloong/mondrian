use super::*;
use crate::app_ui::extensions::{dock, resolve_with_input, PanelInput};
use mondrian_core::{automation::PropertyValue, BasicTitle, TimelineTime};
use mondrian_timeline::{Clip, Sequence};

const PACKAGE: &str = include_str!("../../../../../docs/extensions/examples/web-titles.json");
const EDIT: &[&str] = &["--allow-edit"];
const KEY: &str = "studio.web-titles#replace";

fn titles() -> (AppState, [crate::app::SelectedClipRef; 2]) {
    let mut sequence = Sequence::new("titles");
    let duration = TimelineTime::from_frame_position(mondrian_core::FramePosition::new(
        16,
        sequence.time_base(),
    ))
    .unwrap();
    let targets = [(TimelineTime::ZERO, "First"), (duration, "第二个")].map(|(start, title)| {
        let clip = Clip::new_basic_title(
            title,
            mondrian_core::default_basic_title_font_family(),
            start,
            duration,
        )
        .unwrap();
        let track = &mut sequence.video_tracks[0];
        let target = crate::app::SelectedClipRef {
            clip_id: clip.id,
            track_id: track.id,
            is_video_track: true,
        };
        track.add_clip(clip).unwrap();
        target
    });
    let mut state = AppState::new();
    state.test_set_sequence(Some(sequence));
    state.selection.selected_clips = targets.to_vec();
    (state, targets)
}

#[test]
fn only_an_explicit_reviewed_text_binding_can_edit_titles() {
    let _guard = theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store");
    assert!(install(&path, PACKAGE, &[]).is_err());
    let package: Value = serde_json::from_str(PACKAGE).unwrap();
    for html in [
        "<input type='range' data-command='replace'/><button data-command='replace'/>",
        "<input type='text' value='a' data-command='replace'/><button data-command='replace'/>",
        "<input type='text' data-command='replace'/>",
    ] {
        let mut invalid = package.clone();
        invalid["windows"][0]["web"]["html"] = json!(html);
        assert!(
            install(&path, &invalid.to_string(), EDIT).is_err(),
            "{html}"
        );
    }
    let mut invalid = package.clone();
    invalid["commands"][0]["preview"] = json!(false);
    assert!(install(&path, &invalid.to_string(), EDIT).is_err());
    let mut invalid = package.clone();
    invalid["commands"][0]["steps"] = json!(["edit.delete_selection",{"title_text":"replace"}]);
    assert!(install(&path, &invalid.to_string(), EDIT).is_err());
    let mut invalid = package;
    invalid["commands"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"alias","title":"Alias","preview":true,"steps":[{"command":"replace"}]}));
    assert!(install(&path, &invalid.to_string(), EDIT).is_err());
    assert!(!path.exists());
    install(&path, PACKAGE, EDIT).unwrap();
    activate(snapshot(&path));
    let (mut state, _) = titles();
    let action = current().unwrap().action(&state, KEY.into(), None);
    let submit = |state: &AppState, input| {
        resolve_with_input(&action, state, AppUiLocale::EnUs, None, input)
    };
    assert!(submit(&state, None).is_err());
    assert!(submit(&state, Some(PanelInput { title: None, ticks: vec![1] })).is_err());
    for text in ["", "   ", "abc\0", "x\ny", &"汉".repeat(342)] {
        assert!(submit(
            &state,
            Some(PanelInput { title: Some(text.into()), ticks: vec![] })
        )
        .is_err());
    }
    let input = || Some(PanelInput { title: Some("First".into()), ticks: vec![] });
    let Some(Request::Preview(mut preview)) = submit(&state, input()).unwrap() else {
        panic!()
    };
    state.selection.selected_clips.reverse();
    assert!(submit(&state, input()).is_err());
    assert!(preview.confirm(&preview.approval(), &state).is_err());
    let (other, _) = two_clips();
    assert!(!plan::available(&current().unwrap(), KEY, &other));
    ACTIVE.with(|slot| slot.take());
}

#[test]
#[ignore = "requires a deployed Web panel engine and desktop session"]
fn browser_to_dock_native_title_ime_review_and_atomic_undo() {
    let _guard = theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store");
    install(&path, PACKAGE, EDIT).unwrap();
    activate(snapshot(&path));
    let (state, targets) = titles();
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        dir.path().join("prefs"),
    );
    let panel = PanelKind::Extension(dock::panel_id("studio.web-titles", "titles"));
    let pending = PendingUiActions::default();
    let run = |host: &mut AppUiHost, action| {
        pending.push(action);
        host.drain_pending_actions(
            &pending,
            Rect::new(0., 0., 1280., 720.),
            &NoopPlatformService,
        );
    };
    let read = |host: &AppUiHost| {
        targets.map(|t| {
            host.app_state()
                .active_sequence()
                .unwrap()
                .find_clip(t.clip_id)
                .unwrap()
                .intrinsic_parameter_bag()
                .property(BasicTitle::TEXT_PATH)
                .unwrap()
                .static_value()
                .clone()
        })
    };
    let before = read(&host);
    run(&mut host, Action::FocusPanel(panel));
    let mut panels = Panels::new(4096);
    let density = 1.5;
    assert!(wait(&mut host, &mut panels, density).is_empty());
    let serial = panels.frames().next().unwrap().serial;
    let view = mounted(host.root(), panel).unwrap();
    let nodes = collect_accessibility_nodes(view);
    assert_eq!(nodes.len(), 2);
    assert_eq!(nodes[0].role, AccessibilityRole::TextInput);
    let field = nodes[0].widget_id;
    let position = view.child(0).unwrap().accessibility_bounds().unwrap().center();
    let views = DockViews::project(
        &host.app_state(),
        &Localizer::new(AppUiLocale::EnUs).unwrap(),
    );
    let check = |host: &AppUiHost, id: mondrian_ui_core::WidgetId| {
        views.clone().resolve(
            [host.root() as &dyn Widget],
            &dock::invoke(id.0, "replace"),
            &host.app_state(),
            AppUiLocale::EnUs,
            None,
        )
    };
    let stale = nodes[1].widget_id;
    assert!(check(&host, stale).is_err());
    let mut router = EventRouter::new(host.active_root().id());
    let route = |router: &mut EventRouter, host: &mut AppUiHost, event: UiEvent| {
        assert_eq!(
            router.route(
                event,
                &mut WidgetTreeView::new(host.active_root_mut()),
                &|_| panic!("unexpected editor action")
            ),
            EventResult::Handled
        );
    };
    let button = MouseButton::Left;
    let modifiers = Modifiers::none();
    route(
        &mut router,
        &mut host,
        UiEvent::MouseDown { position, button, modifiers },
    );
    route(
        &mut router,
        &mut host,
        UiEvent::MouseUp { position, button, modifiers },
    );
    assert_eq!(router.focused(), Some(field));
    route(&mut router, &mut host, UiEvent::ImePreedit("zi".into()));
    let ime = router.take_ime_request().unwrap();
    assert!(ime.enabled && ime.cursor_area.is_some());
    route(&mut router, &mut host, UiEvent::ImeCommit("字幕".into()));
    assert!(check(&host, stale).is_err());
    assert!(wait(&mut host, &mut panels, density).is_empty());
    let submit = |host: &AppUiHost| mounted(host.root(), panel).unwrap().child(1).unwrap().id();
    let old = submit(&host);
    assert!(matches!(check(&host, old), Ok(Some(Request::Preview(_)))));
    route(&mut router, &mut host, UiEvent::ImePreedit("hou".into()));
    assert!(check(&host, old).is_err());
    route(&mut router, &mut host, UiEvent::ImeCancel);
    route(&mut router, &mut host, UiEvent::TextInput("x".into()));
    assert!(check(&host, old).is_err());
    route(
        &mut router,
        &mut host,
        UiEvent::KeyDown { key: KeyCode::Z, modifiers: Modifiers::primary() },
    );
    assert!(wait(&mut host, &mut panels, density).is_empty());
    assert!(check(&host, old).is_err());
    assert_eq!(panels.frames().next().unwrap().serial, serial);
    // Focused text input defers a model rebuild. Only after focus moves
    // away should the old button expire and the draft reach a new field.
    let retired = submit(&host);
    let bounds = Rect::new(0., 0., 1280., 720.);
    host.mark_dirty();
    host.refresh_if_dirty(bounds);
    assert!(host.has_pending_ui_refresh());
    assert!(!host.needs_ui_redraw());
    assert_eq!(submit(&host), retired);
    assert!(router.focus_widget(
        &mut WidgetTreeView::new(host.active_root_mut()),
        retired,
        &|_| panic!()
    ));
    assert!(host.needs_ui_redraw());
    host.refresh_if_dirty(bounds);
    assert!(wait(&mut host, &mut panels, density).is_empty());
    assert!(check(&host, retired).is_err());
    assert_eq!(panels.frames().next().unwrap().serial, serial);
    let current = submit(&host);
    assert_ne!(retired, current);
    assert!(router.focus_widget(
        &mut WidgetTreeView::new(host.active_root_mut()),
        current,
        &|_| panic!()
    ));
    assert_eq!(
        router.route(
            UiEvent::KeyDown { key: KeyCode::Enter, modifiers },
            &mut WidgetTreeView::new(host.active_root_mut()),
            &|a| pending.push(a)
        ),
        EventResult::Handled
    );
    host.drain_pending_actions(
        &pending,
        Rect::new(0., 0., 1280., 720.),
        &NoopPlatformService,
    );
    let confirm = host.root().extension_preview_action().expect("title review");
    assert_eq!(read(&host), before);
    run(&mut host, confirm);
    assert_eq!(
        read(&host),
        [
            PropertyValue::Text("字幕".into()),
            PropertyValue::Text("字幕".into())
        ]
    );
    run(&mut host, Action::Undo);
    assert_eq!(read(&host), before);
    assert!(panels.shutdown());
    ACTIVE.with(|slot| slot.take());
}

const STYLE: &str = include_str!("../../../../../docs/extensions/examples/web-title-style.json");

#[test]
fn title_and_transform_require_the_complete_host_form_and_one_grant() {
    let _guard = theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store");
    let package: Value = serde_json::from_str(STYLE).unwrap();
    let markup = package["windows"][0]["web"]["html"].as_str().unwrap();
    let text = "<input type='text' data-command='apply'/>";
    let range = "<input type='range' data-command='apply' data-field='opacity'/>";
    for bad in [
        markup.replace(text, ""),
        markup.replace(range, ""),
        markup.replace(text, &text.repeat(2)),
        markup.replace(range, "<input type='range' data-command='apply'/>"),
        markup.replace(
            text,
            "<input type='text' data-command='apply' data-field='opacity'/>",
        ),
    ] {
        let mut invalid = package.clone();
        invalid["windows"][0]["web"]["html"] = bad.into();
        assert!(install(&path, &invalid.to_string(), EDIT).is_err());
    }
    let mut duplicate = package;
    duplicate["commands"][0]["steps"]
        .as_array_mut()
        .unwrap()
        .push(json!({"title_text":"replace"}));
    assert!(install(&path, &duplicate.to_string(), EDIT).is_err());
    assert!(install(&path, STYLE, &["--allow-selection"]).is_err());
    install(&path, STYLE, EDIT).unwrap();
    activate(snapshot(&path));
    let (state, _) = titles();
    let command = "studio.title-style#apply";
    let action = current().unwrap().action(&state, command.into(), None);
    let submit = |title: Option<&str>, ticks| {
        resolve_with_input(
            &action,
            &state,
            AppUiLocale::EnUs,
            None,
            Some(PanelInput { title: title.map(str::to_owned), ticks }),
        )
    };
    assert!(submit(None, vec![50]).is_err());
    assert!(submit(Some("   "), vec![50]).is_err());
    assert!(submit(Some("First"), vec![]).is_err());
    assert!(submit(Some("First"), vec![50, 10]).is_err());
    assert!(submit(Some("First"), vec![u16::MAX]).is_err());
    let Some(Request::Preview(mut review)) = submit(Some("First"), vec![50]).unwrap() else {
        panic!()
    };
    let approval = review.approval();
    cli::manage(
        &path,
        &["revoke".into(), "studio.title-style".into(), "edit".into()],
    )
    .unwrap();
    activate(snapshot(&path));
    assert!(review.confirm(&approval, &state).is_err());
    assert!(!state.can_undo_action());
    ACTIVE.with(|slot| slot.take());
}

#[test]
#[ignore = "requires a deployed Web panel engine and desktop session"]
fn browser_to_dock_title_and_range_share_one_review_and_one_undo() {
    let _guard = theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store");
    install(&path, STYLE, EDIT).unwrap();
    activate(snapshot(&path));
    let (state, targets) = titles();
    let before = state.active_sequence().unwrap().clone();
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        dir.path().join("prefs"),
    );
    let panel = PanelKind::Extension(dock::panel_id("studio.title-style", "titles"));
    let pending = PendingUiActions::default();
    let run = |host: &mut AppUiHost, action| {
        pending.push(action);
        host.drain_pending_actions(
            &pending,
            Rect::new(0., 0., 1280., 720.),
            &NoopPlatformService,
        );
    };
    run(&mut host, Action::FocusPanel(panel));
    let mut panels = Panels::new(4096);
    let density = 1.5;
    assert!(wait(&mut host, &mut panels, density).is_empty());
    let serial = panels.frames().next().unwrap().serial;
    let nodes = collect_accessibility_nodes(mounted(host.root(), panel).unwrap());
    assert_eq!(nodes.len(), 3);
    assert_eq!(nodes[0].role, AccessibilityRole::TextInput);
    assert_eq!(nodes[1].role, AccessibilityRole::Slider);
    let mut router = EventRouter::new(host.active_root().id());
    let mut send = |host: &mut AppUiHost, i: usize, event| {
        let mut tree = WidgetTreeView::new(host.active_root_mut());
        assert!(router.focus_widget(&mut tree, nodes[i].widget_id, &|_| panic!()));
        assert_eq!(
            router.route(event, &mut tree, &|_| panic!()),
            EventResult::Handled
        );
    };
    // The first title already matches. Its opacity must still change.
    send(&mut host, 0, UiEvent::TextInput("First".into()));
    assert!(wait(&mut host, &mut panels, density).is_empty());
    assert_eq!(panels.frames().next().unwrap().serial, serial);
    let old = mounted(host.root(), panel).unwrap().child(2).unwrap().id();
    for key in [KeyCode::Home, KeyCode::Right] {
        send(
            &mut host,
            1,
            UiEvent::KeyDown { key, modifiers: Modifiers::none() },
        );
    }
    assert!(wait(&mut host, &mut panels, density).is_empty());
    assert_ne!(panels.frames().next().unwrap().serial, serial);
    let button = mounted(host.root(), panel).unwrap().child(2).unwrap().id();
    assert_ne!(old, button);
    run(&mut host, dock::invoke(old.0, "apply"));
    assert!(host.root().extension_preview_action().is_none());
    run(&mut host, dock::invoke(button.0, "apply"));
    let approve = host.root().extension_preview_action().expect("mixed review");
    let unchanged = |host: &AppUiHost| {
        host.app_state()
            .active_sequence()
            .unwrap()
            .author_state_eq_ignoring_revision(&before)
    };
    assert!(unchanged(&host));
    run(&mut host, approve);
    for target in targets {
        let state = host.app_state();
        let clip = state.active_sequence().unwrap().find_clip(target.clip_id).unwrap();
        let bag = clip.intrinsic_parameter_bag();
        assert_eq!(
            bag.property(BasicTitle::TEXT_PATH).unwrap().static_value(),
            &PropertyValue::Text("First".into())
        );
        assert_eq!(clip.transform.evaluate_opacity(TimelineTime::ZERO), 0.01);
    }
    run(&mut host, Action::Undo);
    assert!(unchanged(&host));
    assert!(panels.shutdown());
    ACTIVE.with(|slot| slot.take());
}
