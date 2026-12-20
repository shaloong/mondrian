use super::*;
use crate::app_ui::{extensions::web::Panels, rendering::TestUiFramebuffer, test_utils::*};
use mondrian_editor_state::state::PanelKind;
use mondrian_ui_core::{
    EventRequests, EventResult, Modifiers, MouseButton, PaintContext, Point, UiEvent,
};
use mondrian_ui_renderer::{command::DrawEncoder, DrawCommand};
use std::time::{Duration, Instant};

const SOURCE_WEB: &str = include_str!("../../../../../docs/extensions/examples/web-shots.json");
const FLAGS: &[&str] = &["--allow-edit", "--allow-selection", "--allow-metadata"];

#[test]
fn web_requires_an_exclusive_dock_and_reviewed_commands() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let original: Value = serde_json::from_str(SOURCE_WEB).unwrap();
    for (pointer, value) in [
        ("/windows/0/dock", json!(false)),
        ("/commands/0/preview", json!(false)),
        ("/windows/0/web/reads", json!(["scale", "scale"])),
        ("/windows/0/web/html", json!(" ")),
        ("/windows/0/web/css", json!("x".repeat(8193))),
    ] {
        let mut p = original.clone();
        *p.pointer_mut(pointer).unwrap() = value;
        assert!(install(&path, &p.to_string(), FLAGS).is_err(), "{pointer}");
    }
    let mut pkg = original;
    pkg["commands"][0]["steps"] = json!([{"set":{"scale":[1.,1.]}}]);
    assert!(install(
        &path,
        &pkg.to_string(),
        &["--allow-edit", "--allow-metadata"]
    )
    .is_err());
    install(&path, &pkg.to_string(), FLAGS).unwrap();
}

