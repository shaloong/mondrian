use super::*;
use crate::app_ui::extensions::{
    broker::{Field, Setting},
    dock,
    range::Range,
};

const PACKAGE: &str = include_str!("../../../../../docs/extensions/examples/web-opacity.json");
const EDIT: &[&str] = &["--allow-edit"];

#[test]
fn range_interpolates_discrete_values_without_float_overflow() {
    let r = Range {
        field: Field::RotationDegrees,
        min: -f32::MAX,
        max: f32::MAX,
        steps: 10,
        initial: 5,
    };
    assert!(r.valid());
    for (tick, value) in [(0, r.min), (5, 0.), (10, r.max)] {
        assert_eq!(r.setting(tick), Some(Setting::RotationDegrees(value)));
    }
    assert_eq!(r.setting(11), None);
    let scale = Range { field: Field::Scale, min: 0.5, max: 1.5, ..r };
    assert_eq!(scale.setting(5), Some(Setting::Scale([1., 1.])));
}

#[test]
fn range_requires_edit_review_and_unambiguous_bindings() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store");
    let original: Value = serde_json::from_str(PACKAGE).unwrap();
    assert!(install(&path, PACKAGE, &[]).is_err());
    for (key, value) in [
        ("field", json!("anchor")),
        ("steps", json!(0)),
        ("steps", json!(65536)),
        ("initial", json!(101)),
        ("initial", json!(1.2)),
        ("min", json!(1)),
        ("max", json!(1.1)),
    ] {
        let mut p = original.clone();
        p["commands"][0]["steps"][0]["range"][key] = value;
        assert!(install(&path, &p.to_string(), EDIT).is_err(), "{key}");
    }
    for html in [
    "<input type='range' data-command='fade'/>",
    "<button data-command='fade'/>",
    "<input type='range' data-command='fade'/><input type='range' data-command='fade'/><button data-command='fade'/>",
    "<input type='file' data-command='fade'/><button data-command='fade'/>",
    "<input type='range' data-command='fade' value='0'/><button data-command='fade'/>",
 ] {
    let mut p=original.clone();
    p["windows"][0]["web"]["html"]=json!(html);
    assert!(install(&path,&p.to_string(),EDIT).is_err(),"{html}");
 }
    let mut p = original.clone();
    p["commands"][0]["preview"] = json!(false);
    assert!(install(&path, &p.to_string(), EDIT).is_err());
    let mut p = original.clone();
    p["commands"][0]["menus"] = json!(["window"]);
    assert!(install(&path, &p.to_string(), EDIT).is_err());
    let mut p = original;
    p["commands"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"nested","title":"Nested","preview":true,"steps":[{"command":"fade"}]}));
    assert!(install(&path, &p.to_string(), EDIT).is_err());
    assert!(!path.exists());
    install(&path, PACKAGE, EDIT).unwrap();
}

#[test]
fn range_rejects_unbound_or_modified_proposals() {
    let _guard = theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store");
    install(&path, PACKAGE, EDIT).unwrap();
    activate(snapshot(&path));
    let (state, _) = two_clips();
    let action = current().unwrap().action(&state, "studio.web-opacity#fade".into(), None);
    assert!(resolve(&action, &state, AppUiLocale::EnUs, None).is_err());
    let Action::Custom { payload, .. } = action else {
        panic!()
    };
    let call = serde_json::from_value(payload).unwrap();
    let mut req = broker::Request::begin(&call, &state, None).unwrap();
    assert!(req.evaluate().is_err());
    assert!(req.bind_ranges(Some(&[u16::MAX])).is_err());
    req.bind_ranges(Some(&[50])).unwrap();
    let mut writes = req.evaluate().unwrap();
    writes[1] = serde_json::from_value(json!({"api":1,"writes":[{"opacity":0.45}]})).unwrap();
    assert!(req.finish(&state, None, writes).is_err());
    ACTIVE.with(|slot| slot.take());
}

