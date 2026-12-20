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
    assert!(submit(&state, Some(PanelInput::Ticks(vec![1]))).is_err());
    for text in ["", "   ", "abc\0", "x\ny", &"汉".repeat(342)] {
        assert!(submit(&state, Some(PanelInput::Text(text.into()))).is_err());
    }
    let input = || Some(PanelInput::Text("First".into()));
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
    let current = submit(&host);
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