fn wait(host: &mut AppUiHost, panels: &mut Panels, density: f32) -> Vec<Action> {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let poll = host.root_mut().poll_web_panels(panels, density);
        if !poll.pending {
            return poll.actions;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn mounted(widget: &dyn Widget, panel: PanelKind) -> Option<&dyn Widget> {
    if widget.panel_kind() == Some(panel) {
        return widget.child(0);
    }
    (0..widget.child_count()).find_map(|i| mounted(widget.child(i)?, panel))
}

#[test]
#[ignore = "requires the Web panel runtime, a graphical session and a GPU adapter"]
fn browser_to_dock_texture_to_review_and_undo() {
    let _guard = theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    // Sentinel primary colors catch BGRA/RGBA swaps after actual texture sampling.
    let mut p: Value = serde_json::from_str(SOURCE_WEB).unwrap();
    let css = &mut p["windows"][0]["web"]["css"];
    *css = json!(format!(
        "{}body{{background:red;min-height:100vh}}",
        css.as_str().unwrap()
    ));
    install(&path, &p.to_string(), FLAGS).unwrap();
    activate(snapshot(&path));
    let (state, targets) = two_clips();
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        dir.path().join("prefs"),
    );
    let bounds = Rect::new(0., 0., 1280., 720.);
    let panel = PanelKind::Extension(super::super::dock::panel_id("studio.web-shots", "shots"));
    let pending = PendingUiActions::default();
    let run = |host: &mut AppUiHost, action| {
        pending.push(action);
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    };
    let read = |host: &AppUiHost| {
        targets.map(|target| {
            host.app_state()
                .active_sequence()
                .unwrap()
                .find_clip(target.clip_id)
                .unwrap()
                .transform
                .get_scale(mondrian_core::TimelineTime::ZERO)
        })
    };
    let before = read(&host);
    run(&mut host, Action::FocusPanel(panel));
    let mut panels = Panels::new(4096);
    let mut gpu = TestUiFramebuffer::new((1280, 720));
    let mut button = None;
    for density in [1., 1.5] {
        assert!(wait(&mut host, &mut panels, density).is_empty());
        let frame = panels.frames().next().expect("browser returned no frame");
        assert_eq!(
            frame.pixels.len(),
            (frame.size[0] * frame.size[1] * 4) as usize
        );
        let serial = frame.serial;
        assert_eq!(gpu.sync_web_panels(&panels), 1);
        let mut encoder = DrawEncoder::new();
        let theme = mondrian_ui_theme::current_theme();
        mounted(host.root().dock(), panel).unwrap().paint(&mut PaintContext {
            encoder: &mut encoder,
            theme: &theme,
            clip_rect: bounds,
            pixels_per_point: density,
        });
        let commands = encoder.finish();
        let rect = commands
            .iter()
            .find_map(|c| match c {
                DrawCommand::ExternalTexture { bounds, .. } => Some(*bounds),
                _ => None,
            })
            .unwrap();
        button = Some(Point::new(rect.center().x, rect.y + 28.));
        let pixels = gpu.render(commands);
        let offset = ((rect.y as usize + 4) * 1280 + rect.x as usize + 4) * 4;
        assert_eq!(&pixels[offset..offset + 4], &[255, 0, 0, 255]);
        assert!(wait(&mut host, &mut panels, density).is_empty());
        assert_eq!(panels.frames().next().unwrap().serial, serial);
    }
    let click = |host: &mut AppUiHost, panels: &mut Panels, position: Point| {
        let mut focus = DummyFocus;
        let mut shortcuts = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut requests = EventRequests::default();
        let mut ctx = event_ctx(
            &mut focus,
            &mut shortcuts,
            &mut tooltip,
            &mut requests,
            &|_| {},
        );
        for event in [
            UiEvent::MouseDown {
                position,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            UiEvent::MouseUp {
                position,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
        ] {
            assert_eq!(
                host.root_mut().dock_mut().event(&event, &mut ctx),
                EventResult::Handled
            );
        }
        let mut actions = wait(host, panels, 1.5);
        assert_eq!(actions.len(), 1);
        actions.pop().unwrap()
    };
    let position = button.unwrap();
    let halve = click(&mut host, &mut panels, position);
    run(&mut host, halve);
    assert_eq!(read(&host), before);
    let confirm = host.root().extension_preview_action().expect("host preview");
    run(&mut host, confirm);
    assert_eq!(read(&host), before.map(|v| v * 0.5));
    run(&mut host, Action::Undo);
    assert_eq!(read(&host), before);
    // Only the OS chooser is substituted. No file path crosses the Web boundary.
    assert!(wait(&mut host, &mut panels, 1.5).is_empty());
    let import = click(
        &mut host,
        &mut panels,
        Point::new(position.x, position.y + 44.),
    );
    let input = dir.path().join("shots.json");
    std::fs::write(&input, metadata::DATA).unwrap();
    let picker = metadata::Picker("studio.web-shots#apply", Some(vec![input]));
    pending.push(import);
    host.drain_pending_actions(&pending, bounds, &picker);
    assert!(host.root().has_extension_job());
    let deadline = Instant::now() + Duration::from_secs(10);
    while host.root().has_extension_job() {
        assert!(Instant::now() < deadline);
        let _ = host.poll_background_tasks(bounds);
        std::thread::sleep(Duration::from_millis(5));
    }
    let confirm = host.root().extension_preview_action().expect("file preview");
    assert_eq!(read(&host), before);
    run(&mut host, confirm);
    let data: Value = serde_json::from_str(metadata::DATA).unwrap();
    for (i, scale) in read(&host).iter().enumerate() {
        let expected = &data["rows"][i][0]["scale"];
        assert_eq!(json!([scale.x, scale.y]), *expected);
    }
    run(&mut host, Action::Undo);
    assert_eq!(read(&host), before);
    run(&mut host, Action::TogglePanel(panel));
    assert!(wait(&mut host, &mut panels, 1.).is_empty());
    assert!(panels.is_empty());
    assert_eq!(gpu.sync_web_panels(&panels), 0);
    // Start another browser after unmount and shut the window down with
    // a render in flight. Both supervisors must finish before process exit.
    run(&mut host, Action::FocusPanel(panel));
    assert!(host.root_mut().poll_web_panels(&mut panels, 1.).pending);
    assert!(panels.shutdown());
    ACTIVE.with(|slot| slot.take());
}