#[test]
#[ignore = "requires a deployed Web panel engine and desktop session"]
fn browser_to_dock_range_drag_keyboard_preview_and_undo() {
    exercise_range(0);
}

#[test]
#[ignore = "two minutes of sustained pointer input on a deployed Web panel"]
fn web_range_sustained_drag_preview_and_undo() {
    exercise_range(4);
}

fn exercise_range(windows: usize) {
    let _guard = theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store");
    install(&path, PACKAGE, EDIT).unwrap();
    activate(snapshot(&path));
    let (state, targets) = two_clips();
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        dir.path().join("prefs"),
    );
    let panel = PanelKind::Extension(dock::panel_id("studio.web-opacity", "mix"));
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
                .transform
                .evaluate_opacity(mondrian_core::TimelineTime::ZERO)
        })
    };
    let before = read(&host);
    run(&mut host, Action::FocusPanel(panel));
    let mut panels = Panels::new(4096);
    let density = 1.5;
    assert!(wait(&mut host, &mut panels, density).is_empty());
    let frame = panels.frames().next().expect("missing range bitmap");
    let pixels = frame.pixels.clone();
    let view = mounted(host.root(), panel).unwrap();
    let nodes = collect_accessibility_nodes(view);
    assert_eq!(nodes.len(), 2);
    assert_eq!(nodes[0].role, AccessibilityRole::Slider);
    let initial = nodes[0].value.clone();
    let slider = nodes[0].widget_id;
    let bounds = view.child(0).unwrap().accessibility_bounds().unwrap();
    let stale = dock::invoke(nodes[1].widget_id.0, "fade");
    let loc = Localizer::new(AppUiLocale::EnUs).unwrap();
    let views = DockViews::project(&host.app_state(), &loc);
    let check = |host: &AppUiHost| {
        views.clone().resolve(
            [host.root() as &dyn Widget],
            &stale,
            &host.app_state(),
            AppUiLocale::EnUs,
            None,
        )
    };
    assert!(matches!(check(&host), Ok(Some(Request::Preview(_)))));
    let mut router = EventRouter::new(host.active_root().id());
    let modifiers = Modifiers::none();
    let button = MouseButton::Left;
    let start = bounds.center();
    let end = Point::new(bounds.x + 1., start.y);
    let route = |router: &mut EventRouter, host: &mut AppUiHost, event: UiEvent| {
        assert_eq!(
            router.route(
                event.clone(),
                &mut WidgetTreeView::new(host.active_root_mut()),
                &|_| panic!("unexpected editor command")
            ),
            EventResult::Handled,
            "{event:?}"
        );
    };
    route(
        &mut router,
        &mut host,
        UiEvent::MouseDown { position: start, button, modifiers },
    );
    assert!(host.has_transient_interaction());
    assert!(check(&host).is_err());
    assert!(host.root_mut().poll_web_panels(&mut panels, density).pending);
    if windows > 0 {
        let [width, height] = panels.frames().next().unwrap().size;
        let mut gpu = TestUiFramebuffer::new((width.next_multiple_of(64), height));
        for window in 0..windows {
            sample_drag(window, &mut gpu, &mut panels, |panels, ratio| {
                let start_time = Instant::now();
                let position = Point::new(bounds.x + bounds.width * ratio, start.y);
                route(
                    &mut router,
                    &mut host,
                    UiEvent::MouseMove { position, modifiers },
                );
                let poll = host.root_mut().poll_web_panels(panels, density);
                let cost = start_time.elapsed();
                assert!(poll.actions.is_empty());
                if poll.repaint {
                    assert_eq!(
                        mounted(host.root(), panel).unwrap().child(0).unwrap().id(),
                        slider
                    );
                }
                cost
            });
            assert_eq!(
                mounted(host.root(), panel).unwrap().child(0).unwrap().id(),
                slider
            );
            assert!(host.has_transient_interaction());
            assert!(check(&host).is_err());
            assert_eq!(read(&host), before);
        }
    }
    route(
        &mut router,
        &mut host,
        UiEvent::MouseMove { position: end, modifiers },
    );
    route(
        &mut router,
        &mut host,
        UiEvent::MouseUp { position: end, button, modifiers },
    );
    assert!(wait(&mut host, &mut panels, density).is_empty());
    assert!(check(&host).is_err());
    assert!(pixels != panels.frames().next().unwrap().pixels);
    assert_eq!(
        mounted(host.root(), panel).unwrap().child(0).unwrap().id(),
        slider
    );
    assert!(router.focus_widget(
        &mut WidgetTreeView::new(host.active_root_mut()),
        slider,
        &|_| panic!()
    ));
    // The drag has already reached minimum. An unchanged Home is a
    // no-op, so exercise both keyboard endpoints from the opposite bound.
    let node = mounted(host.root(), panel).unwrap().child(0).unwrap().accessibility().unwrap();
    assert!(
        matches!(node.value,Some(mondrian_ui_core::AccessibilityValue::Number{value,min,..}) if value==min)
    );
    for key in [KeyCode::End, KeyCode::Home, KeyCode::Right] {
        route(&mut router, &mut host, UiEvent::KeyDown { key, modifiers });
    }
    assert!(wait(&mut host, &mut panels, density).is_empty());
    let submit = mounted(host.root(), panel).unwrap().child(1).unwrap().id();
    assert!(router.focus_widget(
        &mut WidgetTreeView::new(host.active_root_mut()),
        submit,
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
    let confirm = host.root().extension_preview_action().expect("range preview");
    assert_eq!(read(&host), before);
    run(&mut host, confirm);
    assert_eq!(read(&host), [0.01; 2]);
    run(&mut host, Action::Undo);
    assert_eq!(read(&host), before);
    assert!(wait(&mut host, &mut panels, density).is_empty());
    let value = |host: &AppUiHost| {
        mounted(host.root(), panel)
            .unwrap()
            .child(0)
            .unwrap()
            .accessibility()
            .unwrap()
            .value
    };
    assert_eq!(value(&host), initial, "do not carry a draft across an edit");

    // Same pixels, different target order. Neither text nor slider drafts
    // may follow the controls into this new selection.
    let id = mounted(host.root(), panel).unwrap().child(0).unwrap().id();
    assert!(router.focus_widget(
        &mut WidgetTreeView::new(host.active_root_mut()),
        id,
        &|_| panic!()
    ));
    let key = match &initial {
        Some(mondrian_ui_core::AccessibilityValue::Number { value, max, .. }) if value == max => {
            KeyCode::Home
        }
        _ => KeyCode::End,
    };
    route(&mut router, &mut host, UiEvent::KeyDown { key, modifiers });
    assert!(wait(&mut host, &mut panels, density).is_empty());
    assert_ne!(value(&host), initial);
    host.with_validation_app_state_mut(|state| state.selection.selected_clips.reverse());
    host.mark_dirty();
    host.refresh_if_dirty(Rect::new(0., 0., 1280., 720.));
    assert!(wait(&mut host, &mut panels, density).is_empty());
    assert_eq!(value(&host), initial);
    assert!(panels.shutdown());
    ACTIVE.with(|slot| slot.take());
}

const FORM: &str = include_str!("../../../../../docs/extensions/examples/web-transform.json");

#[test]
fn form_requires_one_input_per_field_and_binds_the_whole_submission_once() {
    let _guard = theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store");
    let original: Value = serde_json::from_str(FORM).unwrap();
    let html = original["windows"][0]["web"]["html"].as_str().unwrap();
    for invalid in [
        html.replace(" data-field='opacity'", ""),
        html.replace("data-field='opacity'", "data-field='scale'"),
        html.replacen("data-field='opacity'", "data-field='rotation_degrees'", 1),
        html.replace("type='range'", "type='text'"),
        html.replace(
            "<input type='range' data-command='apply' data-field='scale'/>",
            "",
        ),
        html.replace("<button data-command='apply'/>", ""),
    ] {
        let mut p = original.clone();
        p["windows"][0]["web"]["html"] = json!(invalid);
        assert!(install(&path, &p.to_string(), EDIT).is_err());
    }
    for (pointer, value) in [
        ("/commands/0/preview", json!(false)),
        ("/commands/0/steps/1/range/field", json!("scale")),
        ("/commands/0/steps/1", json!({"set":{"opacity":0.5}})),
        ("/windows/0/buttons", json!(["apply", "apply"])),
    ] {
        let mut p = original.clone();
        *p.pointer_mut(pointer).unwrap() = value;
        assert!(install(&path, &p.to_string(), EDIT).is_err());
    }
    assert!(!path.exists());
    install(&path, FORM, EDIT).unwrap();
    activate(snapshot(&path));
    let (state, _) = two_clips();
    let Action::Custom { payload, .. } =
        current().unwrap().action(&state, "studio.web-transform#apply".into(), None)
    else {
        panic!()
    };
    let call = serde_json::from_value(payload).unwrap();
    let mut req = broker::Request::begin(&call, &state, None).unwrap();
    for input in [
        None,
        Some(&[][..]),
        Some(&[1]),
        Some(&[1, 2, 3]),
        Some(&[1, u16::MAX]),
    ] {
        assert!(req.bind_ranges(input).is_err());
        assert!(req.evaluate().is_err());
    }
    req.bind_ranges(Some(&[0, 0])).unwrap();
    assert!(req.bind_ranges(Some(&[1, 1])).is_err());
    let mut writes = req.evaluate().unwrap();
    // Keep the first field correct and alter just the last value on the second clip.
    writes[1] =
        serde_json::from_value(json!({"api":1,"writes":[{"scale":[0.5,0.5]},{"opacity":0.25}]}))
            .unwrap();
    assert!(req.finish(&state, None, writes).is_err());
    ACTIVE.with(|slot| slot.take());
}

#[test]
#[ignore = "requires a deployed Web panel engine and desktop session"]
fn browser_to_dock_form_uses_named_fields_in_dom_order_and_undoes_both_clips_once() {
    let _guard = theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store");
    install(&path, FORM, EDIT).unwrap();
    activate(snapshot(&path));
    let (state, targets) = two_clips();
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        dir.path().join("prefs"),
    );
    let panel = PanelKind::Extension(dock::panel_id("studio.web-transform", "transform"));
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
        targets.map(|target| {
            let state = host.app_state();
            let transform =
                &state.active_sequence().unwrap().find_clip(target.clip_id).unwrap().transform;
            let time = mondrian_core::TimelineTime::ZERO;
            (
                transform.get_scale(time).to_array(),
                transform.evaluate_opacity(time),
            )
        })
    };
    let before = read(&host);
    run(&mut host, Action::FocusPanel(panel));
    let mut panels = Panels::new(4096);
    let density = 1.;
    assert!(wait(&mut host, &mut panels, density).is_empty());
    let pixels = panels.frames().next().unwrap().pixels.clone();
    let view = mounted(host.root(), panel).unwrap();
    let nodes = collect_accessibility_nodes(view);
    assert_eq!(nodes.len(), 3);
    assert!(nodes[0].name.is_some() && nodes[1].name.is_some());
    assert_ne!(nodes[0].name, nodes[1].name);
    let stale = dock::invoke(nodes[2].widget_id.0, "apply");
    let mut router = EventRouter::new(host.active_root().id());
    // The package declares scale first. The author places opacity first.
    for (node, keys) in [
        (&nodes[0], &[KeyCode::Home, KeyCode::Right][..]),
        (&nodes[1], &[KeyCode::Home][..]),
    ] {
        assert_eq!(node.role, AccessibilityRole::Slider);
        assert!(router.focus_widget(
            &mut WidgetTreeView::new(host.active_root_mut()),
            node.widget_id,
            &|_| panic!()
        ));
        for &key in keys {
            assert_eq!(
                router.route(
                    UiEvent::KeyDown { key, modifiers: Modifiers::none() },
                    &mut WidgetTreeView::new(host.active_root_mut()),
                    &|_| panic!()
                ),
                EventResult::Handled
            );
        }
    }
    assert!(wait(&mut host, &mut panels, density).is_empty());
    assert!(pixels != panels.frames().next().unwrap().pixels);
    let current = mounted(host.root(), panel).unwrap();
    let button = current.child(2).unwrap().id();
    let surface = current.id();
    assert_ne!(button, nodes[2].widget_id);
    run(&mut host, stale);
    assert!(host.root().extension_preview_action().is_none());
    let still_mounted = mounted(host.root(), panel).unwrap();
    assert_eq!(
        still_mounted.id(),
        surface,
        "rejected clicks must preserve the draft"
    );
    assert_eq!(still_mounted.child(2).unwrap().id(), button);
    run(&mut host, dock::invoke(button.0, "apply"));
    let confirm = host.root().extension_preview_action().expect("review both values");
    assert_eq!(read(&host), before);
    run(&mut host, confirm);
    assert_eq!(read(&host), [([0.5, 0.5], 0.01); 2]);
    run(&mut host, Action::Undo);
    assert_eq!(read(&host), before);
    assert!(panels.shutdown());
    ACTIVE.with(|slot| slot.take());
}

// Never wait for the browser between moves. Compare the bytes actually
// uploaded with a full upload of exactly the same sequence of received frames.
fn sample_drag(
    window: usize,
    gpu: &mut TestUiFramebuffer,
    panels: &mut Panels,
    mut step: impl FnMut(&mut Panels, f32) -> Duration,
) {
    use mondrian_ui_renderer::command::ExternalTextureKey;
    let period = Duration::from_millis(8);
    let mut costs = Vec::new();
    let mut frames = 0;
    let (mut bytes, mut uploaded) = (0u64, 0u64);
    let first = panels.frames().next().unwrap();
    let mut last = first.serial;
    let size = first.size;
    let key = ExternalTextureKey::new(first.key.clone()).unwrap();
    let draw = || {
        let mut e = DrawEncoder::new();
        e.draw_external_texture(
            key.clone(),
            Rect::new(0., 0., size[0] as f32, size[1] as f32),
            Rect::new(0., 0., 1., 1.),
            mondrian_core::Color::WHITE,
        );
        e.finish()
    };
    gpu.web_upload_bytes(panels);
    gpu.submit(draw());
    let reference = first.pixels.clone();
    let mut changed = false;
    let since = Instant::now();
    while since.elapsed() < Duration::from_secs(30) {
        let sample = Instant::now();
        let phase = since.elapsed().as_secs_f32() % 2.;
        costs.push(step(panels, 0.05 + 0.9 * (phase - 1.).abs()));
        let mut current = panels.frames();
        let frame = current.next().expect("lost range frame during drag");
        assert!(current.next().is_none());
        assert_eq!(frame.size, size);
        if last != frame.serial {
            last = frame.serial;
            if !changed {
                changed = frame.pixels != reference;
            }
            frames += 1;
            bytes += frame.pixels.len() as u64;
            uploaded += gpu.web_upload_bytes(panels) as u64;
            gpu.submit(draw());
        }
        std::thread::sleep(period.saturating_sub(sample.elapsed()));
    }
    let elapsed = since.elapsed();
    assert!(frames > 0 && changed && uploaded > 0 && uploaded < bytes);
    let partial = gpu.render(draw());
    // Recreate the texture from the complete bitmap and compare every pixel.
    assert_eq!(gpu.web_upload_bytes(&Panels::new(4096)), 0);
    assert_eq!(
        gpu.web_upload_bytes(panels),
        panels.frames().next().unwrap().pixels.len()
    );
    assert!(partial == gpu.render(draw()));
    costs.sort_unstable();
    eprintln!("range window {window} {size:?} {elapsed:?} moves={} frames={frames} bytes={bytes} uploaded={uploaded} route+poll p50={:?} p95={:?}",
         costs.len(),costs[costs.len()/2],costs[costs.len()*95/100]);
}
