use super::*;
use crate::app_ui::{extensions::web::Panels, rendering::TestUiFramebuffer, test_utils::*};
use mondrian_editor_state::state::PanelKind;
use mondrian_ui_core::{
    tree::{WidgetTree, WidgetTreeView},
    widget::{collect_accessibility_nodes, AccessibilityRole},
    EventResult, KeyCode, Modifiers, MouseButton, PaintContext, Point, UiEvent,
};
use mondrian_ui_events::EventRouter;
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
        ("/windows/0/web/reads", json!(["duration", "duration"])),
        (
            "/windows/0/web/reads",
            json!(["timeline_start", "project_path"]),
        ),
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

#[test]
fn web_script_requires_its_own_compute_grant_and_bounded_source() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    // A stand-alone dashboard needs no fabricated command or edit grant.
    let dashboard = json!({"api":1,"id":"studio.dashboard","revision":1,
        "windows":[{"id":"main","title":"Dashboard","dock":true,"menus":["window"],
            "web":{"html":"<main></main>","script":"document.body.textContent = 'Ready';"}}]});
    install(&path, &dashboard.to_string(), &["--allow-compute"]).unwrap();
    let snap = snapshot(&path);
    let p = &snap.inventory.find("studio.dashboard").unwrap().package;
    assert!(snap.window_available(p, &p.windows[0]));
    let mut pkg: Value = serde_json::from_str(SOURCE_WEB).unwrap();
    for script in [
        String::new(),
        " ".repeat(8),
        "\0fetch(1)".to_owned(),
        "x".repeat(65_537),
    ] {
        pkg["windows"][0]["web"]["script"] = json!(script);
        assert!(install(
            &path,
            &pkg.to_string(),
            &[
                "--allow-edit",
                "--allow-selection",
                "--allow-metadata",
                "--allow-compute"
            ]
        )
        .is_err());
    }
    pkg["windows"][0]["web"]["script"] = json!("document.body.dataset.ready = 'yes';");
    assert!(install(&path, &pkg.to_string(), FLAGS).is_err());
    pkg["optional_permissions"] = json!(["metadata", "compute"]);
    install(&path, &pkg.to_string(), FLAGS).unwrap();
    let snap = snapshot(&path);
    let p = &snap.inventory.find("studio.web-shots").unwrap().package;
    assert!(!snap.window_available(p, &p.windows[0]));
    assert!(snap.command_available("studio.web-shots#halve"));
    cli::manage(
        &path,
        &["grant".into(), "studio.web-shots".into(), "compute".into()],
    )
    .unwrap();
    let snap = snapshot(&path);
    let p = &snap.inventory.find("studio.web-shots").unwrap().package;
    assert!(snap.window_available(p, &p.windows[0]));

    // A signed provider implementing static protocol 2 must explicitly
    // advertise the guest script and dirty-probe extension.
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use ed25519_dalek::{Signer, SigningKey};
    let key = SigningKey::from_bytes(&[7; 32]);
    let publisher = STANDARD.encode(key.verifying_key().to_bytes());
    let provider = |revision, service, web_script| {
        let manifest = json!({"id":"studio.provider","api":1,"revision":revision,
            "runtime_provider":{"service":service,"protocols":[2],"web_script":web_script,
                "workers":[{"os":std::env::consts::OS,"arch":std::env::consts::ARCH,"blake3":"0".repeat(64)}]}}).to_string();
        json!({"publisher":publisher,"manifest":manifest,
            "ed25519":STANDARD.encode(key.sign(&[b"mondrian.extension.v1\0".as_slice(),manifest.as_bytes()].concat()).to_bytes())}).to_string()
    };
    let approval = format!("--publisher={publisher}");
    let grants = ["--allow-provide-runtime", approval.as_str()];
    assert!(install(&path, &provider(1, "batch-transform", true), &grants).is_err());
    install(&path, &provider(1, "web-ui", false), &grants).unwrap();
    pkg["windows"][0]["provider"] = web_pin();
    pkg["revision"] = json!(3);
    install(
        &path,
        &pkg.to_string(),
        &[
            "--allow-edit",
            "--allow-selection",
            "--allow-metadata",
            "--allow-compute",
        ],
    )
    .unwrap();
    let snap = snapshot(&path);
    let p = &snap.inventory.find("studio.web-shots").unwrap().package;
    assert_eq!(
        snap.window_providers(p)["shots"].launch,
        provider::Blocker::UnsupportedFeature
    );
    assert!(!snap.window_available(p, &p.windows[0]));
    install(&path, &provider(2, "web-ui", true), &grants).unwrap();
    let snap = snapshot(&path);
    let p = &snap.inventory.find("studio.web-shots").unwrap().package;
    assert!(snap.window_available(p, &p.windows[0]));
}

#[test]
fn web_styles_cannot_request_resources_even_before_browser_launch() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let mut pkg: Value = serde_json::from_str(SOURCE_WEB).unwrap();
    for style in [
        "@import 'theme.css';",
        "body{background:uRL(cover.png)}",
        r"body{background:u\72l(cover.png)}",
        "div{cursor:url(file:///pointer),auto}",
        "button{background:image-set('icon.png' 1x)}",
        "body{--image:src(local);background:var(--image)}",
        "body{color:rgb(1 2 3);background:var(--x,url(bg))}",
        "body{background:/*x*/url(bg)}",
        "body{background:future-resource(bg)}",
    ] {
        pkg["windows"][0]["web"]["css"] = json!(style);
        assert!(install(&path, &pkg.to_string(), FLAGS).is_err(), "{style}");
        assert!(!path.exists());
    }
    pkg["windows"][0]["web"]["css"] = json!(
        "main:not(.hidden){display:grid;grid-template-columns:repeat(2,minmax(0,1fr));color:var(--foreground);background:linear-gradient(red,RGB(0 0 255 / 50%))}"
    );
    install(&path, &pkg.to_string(), FLAGS).unwrap();
    let approved = std::fs::read(&path).unwrap();
    pkg["revision"] = json!(pkg["revision"].as_u64().unwrap() + 1);
    pkg["windows"][0]["web"]["css"] = json!("body{background:url(cover.png)}");
    assert!(install(&path, &pkg.to_string(), FLAGS).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), approved);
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
#[ignore = "requires a graphical session and at least 3 GiB of available memory"]
fn web_dynamic_renderer_resource_pressure_is_bounded_and_recoverable() {
    let _guard = theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    // The fixture touches every 4 KiB page, keeps the allocations live, and
    // never attempts to allocate more than 1120 MiB. It runs only on demand.
    let source = json!({"api":1,"id":"studio.web-pressure","revision":1,
        "windows":[{"id":"pressure","title":"Pressure","dock":true,"menus":["window"],
            "web":{"html":"<main></main>","script":r##"
                const root = document.documentElement;
                root.style.background = "#202020";
                let retained = [];
                let mode = 0;
                function exercise(count, finished) {
                  if (mode !== count) {
                    retained = [];
                    mode = count;
                  }
                  try {
                    const block = new Uint8Array(16 * 1024 * 1024);
                    for (let i = 0; i < block.length; i += 4096) block[i] = 1;
                    retained.push(block);
                  } catch (_) {
                    retained = [];
                    mode = 0;
                    root.style.background = "#a0a0a0";
                    return;
                  }
                  if (retained.length === count) {
                    retained = [];
                    mode = 0;
                    root.style.background = finished;
                  } else {
                    const n = retained.length;
                    root.style.background = `rgb(${n},${n},${n})`;
                  }
                }
                for (const [label, count, color] of [["Baseline",8,"#606060"],["Pressure",70,"#e0e0e0"]]) {
                  const button = document.createElement("button");
                  button.textContent = label;
                  button.style.cssText = "display:block;width:80%;height:32px;margin:16px";
                  button.onclick = () => exercise(count,color);
                  document.body.append(button);
                }
            "##}}]});
    install(&path, &source.to_string(), &["--allow-compute"]).unwrap();
    activate(snapshot(&path));
    let (state, _) = two_clips();
    let prefs = AppUiPreferences {
        locale_preference: AppUiLocalePreference::EnUs,
        ..Default::default()
    };
    let mut host = AppUiHost::new_with_preferences_path(state, prefs, dir.path().join("prefs"));
    let panel = PanelKind::Extension(super::super::dock::panel_id(
        "studio.web-pressure",
        "pressure",
    ));
    let pending = PendingUiActions::default();
    pending.push(Action::FocusPanel(panel));
    host.drain_pending_actions(
        &pending,
        Rect::new(0., 0., 1280., 720.),
        &NoopPlatformService,
    );
    let mut panels = Panels::new(4096);
    assert!(wait(&mut host, &mut panels, 1.).is_empty());
    // Pace allocation from the host, rather than from a background page
    // timer whose frequency differs among graphical engines.
    let pulse = |host: &mut AppUiHost, panels: &mut Panels, control, expected: u8| {
        assert!(host.root_mut().poll_web_panels(panels, 1.).actions.is_empty());
        if panels.frames().next().is_none() {
            return Some("renderer retired");
        }
        assert!(activate_control(host, panel, control).is_empty());
        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            assert!(host.root_mut().poll_web_panels(panels, 1.).actions.is_empty());
            let Some(frame) = panels.frames().next() else {
                return Some("renderer retired");
            };
            if frame.pixels[..4] == [160, 160, 160, 255] {
                return Some("allocation rejected");
            }
            if frame.pixels[..4] == [expected, expected, expected, 255] {
                return None;
            }
            assert!(
                Instant::now() < deadline,
                "allocation step {expected} did not settle"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    for i in 1..=8 {
        assert!(
            pulse(&mut host, &mut panels, 0, if i == 8 { 96 } else { i }).is_none(),
            "128 MiB positive control failed"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    let original = panels.frames().next().unwrap().serial;
    let started = Instant::now();
    let mut outcome = "fixture reached 1120 MiB";
    for i in 1..=70 {
        if let Some(result) = pulse(&mut host, &mut panels, 1, if i == 70 { 224 } else { i }) {
            outcome = result;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    eprintln!(
        "web-resource-pressure {outcome} elapsed={:?}",
        started.elapsed()
    );
    // macOS WebContent is system-managed. Do not advertise a per-WebView
    // ceiling on that engine merely because the controlled run was healthy.
    if cfg!(any(windows, target_os = "linux")) {
        assert_ne!(
            outcome, "fixture reached 1120 MiB",
            "configured renderer budget did not intervene"
        );
    }
    if panels.frames().next().is_none() {
        assert!(activate_first(&mut host, panel).is_empty());
        assert!(wait(&mut host, &mut panels, 1.).is_empty());
        assert_ne!(panels.frames().next().unwrap().serial, original);
    }
    assert!(panels.shutdown());
    ACTIVE.with(|slot| slot.take());
}

#[test]
#[ignore = "requires the Web panel runtime and a graphical session"]
fn browser_to_dock_guest_semantic_controls_keyboard_and_ime() {
    let _guard = theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let mut package: Value = serde_json::from_str(include_str!(
        "../../../../../docs/extensions/examples/web-dashboard.json"
    ))
    .unwrap();
    let script = package["windows"][0]["web"]["script"].as_str().unwrap().to_owned()
        + r##"
      document.documentElement.style.background = "red";
      text.maxLength = 4;
      text.addEventListener("input", () => document.documentElement.style.background = text.value === "镜头🙂" ? "lime" : "red");
      notes.addEventListener("input", () => document.documentElement.style.background = notes.value === "A\nC" ? "#808080" : "red");
      flag.addEventListener("change", () => document.documentElement.style.background = flag.checked ? "#a0a0a0" : "red");
      apply.addEventListener("click", () => document.documentElement.style.background =
        text.value === "镜头🙂" && notes.value === "A\nC" && flag.checked ? "#404040" : "red");
      const choice = document.createElement("select");
      choice.setAttribute("aria-label", "Review mode");
      choice.style.cssText = "position:fixed;left:12px;top:94px;width:45%;height:32px";
      summary.style.top = "134px";
      const draft = new Option("Draft", "same", true, true);
      const locked = new Option("Locked", "same");
      locked.disabled = true;
      const review = new Option("Review", "same");
      choice.append(draft, locked, review);
      document.body.append(choice);
      choice.addEventListener("change", () => {
        const selected = choice.options[choice.selectedIndex];
        summary.textContent = selected.label;
        document.documentElement.style.background = selected === review ? "#a04020" : "#2080a0";
        if (selected === review) {
          choice.insertBefore(review, draft);
          selected.selected = true;
        }
      });
    "##;
    package["windows"][0]["web"]["script"] = json!(script);
    install(&path, &package.to_string(), &["--allow-compute"]).unwrap();
    activate(snapshot(&path));
    let (state, _) = two_clips();
    let prefs = AppUiPreferences {
        locale_preference: AppUiLocalePreference::EnUs,
        ..Default::default()
    };
    let mut host = AppUiHost::new_with_preferences_path(state, prefs, dir.path().join("prefs"));
    let panel = PanelKind::Extension(super::super::dock::panel_id(
        "studio.web-dashboard",
        "dashboard",
    ));
    let pending = PendingUiActions::default();
    pending.push(Action::FocusPanel(panel));
    host.drain_pending_actions(
        &pending,
        Rect::new(0., 0., 1280., 720.),
        &NoopPlatformService,
    );
    let mut panels = Panels::new(4096);
    assert!(wait(&mut host, &mut panels, 1.).is_empty());
    let view = mounted(host.root().dock(), panel).unwrap();
    let nodes = collect_accessibility_nodes(view);
    let output = nodes.iter().find(|c| c.role == AccessibilityRole::Label).unwrap();
    assert_eq!(
        output.name.as_deref(),
        Some("Enter a label and notes, then apply to this panel.")
    );
    assert!(!output.state.focusable);
    let output_id = output.widget_id;
    let all_ids: Vec<_> = nodes.iter().map(|c| c.widget_id).collect();
    let controls: Vec<_> = nodes.iter().filter(|c| c.state.focusable).collect();
    assert_eq!(
        controls.iter().map(|c| c.role).collect::<Vec<_>>(),
        [
            AccessibilityRole::TextInput,
            AccessibilityRole::MultilineTextInput,
            AccessibilityRole::Checkbox,
            AccessibilityRole::Button,
            AccessibilityRole::Menu
        ]
    );
    for (control, name) in controls.iter().zip([
        "Shot label",
        "Review notes",
        "Ready",
        "Show note",
        "Review mode: Draft",
    ]) {
        assert_eq!(control.name.as_deref(), Some(name));
        assert!(control.state.focusable);
    }
    let ids: Vec<_> = controls.iter().map(|c| c.widget_id).collect();
    let mut router = EventRouter::new(host.active_root().id());
    let dispatch = |_| panic!("guest control emitted an app action");
    assert!(router.focus_widget(
        &mut WidgetTreeView::new(host.active_root_mut()),
        ids[0],
        &dispatch
    ));
    let route = |router: &mut EventRouter, host: &mut AppUiHost, event| {
        assert_eq!(
            router.route(
                event,
                &mut WidgetTreeView::new(host.active_root_mut()),
                &dispatch
            ),
            EventResult::Handled
        );
    };
    let key = |key| UiEvent::KeyDown { key, modifiers: Modifiers::none() };
    let wait_color = |host: &mut AppUiHost, panels: &mut Panels, rgba: [u8; 4]| {
        // Transport stores the engine's native order; the renderer selects
        // the matching sRGB texture format without a CPU swizzle.
        let expected = if cfg!(target_os = "linux") {
            rgba
        } else {
            [rgba[2], rgba[1], rgba[0], rgba[3]]
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            assert!(host.root_mut().poll_web_panels(panels, 1.).actions.is_empty());
            let frame = panels.frames().next().expect("guest panel disappeared");
            if frame.pixels[..4] == expected {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "guest input was not reflected in the renderer: expected {expected:?}, observed {:?}",
                &frame.pixels[..4]
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let serial = panels.frames().next().unwrap().serial;
    route(
        &mut router,
        &mut host,
        UiEvent::ImePreedit("candidate".into()),
    );
    let ime = router.take_ime_request().unwrap();
    assert!(ime.enabled && ime.cursor_area.is_some());
    let until = Instant::now() + Duration::from_millis(250);
    while Instant::now() < until {
        assert!(host.root_mut().poll_web_panels(&mut panels, 1.).actions.is_empty());
        assert_eq!(panels.frames().next().unwrap().serial, serial);
        std::thread::sleep(Duration::from_millis(10));
    }
    route(&mut router, &mut host, UiEvent::ImeCancel);
    route(
        &mut router,
        &mut host,
        UiEvent::ImePreedit("jingtou".into()),
    );
    route(&mut router, &mut host, UiEvent::ImeCommit("镜头🙂".into()));
    wait_color(&mut host, &mut panels, [0, 255, 0, 255]);
    assert_eq!(router.focused(), Some(ids[0]));
    let settled = panels.frames().next().unwrap().serial;
    route(&mut router, &mut host, UiEvent::TextInput("x".into()));
    assert!(wait(&mut host, &mut panels, 1.).is_empty());
    let text = mounted(host.root().dock(), panel)
        .unwrap()
        .child(0)
        .unwrap()
        .as_any()
        .unwrap()
        .downcast_ref::<mondrian_ui_widgets::TextInput>()
        .unwrap();
    assert_eq!(text.text(), "镜头🙂");
    assert_eq!(panels.frames().next().unwrap().serial, settled);
    assert_eq!(router.focused(), Some(ids[0]));
    route(&mut router, &mut host, key(KeyCode::Tab));
    assert_eq!(router.focused(), Some(ids[1]));
    route(&mut router, &mut host, UiEvent::TextInput("A".into()));
    route(&mut router, &mut host, key(KeyCode::Enter));
    route(&mut router, &mut host, UiEvent::TextInput("B".into()));
    route(
        &mut router,
        &mut host,
        UiEvent::SetTextSelection { anchor: 2, focus: 3 },
    );
    route(&mut router, &mut host, UiEvent::TextInput("C".into()));
    wait_color(&mut host, &mut panels, [128, 128, 128, 255]);
    assert_eq!(router.focused(), Some(ids[1]));
    route(&mut router, &mut host, key(KeyCode::Tab));
    assert_eq!(router.focused(), Some(ids[2]));
    route(&mut router, &mut host, key(KeyCode::Space));
    wait_color(&mut host, &mut panels, [160, 160, 160, 255]);
    route(&mut router, &mut host, key(KeyCode::Tab));
    assert_eq!(router.focused(), Some(ids[3]));
    route(&mut router, &mut host, key(KeyCode::Enter));
    wait_color(&mut host, &mut panels, [64, 64, 64, 255]);
    assert_eq!(router.focused(), Some(ids[3]));
    let nodes = collect_accessibility_nodes(mounted(host.root().dock(), panel).unwrap());
    assert_eq!(
        nodes.iter().map(|c| c.widget_id).collect::<Vec<_>>(),
        all_ids
    );
    let output = nodes.iter().find(|c| c.widget_id == output_id).unwrap();
    assert_eq!(output.name.as_deref(), Some("镜头🙂\nReady\nA\nC"));
    assert!(!output.state.focusable);

    // The browser's values are deliberately identical. Native selection
    // must operate on stable option identities, skip the disabled row and
    // follow the DOM's new order after the change event.
    route(&mut router, &mut host, key(KeyCode::Tab));
    assert_eq!(router.focused(), Some(ids[4]));
    route(&mut router, &mut host, key(KeyCode::Enter));
    assert_eq!(router.captured(), Some(ids[4]));
    route(&mut router, &mut host, key(KeyCode::Down));
    route(&mut router, &mut host, key(KeyCode::Enter));
    wait_color(&mut host, &mut panels, [160, 64, 32, 255]);
    assert_eq!(router.captured(), None);
    let nodes = collect_accessibility_nodes(mounted(host.root().dock(), panel).unwrap());
    assert_eq!(
        nodes.iter().find(|c| c.widget_id == output_id).unwrap().name.as_deref(),
        Some("Review")
    );
    assert_eq!(
        nodes.iter().find(|c| c.widget_id == ids[4]).unwrap().name.as_deref(),
        Some("Review mode: Review")
    );

    let trigger = {
        let tree = WidgetTreeView::new(host.active_root_mut());
        tree.get(ids[4]).unwrap().accessibility_bounds().unwrap().center()
    };
    let mouse = |position, down| {
        if down {
            UiEvent::MouseDown {
                position,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            }
        } else {
            UiEvent::MouseUp {
                position,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            }
        }
    };
    route(&mut router, &mut host, mouse(trigger, true));
    route(&mut router, &mut host, mouse(trigger, false));
    let draft = {
        let tree = WidgetTreeView::new(host.active_root_mut());
        let menu = tree.get(ids[4]).unwrap();
        let rows = menu.accessibility_virtual_children();
        assert_eq!(rows[0].name, "Review");
        assert!(rows.iter().any(|row| row.name == "Locked" && !row.enabled));
        rows.iter().find(|row| row.name == "Draft").unwrap().bounds.center()
    };
    route(&mut router, &mut host, mouse(draft, true));
    route(&mut router, &mut host, mouse(draft, false));
    wait_color(&mut host, &mut panels, [32, 128, 160, 255]);
    let nodes = collect_accessibility_nodes(mounted(host.root().dock(), panel).unwrap());
    assert_eq!(
        nodes.iter().find(|c| c.widget_id == output_id).unwrap().name.as_deref(),
        Some("Draft")
    );
    assert_eq!(
        nodes.iter().find(|c| c.widget_id == ids[4]).unwrap().name.as_deref(),
        Some("Review mode: Draft")
    );
    assert_eq!(router.captured(), None);
    ACTIVE.with(|slot| slot.take());
}

#[test]
#[ignore = "requires the Web panel runtime and a graphical session"]
fn browser_to_dock_dynamic_guest_paints_and_cannot_invoke_native_actions() {
    let _guard = theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let mut p: Value = serde_json::from_str(SOURCE_WEB).unwrap();
    p["optional_permissions"] = json!(["metadata", "compute"]);
    p["windows"][0]["web"]["script"] = json!(
        r#"
      // This symbol must never replace the isolated host bridge.
      window.activate = () => "halve";
      document.documentElement.style.background = "red";
      const guest = document.createElement("button");
      guest.textContent = "Change";
      guest.style.cssText = "position:fixed;left:0;bottom:0;width:50%;height:32px;background:blue";
      guest.onclick = () => {
        // An actual guest action changes the viewport asynchronously; the
        // idle heartbeat must fetch it without a new project projection.
        setTimeout(() => document.documentElement.style.background = "lime", 100);
      };
      document.body.append(guest);
      const block = document.createElement("button");
      block.textContent = "Block";
      block.style.cssText = "position:fixed;right:0;bottom:0;width:50%;height:32px";
      block.onclick = () => { while (true) {} };
      document.body.append(block);
    "#
    );
    install(
        &path,
        &p.to_string(),
        &[
            "--allow-edit",
            "--allow-selection",
            "--allow-metadata",
            "--allow-compute",
        ],
    )
    .unwrap();
    activate(snapshot(&path));
    let (state, targets) = two_clips();
    let prefs = AppUiPreferences {
        locale_preference: AppUiLocalePreference::EnUs,
        ..Default::default()
    };
    let mut host = AppUiHost::new_with_preferences_path(state, prefs, dir.path().join("prefs"));
    let bounds = Rect::new(0., 0., 1280., 720.);
    let panel = PanelKind::Extension(super::super::dock::panel_id("studio.web-shots", "shots"));
    let pending = PendingUiActions::default();
    let run = |host: &mut AppUiHost, action| {
        pending.push(action);
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    };
    let read = |host: &AppUiHost| {
        targets.map(|t| {
            host.app_state()
                .active_sequence()
                .unwrap()
                .find_clip(t.clip_id)
                .unwrap()
                .transform
                .get_scale(mondrian_core::TimelineTime::ZERO)
        })
    };
    let before = read(&host);
    run(&mut host, Action::FocusPanel(panel));
    let mut panels = Panels::new(4096);
    assert!(wait(&mut host, &mut panels, 1.).is_empty());
    let original = panels.frames().next().unwrap().serial;
    let view = mounted(host.root().dock(), panel).unwrap();
    let native_control = view.child(0).unwrap().id();
    let mut encoder = DrawEncoder::new();
    view.paint(&mut PaintContext {
        encoder: &mut encoder,
        theme: &mondrian_ui_theme::current_theme(),
        clip_rect: bounds,
        pixels_per_point: 1.,
    });
    let rect = encoder
        .finish()
        .iter()
        .find_map(|c| match c {
            DrawCommand::ExternalTexture { bounds, .. } => Some(*bounds),
            _ => None,
        })
        .unwrap();
    let click = |host: &mut AppUiHost, point: Point| {
        let mut router = EventRouter::new(host.active_root().id());
        for event in [
            UiEvent::MouseDown {
                position: point,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            UiEvent::MouseUp {
                position: point,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
        ] {
            assert_eq!(
                router.route(
                    event,
                    &mut WidgetTreeView::new(host.active_root_mut()),
                    &|_| panic!("pointer bypassed Web input")
                ),
                EventResult::Handled
            );
        }
    };
    click(
        &mut host,
        Point::new(rect.x + rect.width * 0.25, rect.y + rect.height - 12.),
    );
    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        let poll = host.root_mut().poll_web_panels(&mut panels, 1.);
        assert!(
            poll.actions.is_empty(),
            "guest control invoked a native command"
        );
        let frame = panels.frames().next().expect("dynamic panel disappeared");
        if frame.serial != original && frame.pixels[..4] == [0, 255, 0, 255] {
            break;
        }
        assert!(Instant::now() < deadline, "guest repaint timed out");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(read(&host), before);
    assert_eq!(
        mounted(host.root().dock(), panel).unwrap().child(0).unwrap().id(),
        native_control
    );
    // A quiet guest is probed without reallocating or republishing its last frame.
    let settled = panels.frames().next().unwrap().serial;
    let until = Instant::now() + Duration::from_millis(500);
    while Instant::now() < until {
        assert!(host.root_mut().poll_web_panels(&mut panels, 1.).actions.is_empty());
        assert_eq!(panels.frames().next().unwrap().serial, settled);
        std::thread::sleep(Duration::from_millis(10));
    }
    let position = mounted(host.root().dock(), panel)
        .unwrap()
        .child(0)
        .unwrap()
        .accessibility_bounds()
        .unwrap()
        .center();
    click(&mut host, position);
    let deadline = Instant::now() + Duration::from_secs(6);
    let action = loop {
        let mut poll = host.root_mut().poll_web_panels(&mut panels, 1.);
        if let Some(action) = poll.actions.pop() {
            assert!(poll.actions.is_empty());
            break action;
        }
        assert!(Instant::now() < deadline, "native command timed out");
        std::thread::sleep(Duration::from_millis(10));
    };
    run(&mut host, action);
    assert_eq!(read(&host), before);
    let confirm = host.root().extension_preview_action().unwrap();
    run(&mut host, confirm);
    assert_eq!(read(&host), before.map(|v| v * 0.5));
    run(&mut host, Action::Undo);
    assert_eq!(read(&host), before);
    assert!(wait(&mut host, &mut panels, 1.).is_empty());
    let serial = panels.frames().next().unwrap().serial;
    click(
        &mut host,
        Point::new(rect.x + rect.width * 0.75, rect.y + rect.height - 12.),
    );
    let deadline = Instant::now() + Duration::from_secs(7);
    while panels.frames().next().is_some() {
        assert!(
            Instant::now() < deadline,
            "nonresponsive guest was not retired"
        );
        let poll = host.root_mut().poll_web_panels(&mut panels, 1.);
        assert!(poll.actions.is_empty());
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(read(&host), before);
    assert!(current().unwrap().command_available("studio.web-shots#halve"));
    // Retrying opens a new instance, never replays the blocked guest event.
    assert!(activate_first(&mut host, panel).is_empty());
    assert!(wait(&mut host, &mut panels, 1.).is_empty());
    assert_ne!(panels.frames().next().unwrap().serial, serial);
    cli::manage(
        &path,
        &["revoke".into(), "studio.web-shots".into(), "compute".into()],
    )
    .unwrap();
    activate(snapshot(&path));
    assert!(wait(&mut host, &mut panels, 1.).is_empty());
    assert_eq!(panels.frames().count(), 0);
    assert!(current().unwrap().command_available("studio.web-shots#halve"));
    ACTIVE.with(|slot| slot.take());
}

#[test]
#[ignore = "requires the Web panel runtime, a graphical session and a GPU adapter"]
fn browser_to_dock_texture_to_review_and_undo() {
    let _guard = theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    // Sentinel primary colors catch BGRA/RGBA swaps after actual texture sampling.
    let mut p: Value = serde_json::from_str(SOURCE_WEB).unwrap();
    // A missing optional runtime must not prevent a sibling from rendering.
    let mut external = p["windows"][0].clone();
    external["id"] = json!("external");
    external["provider"] = web_pin();
    p["windows"].as_array_mut().unwrap().push(external);
    // Hidden controls must not introduce invisible Tab stops.
    let html = &mut p["windows"][0]["web"]["html"];
    *html = json!(format!(
        "<button class='hidden' data-command='apply'></button>{}",
        html.as_str().unwrap()
    ));
    let css = &mut p["windows"][0]["web"]["css"];
    *css = json!(format!(
        "{}body{{background:rgb(255,0,0);color:var(--foreground);min-height:100vh}}.hidden{{display:none}}",
        css.as_str().unwrap()
    ));
    install(&path, &p.to_string(), FLAGS).unwrap();
    activate(snapshot(&path));
    let (state, targets) = two_clips();
    let prefs = AppUiPreferences {
        locale_preference: AppUiLocalePreference::ZhCn,
        ..Default::default()
    };
    let mut host = AppUiHost::new_with_preferences_path(state, prefs, dir.path().join("prefs"));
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
        let view = mounted(host.root().dock(), panel).unwrap();
        let nodes = collect_accessibility_nodes(view);
        assert_eq!(nodes.len(), 2);
        for (i, node) in nodes.iter().enumerate() {
            assert_eq!(node.role, AccessibilityRole::Button);
            assert!(node.state.focusable && !node.state.disabled);
            assert_eq!(
                node.name.as_deref(),
                p["translations"][0]["labels"][i + 1]["text"].as_str()
            );
            let area = view.child(i).unwrap().accessibility_bounds().unwrap();
            assert!(rect.contains(area.center()));
            // The example uses a 10px inset, two 36px buttons and an 8px gap.
            assert!(
                (area.center().y - rect.y - (28. + 44. * i as f32)).abs() < 2.,
                "{area:?} {rect:?}"
            );
        }
        button = Some(view.child(0).unwrap().accessibility_bounds().unwrap().center());
        let pixels = gpu.render(commands);
        let offset = ((rect.y as usize + 4) * 1280 + rect.x as usize + 4) * 4;
        assert_eq!(&pixels[offset..offset + 4], &[255, 0, 0, 255]);
        assert!(wait(&mut host, &mut panels, density).is_empty());
        assert_eq!(panels.frames().next().unwrap().serial, serial);
    }
    let click = |host: &mut AppUiHost, panels: &mut Panels, position: Point| {
        let mut router = EventRouter::new(host.active_root().id());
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
                router.route(
                    event,
                    &mut WidgetTreeView::new(host.active_root_mut()),
                    &|_| panic!("pointer bypassed browser hit test")
                ),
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
    // Keyboard focus and activation use the workbench router. Check
    // both traversal directions and both ordinary activation keys after remount.
    for key in [KeyCode::Enter, KeyCode::Space] {
        assert!(wait(&mut host, &mut panels, 1.5).is_empty());
        let view = mounted(host.root().dock(), panel).unwrap();
        let first = view.child(0).unwrap().id();
        let second = view.child(1).unwrap().id();
        let mut router = EventRouter::new(host.active_root().id());
        let dispatch = |action| pending.push(action);
        assert!(router.focus_widget(
            &mut WidgetTreeView::new(host.active_root_mut()),
            first,
            &dispatch
        ));
        for (modifiers, expected) in [(Modifiers::none(), second), (Modifiers::shift(), first)] {
            assert_eq!(
                router.route(
                    UiEvent::KeyDown { key: KeyCode::Tab, modifiers },
                    &mut WidgetTreeView::new(host.active_root_mut()),
                    &dispatch
                ),
                EventResult::Handled
            );
            assert_eq!(router.focused(), Some(expected));
            let view = mounted(host.root().dock(), panel).unwrap();
            let nodes = collect_accessibility_nodes(view);
            assert_eq!(
                nodes
                    .iter()
                    .filter(|n| n.state.focused)
                    .map(|n| n.widget_id)
                    .collect::<Vec<_>>(),
                [expected]
            );
            let mut encoder = DrawEncoder::new();
            let theme = mondrian_ui_theme::current_theme();
            view.paint(&mut PaintContext {
                encoder: &mut encoder,
                theme: &theme,
                clip_rect: bounds,
                pixels_per_point: 1.5,
            });
            assert!(encoder.finish().iter().any(|c| matches!(c, DrawCommand::Rect { .. })));
        }
        assert_eq!(
            router.route(
                UiEvent::KeyDown { key, modifiers: Modifiers::none() },
                &mut WidgetTreeView::new(host.active_root_mut()),
                &dispatch
            ),
            EventResult::Handled
        );
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
        let confirm = host.root().extension_preview_action().expect("keyboard review");
        assert_eq!(read(&host), before);
        run(&mut host, confirm);
        assert_eq!(read(&host), before.map(|v| v * 0.5));
        run(&mut host, Action::Undo);
        assert_eq!(read(&host), before);
    }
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

fn activate_first(host: &mut AppUiHost, panel: PanelKind) -> Vec<Action> {
    activate_control(host, panel, 0)
}

fn activate_control(host: &mut AppUiHost, panel: PanelKind, index: usize) -> Vec<Action> {
    let first = mounted(host.root(), panel).unwrap().child(index).unwrap().id();
    let mut router = EventRouter::new(host.active_root().id());
    let actions = std::cell::RefCell::new(Vec::new());
    let dispatch = |action| actions.borrow_mut().push(action);
    let mut tree = WidgetTreeView::new(host.active_root_mut());
    assert!(router.focus_widget(&mut tree, first, &dispatch));
    assert_eq!(
        router.route(
            UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
            &mut tree,
            &dispatch
        ),
        EventResult::Handled
    );
    actions.into_inner()
}

// Terminate the actual owned child through the same supervisor interrupt used
// on a deadline. Never kill a process selected by executable name or stale PID.
#[test]
#[ignore = "requires the editor, Web panel runtime and a graphical session"]
fn browser_to_dock_recovery_retires_queued_actions_and_revoked_requests() {
    let _guard = theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mondrian/workbench-extensions.json");
    std::fs::create_dir(path.parent().unwrap()).unwrap();
    install(&path, SOURCE_WEB, FLAGS).unwrap();
    activate(read_inventory(&path).unwrap().0);
    let (wake, receiver) = std::sync::mpsc::channel();
    let monitor = Monitor::open(path.clone(), move || wake.send(()).is_ok()).unwrap();
    let (state, _) = two_clips();
    let prefs = AppUiPreferences {
        locale_preference: AppUiLocalePreference::EnUs,
        ..Default::default()
    };
    let mut host = AppUiHost::new_with_preferences_path(state, prefs, dir.path().join("prefs"));
    let id = super::super::dock::panel_id("studio.web-shots", "shots");
    let panel = PanelKind::Extension(id);
    let pending = PendingUiActions::default();
    pending.push(Action::FocusPanel(panel));
    host.drain_pending_actions(
        &pending,
        Rect::new(0., 0., 1280., 720.),
        &NoopPlatformService,
    );
    let mut panels = Panels::new(4096);
    assert!(wait(&mut host, &mut panels, 1.).is_empty());
    let loc = Localizer::new(AppUiLocale::EnUs).unwrap();
    let mut views = DockViews::project(&host.app_state(), &loc);
    let resolve = |views: &mut DockViews, host: &AppUiHost, action: &Action| {
        views.resolve(
            [host.root() as &dyn Widget],
            action,
            &host.app_state(),
            AppUiLocale::EnUs,
            None,
        )
    };

    let original = panels.frames().next().unwrap().serial;
    let root_id = mounted(host.root().dock(), panel).unwrap().id();
    let mut queued = activate_first(&mut host, panel);
    assert_eq!(queued.len(), 1);
    let old = queued.pop().unwrap();
    let review = resolve(&mut views.clone(), &host, &old).expect("live Web command");
    assert!(
        matches!(review, Some(Request::Preview(_))),
        "Web edits must be reviewed before any write"
    );
    panels.interrupt_browser(id);
    let deadline = Instant::now() + Duration::from_secs(6);
    while panels.frames().next().is_some() {
        assert!(Instant::now() < deadline);
        assert!(host.root_mut().poll_web_panels(&mut panels, 1.).actions.is_empty());
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(resolve(&mut views, &host, &old).is_err());
    let failed = mounted(host.root().dock(), panel).unwrap();
    assert_eq!(failed.id(), root_id);
    assert_eq!(failed.child_count(), 1);
    assert_eq!(
        failed.child(0).unwrap().accessibility().unwrap().name.as_deref(),
        Some(loc.text("extension-web-retry").as_str())
    );
    for _ in 0..3 {
        let poll = host.root_mut().poll_web_panels(&mut panels, 1.);
        assert!(!poll.pending && poll.actions.is_empty());
    }
    // Retry is a host-local activation. It cannot replay the queued command.
    assert!(activate_first(&mut host, panel).is_empty());
    assert!(wait(&mut host, &mut panels, 1.).is_empty());
    assert_ne!(panels.frames().next().unwrap().serial, original);
    assert_eq!(mounted(host.root().dock(), panel).unwrap().id(), root_id);
    assert!(resolve(&mut views, &host, &old).is_err());
    let fresh = activate_first(&mut host, panel).pop().unwrap();
    let first = mounted(host.root().dock(), panel).unwrap().child(0).unwrap();
    let wrong = super::super::dock::invoke(first.id().0, "apply");
    assert!(resolve(&mut views, &host, &wrong).is_err());
    let review = resolve(&mut views.clone(), &host, &fresh).expect("live Web command");
    assert!(
        matches!(review, Some(Request::Preview(_))),
        "Web edits must be reviewed before any write"
    );

    let position = first.accessibility_bounds().unwrap().center();
    let mut router = EventRouter::new(host.active_root().id());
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
            router.route(
                event,
                &mut WidgetTreeView::new(host.active_root_mut()),
                &|_| panic!("unexpected command")
            ),
            EventResult::Handled
        );
    }
    let poll = host.root_mut().poll_web_panels(&mut panels, 1.);
    assert!(poll.pending && poll.actions.is_empty());
    let editor = crate::app::extension_worker_path()
        .unwrap()
        .with_file_name(format!("mondrian{}", std::env::consts::EXE_SUFFIX));
    let result = std::process::Command::new(editor)
        .env("APPDATA", dir.path())
        .env("HOME", dir.path())
        .args(["--extension", "revoke", "studio.web-shots", "edit"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    // The disk publication is authoritative even before the monitor wakes.
    assert!(resolve(&mut views, &host, &fresh).is_err());
    let published = Instant::now();
    receiver.recv_timeout(Duration::from_secs(12)).unwrap();
    let notified = Instant::now();
    assert!(host.refresh_extensions(&monitor, &mut panels, Rect::new(0., 0., 1280., 720.)));
    let retired = Instant::now();
    println!(
        "Post-CLI inventory wait {:?}, host refresh {:?}",
        notified - published,
        retired - notified
    );
    assert!(panels.is_empty());
    assert!(wait(&mut host, &mut panels, 1.).is_empty());
    assert!(panels.is_empty());
    assert!(resolve(&mut views, &host, &fresh).is_err());
    assert!(host.root().extension_preview_action().is_none());
    assert!(panels.shutdown());
    ACTIVE.with(|slot| slot.take());
}

#[test]
#[ignore = "requires the Web panel runtime and a graphical session"]
fn browser_to_dock_scroll_keeps_frame_focus_and_hit_testing_together() {
    let _guard = theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let mut package: Value = serde_json::from_str(SOURCE_WEB).unwrap();
    package["windows"][0]["web"]["html"] = json!("<button data-command='apply'></button><div></div><button class='last' data-command='halve'></button>");
    package["windows"][0]["web"]["css"] = json!("body{margin:0;background:black}button{display:block;width:100%;height:64px;border:0;background:white}div{height:1600px}.last{background:lime}");
    install(&path, &package.to_string(), FLAGS).unwrap();
    activate(snapshot(&path));
    let (state, _) = two_clips();
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences {
            locale_preference: AppUiLocalePreference::EnUs,
            ..Default::default()
        },
        dir.path().join("prefs"),
    );
    let panel = PanelKind::Extension(super::super::dock::panel_id("studio.web-shots", "shots"));
    let pending = PendingUiActions::default();
    let bounds = Rect::new(0., 0., 1280., 720.);
    pending.push(Action::FocusPanel(panel));
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    let mut panels = Panels::new(4096);
    let route = |host: &mut AppUiHost, event| {
        let mut router = EventRouter::new(host.active_root().id());
        router.route(
            event,
            &mut WidgetTreeView::new(host.active_root_mut()),
            &|_| panic!("pointer bypassed DOM"),
        )
    };
    let click = |host: &mut AppUiHost, position| {
        let button = MouseButton::Left;
        let modifiers = Modifiers::none();
        for event in [
            UiEvent::MouseDown { position, button, modifiers },
            UiEvent::MouseUp { position, button, modifiers },
        ] {
            assert_eq!(route(host, event), EventResult::Handled);
        }
    };
    for density in [1., 1.5] {
        assert!(wait(&mut host, &mut panels, density).is_empty());
        let view = mounted(host.root().dock(), panel).unwrap();
        assert_eq!(view.child_count(), 1);
        let old = view.child(0).unwrap().id();
        let position = view.child(0).unwrap().accessibility_bounds().unwrap().center();
        let wheel = |host: &mut AppUiHost, delta| {
            assert_eq!(
                route(
                    host,
                    UiEvent::MouseWheel { position, delta, modifiers: Modifiers::none() }
                ),
                EventResult::Handled
            );
        };
        // Invalidate an in-flight hit before the next UI poll.
        click(&mut host, position);
        assert!(host.root_mut().poll_web_panels(&mut panels, density).pending);
        wheel(&mut host, 16.);
        assert_eq!(mounted(host.root().dock(), panel).unwrap().child_count(), 0);
        assert!(wait(&mut host, &mut panels, density).is_empty());
        let view = mounted(host.root().dock(), panel).unwrap();
        let moved = view.child(0).unwrap().accessibility_bounds().unwrap();
        assert!((moved.height - 48.).abs() < 1., "{moved:?} at {density}");
        assert_ne!(view.child(0).unwrap().id(), old);
        let serial = panels.frames().next().unwrap().serial;
        wheel(&mut host, 100.);
        assert!(host.root_mut().poll_web_panels(&mut panels, density).pending);
        assert_eq!(panels.frames().next().unwrap().serial, serial);
        wheel(&mut host, 500.);
        wheel(&mut host, 3000.);
        assert!(wait(&mut host, &mut panels, density).is_empty());
        let view = mounted(host.root().dock(), panel).unwrap();
        let nodes = collect_accessibility_nodes(view);
        assert_eq!(nodes.len(), 1);
        assert_eq!(
            nodes[0].name.as_deref(),
            package["commands"][0]["title"].as_str()
        );
        let bottom = view.child(0).unwrap().accessibility_bounds().unwrap();
        assert!((bottom.height - 64.).abs() < 1., "{bottom:?}");
        let frame = panels.frames().next().unwrap();
        let pixel = frame.pixels.len() - (frame.size[0] as usize * 4 * 5) + 16;
        assert_eq!(frame.pixels[pixel..pixel + 4], [0, 255, 0, 255]);
        let serial = frame.serial;
        let _ = route(
            &mut host,
            UiEvent::MouseWheel {
                position,
                delta: 100.,
                modifiers: Modifiers::none(),
            },
        );
        assert!(wait(&mut host, &mut panels, density).is_empty());
        assert_eq!(panels.frames().next().unwrap().serial, serial);
        click(&mut host, bottom.center());
        let actions = wait(&mut host, &mut panels, density);
        assert_eq!(actions.len(), 1);
        assert_eq!(activate_first(&mut host, panel), actions);
        let loc = Localizer::new(AppUiLocale::EnUs).unwrap();
        let mut views = DockViews::project(&host.app_state(), &loc);
        let resolved = views.clone().resolve(
            [host.root() as &dyn Widget],
            &actions[0],
            &host.app_state(),
            AppUiLocale::EnUs,
            None,
        );
        assert!(matches!(resolved, Ok(Some(Request::Preview(_)))));
        wheel(&mut host, -3000.);
        assert!(views
            .resolve(
                [host.root() as &dyn Widget],
                &actions[0],
                &host.app_state(),
                AppUiLocale::EnUs,
                None
            )
            .is_err());
        assert!(wait(&mut host, &mut panels, density).is_empty());
        let view = mounted(host.root().dock(), panel).unwrap();
        assert_eq!(view.child_count(), 1);
        assert_eq!(
            collect_accessibility_nodes(view)[0].name.as_deref(),
            package["commands"][1]["title"].as_str()
        );
    }
    assert!(panels.shutdown());
    ACTIVE.with(|slot| slot.take());
}

#[test]
#[ignore = "requires the Web panel runtime and a graphical session"]
fn browser_to_dock_command_search_keeps_ime_local_and_retires_hidden_buttons() {
    let _guard = theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let mut package: Value = serde_json::from_str(SOURCE_WEB).unwrap();
    package["windows"][0]["web"]["command_search"] = json!(true);
    // Even a package that forces its own display rule cannot opt out of filtering.
    let css = &mut package["windows"][0]["web"]["css"];
    *css = json!(format!(
        "{}button{{display:block!important}}",
        css.as_str().unwrap()
    ));
    install(&path, &package.to_string(), FLAGS).unwrap();
    activate(snapshot(&path));
    let (state, _) = two_clips();
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences {
            locale_preference: AppUiLocalePreference::ZhCn,
            ..Default::default()
        },
        dir.path().join("prefs"),
    );
    let panel = PanelKind::Extension(super::super::dock::panel_id("studio.web-shots", "shots"));
    let pending = PendingUiActions::default();
    let bounds = Rect::new(0., 0., 1280., 720.);
    pending.push(Action::FocusPanel(panel));
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    let mut panels = Panels::new(4096);
    let density = 1.5;
    assert!(wait(&mut host, &mut panels, density).is_empty());
    let frame = panels.frames().next().unwrap().serial;
    let view = mounted(host.root().dock(), panel).unwrap();
    let nodes = collect_accessibility_nodes(view);
    assert_eq!(nodes.len(), 3);
    assert_eq!(nodes[0].role, AccessibilityRole::TextInput);
    let input = view.child(0).unwrap();
    let field_id = input.id();
    let field_bounds = input.accessibility_bounds().unwrap();
    let action = super::super::dock::invoke(view.child(1).unwrap().id().0, "halve");
    let loc = Localizer::new(AppUiLocale::ZhCn).unwrap();
    let views = DockViews::project(&host.app_state(), &loc);
    let resolve = |host: &AppUiHost| {
        views.clone().resolve(
            [host.root() as &dyn Widget],
            &action,
            &host.app_state(),
            AppUiLocale::ZhCn,
            None,
        )
    };
    assert!(matches!(resolve(&host), Ok(Some(Request::Preview(_)))));
    let mut router = EventRouter::new(host.active_root().id());
    let route = |router: &mut EventRouter, host: &mut AppUiHost, event| {
        assert_eq!(
            router.route(
                event,
                &mut WidgetTreeView::new(host.active_root_mut()),
                &|_| panic!("search emitted an editor action")
            ),
            EventResult::Handled
        );
    };
    let button = MouseButton::Left;
    let position = field_bounds.center();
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
    assert_eq!(router.focused(), Some(field_id));
    route(&mut router, &mut host, UiEvent::ImePreedit("候选".into()));
    let ime = router.take_ime_request().unwrap();
    assert!(ime.enabled && ime.cursor_area.is_some());
    assert!(wait(&mut host, &mut panels, density).is_empty());
    assert_eq!(panels.frames().next().unwrap().serial, frame);
    route(&mut router, &mut host, UiEvent::ImeCancel);
    route(&mut router, &mut host, UiEvent::ImePreedit("dao".into()));
    route(&mut router, &mut host, UiEvent::ImeCommit("导入".into()));
    // The click must be invalid before polling, not just after browser layout.
    assert!(resolve(&host).is_err());
    assert!(host.root_mut().poll_web_panels(&mut panels, density).pending);
    assert_eq!(panels.frames().next().unwrap().serial, frame);
    assert!(wait(&mut host, &mut panels, density).is_empty());
    let view = mounted(host.root().dock(), panel).unwrap();
    let filtered = collect_accessibility_nodes(view);
    assert_eq!(filtered.len(), 2);
    assert!(filtered[0].state.focused);
    assert_eq!(filtered[0].widget_id, field_id);
    assert_eq!(filtered[1].name, nodes[2].name);
    let import = super::super::dock::invoke(view.child(1).unwrap().id().0, "apply");
    assert!(views
        .clone()
        .resolve(
            [host.root() as &dyn Widget],
            &import,
            &host.app_state(),
            AppUiLocale::ZhCn,
            None
        )
        .unwrap()
        .is_some());
    assert!(resolve(&host).is_err());
    route(&mut router, &mut host, UiEvent::TextInput("x".into()));
    assert!(host.root_mut().poll_web_panels(&mut panels, density).pending);
    // Undo the extra character while its browser render is still in flight.
    let undo = || UiEvent::KeyDown { key: KeyCode::Z, modifiers: Modifiers::primary() };
    route(&mut router, &mut host, undo());
    assert!(wait(&mut host, &mut panels, density).is_empty());
    let view = mounted(host.root().dock(), panel).unwrap();
    let restored = collect_accessibility_nodes(view);
    assert_eq!(restored.len(), 2);
    assert_eq!(restored[1].name, nodes[2].name);
    route(&mut router, &mut host, undo());
    assert!(wait(&mut host, &mut panels, density).is_empty());
    let view = mounted(host.root().dock(), panel).unwrap();
    assert_eq!(view.child_count(), 3);
    let first = view.child(1).unwrap().id();
    route(
        &mut router,
        &mut host,
        UiEvent::KeyDown { key: KeyCode::Tab, modifiers },
    );
    assert_eq!(router.focused(), Some(first));
    assert!(panels.shutdown());
    ACTIVE.with(|slot| slot.take());
}

#[test]
fn invalid_web_fragments_cannot_replace_an_approved_panel() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let mut pkg: Value = serde_json::from_str(SOURCE_WEB).unwrap();
    install(&path, &pkg.to_string(), FLAGS).unwrap();
    let approved = std::fs::read(&path).unwrap();
    pkg["revision"] = json!(pkg["revision"].as_u64().unwrap() + 1);
    for html in [
        "<img src='cover.png'/>",
        "<button data-command='undeclared'/>",
        "<button onclick='doSomething()' data-command='apply'/>",
        "<button data-command='apply'><strong>label</strong></button>",
        "<button/>",
        "<output/>",
        "<span xml:lang='en'/>",
        "<main xmlns='urn:foreign'/>",
        "<section><p></section>",
        "<!DOCTYPE main><main/>",
        "<div class='one' class='two'/>",
        "<div>&unknown;</div>",
        &"<br/>".repeat(257),
        &format!("{}{}", "<div>".repeat(18), "</div>".repeat(18)),
    ] {
        pkg["windows"][0]["web"]["html"] = json!(html);
        assert!(install(&path, &pkg.to_string(), FLAGS).is_err(), "{html}");
        assert_eq!(std::fs::read(&path).unwrap(), approved);
    }
    // A literal piece of markup stays text. Keep both author limits inclusive.
    let nested = format!("{}{}", "<div>".repeat(17), "</div>".repeat(17));
    pkg["windows"][0]["web"]["html"] = json!(format!(
        "{nested}{}&lt;img/&gt; &amp; 镜头<button data-command='apply'/>",
        "<br/>".repeat(237)
    ));
    install(&path, &pkg.to_string(), FLAGS).unwrap();
    assert_ne!(std::fs::read(&path).unwrap(), approved);
}

#[test]
#[ignore = "requires the Web panel runtime and a graphical session"]
fn browser_to_dock_restores_only_window_identity_across_processes() {
    use crate::app_ui::preferences_store::load_app_ui_preferences_from;
    const FIXTURE: &str = "MONDRIAN_TEST_DOCK_RESTART_DIR";
    let panel = PanelKind::Extension(super::super::dock::panel_id("studio.web-shots", "shots"));
    let Some(dir) = std::env::var_os(FIXTURE) else {
        let dir = tempfile::tempdir().unwrap();
        let inventory = dir.path().join("inventory");
        install(&inventory, SOURCE_WEB, FLAGS).unwrap();
        for stage in ["open", "disable", "enable"] {
            if stage != "open" {
                cli::manage(&inventory, &[stage.into(), "studio.web-shots".into()]).unwrap();
            }
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--ignored",
                    "browser_to_dock_restores_only_window_identity_across_processes",
                    "--test-threads=1",
                    "--nocapture",
                ])
                .env(FIXTURE, dir.path())
                .env("MONDRIAN_TEST_DOCK_STAGE", stage)
                .status()
                .unwrap();
            assert!(status.success(), "restart stage {stage}");
            let prefs = load_app_ui_preferences_from(&dir.path().join("prefs"));
            assert_eq!(
                prefs.custom_workspace_layout.unwrap().contains_panel(panel),
                stage != "enable"
            );
        }
        return;
    };

    let _guard = theme_test_guard();
    let dir = Path::new(&dir);
    let stage = std::env::var("MONDRIAN_TEST_DOCK_STAGE").unwrap();
    let prefs = dir.join("prefs");
    let saved = load_app_ui_preferences_from(&prefs);
    activate(snapshot(&dir.join("inventory")));
    let (state, _) = two_clips();
    let mut host = AppUiHost::new_with_preferences_path(state, saved, prefs);
    let bounds = Rect::new(0., 0., 1280., 720.);
    host.root_mut().layout(bounds);
    let run = |host: &mut AppUiHost, action| {
        let pending = PendingUiActions::default();
        pending.push(action);
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    };
    if stage == "open" {
        let open =
            current()
                .unwrap()
                .action(&host.app_state(), "studio.web-shots#shots".into(), None);
        run(&mut host, open);
    }
    assert!(host.root().is_panel_active(panel));
    let mut panels = Panels::new(4096);
    assert!(wait(&mut host, &mut panels, 1.).is_empty());
    let previous = dir.join("previous-command");
    if stage == "disable" {
        assert!(panels.is_empty());
    } else {
        assert_eq!(panels.frames().count(), 1);
        let fresh = activate_first(&mut host, panel).pop().unwrap();
        let Action::Custom { payload, .. } = &fresh else {
            panic!("missing panel envelope")
        };
        if stage == "open" {
            std::fs::write(previous, serde_json::to_vec(payload).unwrap()).unwrap();
        } else {
            let mut stale = fresh.clone();
            let Action::Custom { payload, .. } = &mut stale else {
                unreachable!()
            };
            *payload = serde_json::from_slice(&std::fs::read(previous).unwrap()).unwrap();
            let loc = Localizer::new(AppUiLocale::EnUs).unwrap();
            let mut views = DockViews::project(&host.app_state(), &loc);
            let mut resolve = |action| {
                views.resolve(
                    [host.root() as &dyn Widget],
                    action,
                    &host.app_state(),
                    AppUiLocale::EnUs,
                    None,
                )
            };
            assert!(resolve(&stale).is_err());
            assert!(matches!(
                resolve(&fresh).unwrap(),
                Some(Request::Preview(_))
            ));
            run(&mut host, Action::TogglePanel(panel));
            assert!(wait(&mut host, &mut panels, 1.).is_empty());
            assert!(panels.is_empty());
        }
    }
    assert!(panels.shutdown());
    ACTIVE.with(|slot| slot.take());
}

fn float_menu_action(host: &AppUiHost, key: &str) -> Action {
    floating_menu_action(host, key, "float")
}

fn floating_menu_action(host: &AppUiHost, key: &str, request: &str) -> Action {
    let mut menus = Vec::new();
    append(
        &mut menus,
        Slot::Window,
        &host.app_state(),
        AppUiLocale::EnUs,
    );
    menus
        .iter()
        .find_map(|group| {
            let MenuItemKind::Submenu { children } = &group.kind else {
                return None;
            };
            children
                .iter()
                .filter_map(MenuItem::action)
                .find(|a| {
                    matches!(a,
            Action::Custom {name, payload, ..} if name == request && payload["key"] == key)
                })
                .cloned()
        })
        .expect("floating menu command")
}

fn drag(host: &mut AppUiHost, bounds: Rect, start: Point, end: Point) {
    let mut router = EventRouter::new(host.active_root().id());
    let modifiers = Modifiers::none();
    let button = MouseButton::Left;
    for event in [
        UiEvent::MouseDown { position: start, button, modifiers },
        UiEvent::MouseMove { position: end, modifiers },
        UiEvent::MouseUp { position: end, button, modifiers },
    ] {
        let pressing = matches!(event, UiEvent::MouseDown { .. });
        assert_eq!(
            router.route(
                event,
                &mut WidgetTreeView::new(host.active_root_mut()),
                &|_| panic!("drag leaked to a command"),
            ),
            EventResult::Handled
        );
        if pressing {
            assert!(host.has_transient_interaction());
            host.mark_dirty();
            host.refresh_if_dirty(bounds);
        }
    }
    host.sync_workspace_layout_from_root();
}

#[test]
fn selected_named_workspace_reconciles_global_floating_extension_mounts() {
    use crate::app_ui::preferences_store::load_app_ui_preferences_from;
    let _guard = theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let inventory = dir.path().join("inventory");
    let prefs_path = dir.path().join("prefs");
    install(&inventory, SOURCE_WEB, FLAGS).unwrap();
    install(
        &inventory,
        include_str!("../../../../../docs/extensions/examples/shot-panel.json"),
        &["--allow-edit"],
    )
    .unwrap();
    activate(snapshot(&inventory));
    let id = super::super::dock::panel_id("studio.web-shots", "shots");
    let panel = PanelKind::Extension(id);
    let other_id = super::super::dock::panel_id("studio.shots", "shots");
    let other = PanelKind::Extension(other_id);
    let bounds = Rect::new(0., 0., 1200., 800.);
    let run = |host: &mut AppUiHost, action| {
        let pending = PendingUiActions::default();
        pending.push(action);
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    };
    let (state, _) = two_clips();
    let mut seed = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        prefs_path.clone(),
    );
    run(&mut seed, Action::FocusPanel(panel));
    let layout = seed.root().workspace_layout().expect("docked extension layout");
    assert!(layout.contains_panel(panel));
    let mut preferences = AppUiPreferences::default();
    let named_id = preferences.named_workspaces.create("Review", layout).unwrap();
    drop(seed);

    let (state, _) = two_clips();
    let mut host = AppUiHost::new_with_preferences_path(state, preferences, prefs_path.clone());
    let open = float_menu_action(&host, "studio.web-shots#shots");
    let open_other = float_menu_action(&host, "studio.shots#shots");
    run(&mut host, open);
    run(&mut host, open_other);
    assert!(host.root().floating_layouts().iter().any(|group| group.tabs.contains(&id)));
    assert!(host
        .root()
        .floating_layouts()
        .iter()
        .any(|group| group.tabs.contains(&other_id)));

    run(
        &mut host,
        Action::SwitchWorkspace(WorkspacePreset::Named(named_id)),
    );
    assert!(host.root().workspace_layout().unwrap().contains_panel(panel));
    assert!(!host.root().floating_layouts().iter().any(|group| group.tabs.contains(&id)));
    assert!(host.root().is_panel_active(other));
    let persisted = load_app_ui_preferences_from(&prefs_path);
    assert_eq!(persisted.workspace_preset, WorkspacePreset::Named(named_id));
    assert!(persisted.named_workspaces.get(named_id).unwrap().layout.contains_panel(panel));
    assert_eq!(
        persisted
            .floating_tools
            .iter()
            .flat_map(|group| group.tabs.iter())
            .copied()
            .collect::<Vec<_>>(),
        vec![other_id]
    );
    ACTIVE.with(|slot| slot.take());
}

#[test]
fn floating_tools_use_one_workspace_mount_and_persist_only_geometry_and_ids() {
    use crate::app_ui::preferences_store::load_app_ui_preferences_from;
    let _guard = theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let prefs = dir.path().join("prefs");
    install(&path, SOURCE_WEB, FLAGS).unwrap();
    install(
        &path,
        include_str!("../../../../../docs/extensions/examples/shot-panel.json"),
        &["--allow-edit"],
    )
    .unwrap();
    activate(snapshot(&path));
    let id = super::super::dock::panel_id("studio.web-shots", "shots");
    let panel = PanelKind::Extension(id);
    let other_id = super::super::dock::panel_id("studio.shots", "shots");
    let other = PanelKind::Extension(other_id);
    let bounds = Rect::new(0., 0., 1200., 800.);
    let run = |host: &mut AppUiHost, action| {
        let pending = PendingUiActions::default();
        pending.push(action);
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    };
    let (state, _) = two_clips();
    let mut host =
        AppUiHost::new_with_preferences_path(state, AppUiPreferences::default(), prefs.clone());
    let open = float_menu_action(&host, "studio.web-shots#shots");
    let second = float_menu_action(&host, "studio.shots#shots");
    run(&mut host, Action::FocusPanel(panel));
    run(&mut host, Action::SwitchWorkspace(WorkspacePreset::Audio));
    run(&mut host, open.clone());
    run(&mut host, Action::SwitchWorkspace(WorkspacePreset::Custom));
    assert!(host.root().is_panel_active(panel));
    assert!(!host.root().workspace_layout().unwrap().contains_panel(panel));
    let layout = host.root().floating_layouts()[0].clone();
    let start = Point::new(
        layout.offset[0] + 12.,
        crate::app_ui::title_bar::TITLE_BAR_HEIGHT + layout.offset[1] + 10.,
    );
    drag(
        &mut host,
        bounds,
        start,
        Point::new(start.x + 55., start.y + 22.),
    );
    let moved = host.root().floating_layouts()[0].clone();
    assert_eq!(
        moved.offset,
        [layout.offset[0] + 55., layout.offset[1] + 22.]
    );
    let corner = Point::new(
        moved.offset[0] + moved.size[0] - 4.,
        crate::app_ui::title_bar::TITLE_BAR_HEIGHT + moved.offset[1] + moved.size[1] - 4.,
    );
    drag(
        &mut host,
        bounds,
        corner,
        Point::new(corner.x + 60., corner.y + 80.),
    );
    let resized = load_app_ui_preferences_from(&prefs).floating_tools[0].clone();
    assert_eq!(resized.size, [layout.size[0] + 60., layout.size[1] + 80.]);
    run(&mut host, second);
    run(&mut host, open.clone());
    run(&mut host, Action::FocusPanel(other));
    let saved = load_app_ui_preferences_from(&prefs);
    let group = &saved.floating_tools[0];
    assert_eq!(group.tabs, vec![id, other_id]);
    assert_eq!(group.active, other_id);
    drop(host);
    let (state, _) = two_clips();
    let mut restored = AppUiHost::new_with_preferences_path(state, saved, prefs);
    restored.root_mut().layout(Rect::new(0., 0., 200., 160.));
    assert!(restored.root().floating_at(Point::new(50., 80.)));
    restored.root_mut().layout(bounds);
    assert!(restored.root().is_panel_active(other));
    assert_eq!(restored.root().floating_layouts()[0].size, resized.size);
    run(&mut restored, Action::TogglePanel(other));
    assert_eq!(restored.root().floating_layouts(), vec![resized]);
    assert!(restored.root_mut().relocate_panel_to_tab_index(panel, PanelKind::Timeline, 0));
    assert!(restored.root().floating_layouts().is_empty());
    assert!(restored.root().workspace_layout().unwrap().is_panel_active(panel));
    activate(snapshot(&path));
    assert!(resolve(&open, &restored.app_state(), AppUiLocale::EnUs, None).is_err());
    ACTIVE.with(|slot| slot.take());
}

#[test]
fn independent_floating_groups_keep_single_mounts_geometry_and_front_order() {
    use crate::app_ui::preferences_store::load_app_ui_preferences_from;
    let _guard = theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let prefs = dir.path().join("prefs");
    install(&path, SOURCE_WEB, FLAGS).unwrap();
    install(
        &path,
        include_str!("../../../../../docs/extensions/examples/shot-panel.json"),
        &["--allow-edit"],
    )
    .unwrap();
    activate(snapshot(&path));
    let id = super::super::dock::panel_id("studio.web-shots", "shots");
    let panel = PanelKind::Extension(id);
    let other_id = super::super::dock::panel_id("studio.shots", "shots");
    let other = PanelKind::Extension(other_id);
    let bounds = Rect::new(0., 0., 1200., 800.);
    let (state, _) = two_clips();
    let mut host =
        AppUiHost::new_with_preferences_path(state, AppUiPreferences::default(), prefs.clone());
    let run = |host: &mut AppUiHost, action| {
        let pending = PendingUiActions::default();
        pending.push(action);
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    };
    let first = float_menu_action(&host, "studio.web-shots#shots");
    let second = float_menu_action(&host, "studio.shots#shots");
    run(&mut host, first);
    run(&mut host, second);
    let original = host.root().floating_layouts();
    assert_eq!(original.len(), 1);
    assert_eq!(original[0].tabs, [id, other_id]);
    let separate = floating_menu_action(&host, "studio.shots#shots", "float-separate");
    run(&mut host, separate.clone());
    let groups = host.root().floating_layouts();
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0].group_id, original[0].group_id);
    assert_ne!(groups[0].group_id, groups[1].group_id);
    assert_eq!(groups[0].tabs, [id]);
    assert_eq!(groups[1].tabs, [other_id]);
    assert!(host.root().is_panel_active(panel) && host.root().is_panel_active(other));
    assert!(!host.root().workspace_layout().unwrap().contains_panel(panel));
    assert!(!host.root().workspace_layout().unwrap().contains_panel(other));
    // Repeated separate on the single front panel must be idempotent.
    run(&mut host, separate);
    assert_eq!(host.root().floating_layouts(), groups);
    let start = Point::new(
        groups[0].offset[0] + 12.,
        crate::app_ui::title_bar::TITLE_BAR_HEIGHT + groups[0].offset[1] + 10.,
    );
    drag(
        &mut host,
        bounds,
        start,
        Point::new(start.x + 44., start.y + 20.),
    );
    let moved = host.root().floating_layouts();
    assert_eq!(moved[0], groups[1]);
    assert_eq!(moved[1].group_id, groups[0].group_id);
    assert_eq!(
        moved[1].offset,
        [groups[0].offset[0] + 44., groups[0].offset[1] + 20.]
    );
    assert_eq!(moved[1].size, groups[0].size);
    assert_eq!(load_app_ui_preferences_from(&prefs).floating_tools, moved);
    drop(host);

    let (state, _) = two_clips();
    let saved = load_app_ui_preferences_from(&prefs);
    let mut restored = AppUiHost::new_with_preferences_path(state, saved, prefs);
    restored.root_mut().layout(bounds);
    assert_eq!(restored.root().floating_layouts(), moved);
    run(&mut restored, Action::FocusPanel(other));
    assert_eq!(restored.root().floating_layouts()[1], groups[1]);
    run(&mut restored, Action::TogglePanel(other));
    assert_eq!(restored.root().floating_layouts(), vec![moved[1].clone()]);
    assert!(restored.root().is_panel_active(panel));
    assert!(restored.root_mut().relocate_panel_to_tab_index(panel, PanelKind::Timeline, 0));
    assert!(restored.root().floating_layouts().is_empty());
    assert!(restored.root().workspace_layout().unwrap().is_panel_active(panel));
    ACTIVE.with(|slot| slot.take());
}

#[test]
#[ignore = "requires the Web panel runtime and a graphical session"]
fn browser_to_dock_floating_remount_rejects_old_controls_and_routes_new_input() {
    let _guard = theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    install(&path, SOURCE_WEB, FLAGS).unwrap();
    activate(snapshot(&path));
    let (state, _) = two_clips();
    let prefs = AppUiPreferences {
        locale_preference: AppUiLocalePreference::EnUs,
        ..Default::default()
    };
    let mut host = AppUiHost::new_with_preferences_path(state, prefs, dir.path().join("prefs"));
    let panel = PanelKind::Extension(super::super::dock::panel_id("studio.web-shots", "shots"));
    let bounds = Rect::new(0., 0., 1280., 720.);
    let run = |host: &mut AppUiHost, action| {
        let pending = PendingUiActions::default();
        pending.push(action);
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    };
    run(&mut host, Action::FocusPanel(panel));
    let mut panels = Panels::new(4096);
    assert!(wait(&mut host, &mut panels, 1.).is_empty());
    let old = activate_first(&mut host, panel).pop().unwrap();
    let open = float_menu_action(&host, "studio.web-shots#shots");
    run(&mut host, open);
    assert!(wait(&mut host, &mut panels, 1.5).is_empty());
    assert_eq!(panels.frames().count(), 1);
    assert!(mounted(host.root().dock(), panel).is_none());
    let first = mounted(host.root(), panel)
        .unwrap()
        .child(0)
        .unwrap()
        .accessibility_bounds()
        .unwrap()
        .center();
    assert!(host.root().floating_at(first));
    let mut router = EventRouter::new(host.active_root().id());
    let pending = PendingUiActions::default();
    for event in [
        UiEvent::MouseDown {
            position: first,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
        UiEvent::MouseUp {
            position: first,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        },
    ] {
        assert_eq!(
            router.route(
                event,
                &mut WidgetTreeView::new(host.active_root_mut()),
                &|a| pending.push(a)
            ),
            EventResult::Handled
        );
    }
    let mut actions = wait(&mut host, &mut panels, 1.5);
    assert_eq!(actions.len(), 1);
    let floating = actions.pop().unwrap();
    let loc = Localizer::new(AppUiLocale::EnUs).unwrap();
    let mut views = DockViews::project(&host.app_state(), &loc);
    assert!(matches!(
        views
            .resolve(
                [host.root() as &dyn Widget],
                &floating,
                &host.app_state(),
                loc.locale(),
                None
            )
            .unwrap(),
        Some(Request::Preview(_))
    ));
    let platform = NoopPlatformService;
    run(&mut host, old);
    assert!(host.root().extension_preview_action().is_none());
    let dock_button = collect_accessibility_nodes(host.root())
        .into_iter()
        .find(|node| node.role == AccessibilityRole::Button && node.name.as_deref() == Some("Dock"))
        .unwrap();
    let mut router = EventRouter::new(host.active_root().id());
    let mut tree = WidgetTreeView::new(host.active_root_mut());
    assert!(router.focus_widget(&mut tree, dock_button.widget_id, &|a| pending.push(a)));
    assert_eq!(
        router.route(
            UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
            &mut tree,
            &|a| pending.push(a)
        ),
        EventResult::Handled
    );
    host.drain_pending_actions(&pending, bounds, &platform);
    assert!(host.root().floating_layouts().is_empty());
    assert!(host.root().workspace_layout().unwrap().is_panel_active(panel));
    assert!(wait(&mut host, &mut panels, 1.).is_empty());
    assert_eq!(panels.frames().count(), 1);
    let serial = panels.frames().next().unwrap().serial;
    run(&mut host, floating);
    assert!(host.root().extension_preview_action().is_none());
    // Reporting a rejected command refreshes the widget tree. The next
    // window poll must bind fresh controls without another browser render.
    let refresh = host.root_mut().poll_web_panels(&mut panels, 1.);
    assert!(!refresh.pending && refresh.actions.is_empty());
    assert_eq!(panels.frames().next().unwrap().serial, serial);
    let fresh = activate_first(&mut host, panel).pop().unwrap();
    run(&mut host, fresh);
    assert!(host.root().extension_preview_action().is_some());
    assert!(panels.shutdown());
    ACTIVE.with(|slot| slot.take());
}

#[test]
#[ignore = "requires the Web panel runtime and a graphical session"]
fn browser_to_dock_independent_floating_groups_keep_distinct_sessions_and_input() {
    let _guard = theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let mut package: Value = serde_json::from_str(SOURCE_WEB).unwrap();
    let mut secondary = package["windows"][0].clone();
    secondary["id"] = json!("independent");
    secondary["title"] = json!("Independent shots");
    package["windows"].as_array_mut().unwrap().push(secondary);
    install(&path, &package.to_string(), FLAGS).unwrap();
    activate(snapshot(&path));
    let (state, _) = two_clips();
    let prefs = AppUiPreferences {
        locale_preference: AppUiLocalePreference::EnUs,
        ..Default::default()
    };
    let mut host = AppUiHost::new_with_preferences_path(state, prefs, dir.path().join("prefs"));
    let primary = PanelKind::Extension(super::super::dock::panel_id("studio.web-shots", "shots"));
    let secondary = PanelKind::Extension(super::super::dock::panel_id(
        "studio.web-shots",
        "independent",
    ));
    let bounds = Rect::new(0., 0., 1280., 720.);
    let run = |host: &mut AppUiHost, action| {
        let pending = PendingUiActions::default();
        pending.push(action);
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    };
    let open = float_menu_action(&host, "studio.web-shots#shots");
    run(&mut host, open);
    let separate = floating_menu_action(&host, "studio.web-shots#independent", "float-separate");
    run(&mut host, separate);
    let mut panels = Panels::new(4096);
    assert!(wait(&mut host, &mut panels, 1.).is_empty());
    assert_eq!(panels.frames().count(), 2);
    let serials = |panels: &Panels| {
        panels
            .frames()
            .map(|frame| (frame.key.clone(), frame.serial))
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let before = serials(&panels);
    let top = host.root().floating_layouts()[1].clone();
    let start = Point::new(
        top.offset[0] + 12.,
        crate::app_ui::title_bar::TITLE_BAR_HEIGHT + top.offset[1] + 10.,
    );
    drag(
        &mut host,
        bounds,
        start,
        Point::new(start.x + 600., start.y),
    );
    assert!(wait(&mut host, &mut panels, 1.).is_empty());
    // Repositioning a group changes no document, size, or browser identity.
    assert_eq!(serials(&panels), before);

    let click = |host: &mut AppUiHost, panels: &mut Panels, panel| {
        let point = mounted(host.root(), panel)
            .unwrap()
            .child(0)
            .unwrap()
            .accessibility_bounds()
            .unwrap()
            .center();
        let mut router = EventRouter::new(host.active_root().id());
        for event in [
            UiEvent::MouseDown {
                position: point,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            UiEvent::MouseUp {
                position: point,
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
        ] {
            assert_eq!(
                router.route(
                    event,
                    &mut WidgetTreeView::new(host.active_root_mut()),
                    &|_| panic!("browser generated an eager app action")
                ),
                EventResult::Handled
            );
        }
        let mut actions = wait(host, panels, 1.);
        assert_eq!(actions.len(), 1);
        actions.pop().unwrap()
    };
    let first = click(&mut host, &mut panels, primary);
    let second = click(&mut host, &mut panels, secondary);
    let loc = Localizer::new(AppUiLocale::EnUs).unwrap();
    let mut views = DockViews::project(&host.app_state(), &loc);
    for action in [&first, &second] {
        assert!(matches!(
            views
                .resolve(
                    [host.root() as &dyn Widget],
                    action,
                    &host.app_state(),
                    loc.locale(),
                    None
                )
                .unwrap(),
            Some(Request::Preview(_))
        ));
    }
    let old_primary = first;
    run(&mut host, Action::TogglePanel(primary));
    assert!(wait(&mut host, &mut panels, 1.).is_empty());
    assert_eq!(panels.frames().count(), 1);
    assert!(mounted(host.root(), primary).is_none());
    assert!(mounted(host.root(), secondary).is_some());
    run(&mut host, old_primary);
    assert!(host.root().extension_preview_action().is_none());
    let fresh = click(&mut host, &mut panels, secondary);
    run(&mut host, fresh);
    assert!(host.root().extension_preview_action().is_some());
    assert!(panels.shutdown());
    ACTIVE.with(|slot| slot.take());
}

#[path = "range_tests.rs"]
mod range_tests;
#[path = "title_tests.rs"]
mod title_tests;

#[test]
#[ignore = "requires the Web panel runtime and a graphical session"]
fn browser_to_dock_optional_access_gates_reads_and_actions_independently() {
    let _guard = theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let mut p: Value = serde_json::from_str(SOURCE_WEB).unwrap();
    p["optional_permissions"] = json!(["selection", "metadata"]);
    let web = &mut p["windows"][0]["web"];
    web["html"] = json!(
        "<output data-selection=''/><button data-command='halve'/><button data-command='apply'/>"
    );
    // The marker is rendered from actual DOM content, not the button state.
    web["css"]=json!("body{margin:0}output,button{display:block;width:100%;height:32px;overflow:hidden}output{font-size:0;background:black}output:empty{background:lime}");
    install(&path, &p.to_string(), &["--allow-edit"]).unwrap();
    let panel = PanelKind::Extension(super::super::dock::panel_id("studio.web-shots", "shots"));
    let verify = |i: usize, state: AppState, read: bool, import: bool| {
        let mut host = AppUiHost::new_with_preferences_path(
            state,
            AppUiPreferences::default(),
            dir.path().join(format!("prefs{i}")),
        );
        let pending = PendingUiActions::default();
        pending.push(Action::FocusPanel(panel));
        host.drain_pending_actions(
            &pending,
            Rect::new(0., 0., 1280., 720.),
            &NoopPlatformService,
        );
        let mut panels = Panels::new(4096);
        assert!(wait(&mut host, &mut panels, 1.).is_empty());
        let frame = panels.frames().next().unwrap();
        let offset = 4 * (frame.size[0] as usize * 10 + 10);
        let expected = if read {
            [0, 0, 0, 255]
        } else {
            [0, 255, 0, 255]
        };
        assert_eq!(frame.pixels[offset..offset + 4], expected, "phase {i}");
        let view = mounted(host.root(), panel).unwrap();
        assert_eq!(view.child_count(), 2);
        for (index, enabled) in [read, import].into_iter().enumerate() {
            assert_eq!(
                view.child(index).unwrap().can_focus(),
                enabled,
                "phase {i}, control {index}"
            );
        }
        assert!(panels.shutdown());
    };
    for (i, (change, read, import)) in [
        (None, false, false),
        (Some(("grant", "metadata")), false, true),
        (Some(("grant", "selection")), true, true),
        (Some(("revoke", "selection")), false, true),
    ]
    .into_iter()
    .enumerate()
    {
        if let Some((op, permission)) = change {
            cli::manage(
                &path,
                &[op.into(), "studio.web-shots".into(), permission.into()],
            )
            .unwrap();
        }
        activate(snapshot(&path));
        verify(i, two_clips().0, read, import);
    }
    use crate::app_ui::extensions::manager::tests::temporary_selection;
    // Exercise temporary selection over the saved metadata grant. The DOM
    // and the native accessibility controls must retire together.
    let saved = std::fs::read(&path).unwrap();
    for (index, allow) in [true, false].into_iter().enumerate() {
        temporary_selection(&path, allow);
        verify(index + 4, two_clips().0, allow, true);
        assert_eq!(std::fs::read(&path).unwrap(), saved);
    }
    // Keep the saved metadata permission. Only the
    // originating editor session can expose rows and enable selection actions.
    let (state, _) = two_clips();
    let session = state.authoring_session_id().unwrap();
    crate::app_ui::extensions::manager::tests::project_selection(&path, session);
    verify(6, state, true, true);
    verify(7, two_clips().0, false, true);
    assert!(!current().unwrap().inventory.has_temporary());
    assert_eq!(std::fs::read(&path).unwrap(), saved);
    ACTIVE.with(|slot| slot.take());
}

#[path = "web_playback_tests.rs"]
mod playback;

#[test]
#[ignore = "requires the Web panel runtime and a graphical session"]
fn browser_to_dock_exports_a_mixed_shot_list_through_the_native_save_route() {
    use super::metadata::{Desktop, LIST_KEY, LIST_TOOL, SAVE_GRANTS};
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    install(&path, LIST_TOOL, SAVE_GRANTS).unwrap();
    activate(snapshot(&path));
    let state = mixed_selection();
    let revision = state.project_author_generation();
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        dir.path().join("prefs"),
    );
    let panel = PanelKind::Extension(super::super::dock::panel_id("studio.shot-list", "shots"));
    let pending = PendingUiActions::default();
    let bounds = Rect::new(0., 0., 1280., 720.);
    pending.push(Action::FocusPanel(panel));
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    let mut panels = Panels::new(4096);
    assert!(wait(&mut host, &mut panels, 1.).is_empty());
    assert!(panels.frames().next().is_some());
    let actions = activate_first(&mut host, panel);
    assert_eq!(actions.len(), 1);
    let output = dir.path().join("selected.json");
    let picker = Desktop::Save {
        key: LIST_KEY,
        path: Some(output.clone()),
        reload: None,
    };
    for action in actions {
        pending.push(action);
    }
    host.drain_pending_actions(&pending, bounds, &picker);
    assert!(host.root().has_extension_save());
    let deadline = Instant::now() + Duration::from_secs(10);
    while host.root().has_extension_save() {
        assert!(Instant::now() < deadline);
        let _ = host.poll_background_tasks(bounds);
        std::thread::sleep(Duration::from_millis(3));
    }
    let data: Value = serde_json::from_slice(&std::fs::read(output).unwrap()).unwrap();
    let seconds = |n: &str, d: &str| json!({"numerator":n,"denominator":d});
    assert_eq!(
        data["columns"],
        json!([
            "track_kind",
            "track_locked",
            "timeline_start",
            "timeline_end",
            "duration",
            "scale"
        ])
    );
    assert_eq!(
        data["rows"],
        json!([
            [
                "audio",
                false,
                seconds("0", "1"),
                seconds("3", "2"),
                seconds("3", "2"),
                null
            ],
            [
                "video",
                true,
                seconds("1", "2"),
                seconds("2", "1"),
                seconds("3", "2"),
                [1.5, 1.5]
            ]
        ])
    );
    assert_eq!(host.app_state().project_author_generation(), revision);
    assert!(panels.shutdown());
    ACTIVE.with(|slot| slot.take());
}

#[test]
#[ignore = "requires the Web panel runtime and a graphical session"]
fn browser_to_dock_step_retires_old_click_without_reloading_static_pixels() {
    let _guard = theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    install(&path, SOURCE_WEB, FLAGS).unwrap();
    activate(snapshot(&path));
    let (mut state, _) = two_clips();
    state.seek(0).unwrap();
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        dir.path().join("prefs"),
    );
    let mut panels = Panels::new(4096);
    let panel = PanelKind::Extension(super::super::dock::panel_id("studio.web-shots", "shots"));
    let run = |host: &mut AppUiHost, action| {
        let pending = PendingUiActions::default();
        pending.push(action);
        host.drain_pending_actions(
            &pending,
            Rect::new(0., 0., 1280., 720.),
            &NoopPlatformService,
        );
    };
    run(&mut host, Action::FocusPanel(panel));
    assert!(wait(&mut host, &mut panels, 1.).is_empty());
    let original = panels.frames().next().unwrap().serial;
    let surface = mounted(host.root(), panel).unwrap().id();
    let before = host.app_state().current_frame();
    let mut queued = activate_first(&mut host, panel);
    assert_eq!(queued.len(), 1);
    run(&mut host, Action::StepForward);
    assert_eq!(host.app_state().current_frame(), before + 1);
    assert!(wait(&mut host, &mut panels, 1.).is_empty());
    assert_eq!(mounted(host.root(), panel).unwrap().id(), surface);
    assert_eq!(panels.frames().next().unwrap().serial, original);
    let mut fresh = activate_first(&mut host, panel);
    assert_eq!(fresh.len(), 1);
    let stale = queued.pop().unwrap();
    let action = fresh.pop().unwrap();
    assert_ne!(stale, action, "the old button still owns the new cursor");
    let loc = Localizer::new(AppUiLocale::EnUs).unwrap();
    let mut views = DockViews::project(&host.app_state(), &loc);
    assert!(views
        .resolve(
            [host.root() as &dyn Widget],
            &stale,
            &host.app_state(),
            AppUiLocale::EnUs,
            None
        )
        .is_err());
    run(&mut host, action);
    assert!(host.root().extension_preview_action().is_some());
    assert!(panels.shutdown());
    ACTIVE.with(|slot| slot.take());
}

#[test]
fn floating_native_actions_follow_steps_and_new_docks_use_the_settled_cursor() {
    let _guard = theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    install(&path, SOURCE, GRANTS).unwrap();
    activate(snapshot(&path));
    let (mut state, _) = two_clips();
    state.seek(0).unwrap();
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        dir.path().join("prefs"),
    );
    let panel = PanelKind::Extension(super::super::dock::panel_id("studio.transform", "tools"));
    let run = |host: &mut AppUiHost, action| {
        let pending = PendingUiActions::default();
        pending.push(action);
        host.drain_pending_actions(
            &pending,
            Rect::new(0., 0., 1280., 720.),
            &NoopPlatformService,
        );
    };
    // First change the time while the tool is closed.
    let start = host.app_state().current_frame();
    run(&mut host, Action::StepForward);
    assert_eq!(host.app_state().current_frame(), start + 1);
    let open = float_menu_action(&host, "studio.transform#tools");
    run(&mut host, open);
    let invoke = |host: &AppUiHost| {
        super::super::dock::invoke(mounted(host.root(), panel).unwrap().id().0, "review")
    };
    let stale = invoke(&host);
    let loc = Localizer::new(AppUiLocale::EnUs).unwrap();
    let check = |host: &AppUiHost, action: &Action| {
        DockViews::project(&host.app_state(), &loc).resolve(
            [host.root() as &dyn Widget],
            action,
            &host.app_state(),
            AppUiLocale::EnUs,
            None,
        )
    };
    assert!(matches!(
        check(&host, &stale),
        Ok(Some(Request::Preview(_)))
    ));
    run(&mut host, Action::StepBack);
    assert_eq!(host.app_state().current_frame(), start);
    assert!(check(&host, &stale).is_err());
    let fresh = invoke(&host);
    run(&mut host, fresh);
    assert!(host.root().extension_preview_action().is_some());
    ACTIVE.with(|slot| slot.take());
}

fn web_pin() -> Value {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let key = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
    json!({"id":"studio.provider","minimum":1,"publisher":STANDARD.encode(key.verifying_key().to_bytes())})
}

#[test]
fn explicit_web_provider_never_falls_through_to_host_or_hides_siblings() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let mut guest: Value = serde_json::from_str(SOURCE_WEB).unwrap();
    let pin = web_pin();
    for (field, bad) in [
        ("id", guest["id"].clone()),
        ("id", json!("bad")),
        ("minimum", json!(0)),
        ("publisher", json!("wrong")),
        ("publisher", Value::Null),
    ] {
        let mut invalid = pin.clone();
        invalid[field] = bad;
        guest["windows"][0]["provider"] = invalid;
        assert!(install(&path, &guest.to_string(), FLAGS).is_err());
        assert!(!path.exists());
    }
    install(&path, SOURCE_WEB, FLAGS).unwrap();
    activate(snapshot(&path));
    let (state, _) = two_clips();
    let key = "studio.web-shots#shots";
    let locale = AppUiLocale::EnUs;
    let original = current().unwrap().action(&state, key.into(), None);
    assert!(matches!(
        resolve(&original, &state, locale, None),
        Ok(Some(Request::Run(_)))
    ));
    let sibling = json!({"id":"native","title":"Native","buttons":["halve"],"menus":["window"]});
    guest["windows"][0]["provider"] = pin;
    guest["windows"].as_array_mut().unwrap().push(sibling);
    guest["revision"] = json!(guest["revision"].as_u64().unwrap() + 1);
    install(&path, &guest.to_string(), FLAGS).unwrap();
    activate(snapshot(&path));
    assert!(resolve(&original, &state, locale, None).is_err());
    let snapshot_now = current().unwrap();
    for name in ["invoke", "float"] {
        let forged = snapshot_now.named_action(name, &state, key.into(), None, None);
        assert!(resolve(&forged, &state, locale, None).is_err());
    }
    assert!(shortcuts::installed(key));
    assert!(shortcuts::action(key).is_none());
    assert!(!shortcuts::entries().iter().any(|(id, _)| id == key));
    let native = "studio.web-shots#native";
    assert!(shortcuts::action(native).is_some());
    let open = snapshot_now.action(&state, native.into(), None);
    assert!(matches!(
        resolve(&open, &state, locale, None),
        Ok(Some(Request::Open(_)))
    ));
    let mut menu = vec![];
    append(&mut menu, Slot::Window, &state, locale);
    let MenuItemKind::Submenu { children } = &menu[0].kind else {
        panic!("missing package")
    };
    assert_eq!(children.len(), 1);
    let labels = Localizer::new(locale).unwrap();
    assert!(!DockViews::project(&state, &labels).has_web());
    let mut rollback = vec![OsString::from("rollback"), "studio.web-shots".into()];
    rollback.extend(FLAGS.iter().map(OsString::from));
    cli::manage(&path, &rollback).unwrap();
    activate(snapshot(&path));
    assert!(shortcuts::action(key).is_some());
    assert!(DockViews::project(&state, &labels).has_web());
    assert!(resolve(&original, &state, locale, None).is_err());
}

#[test]
#[ignore = "requires compiled independent signed Web provider fixtures"]
fn native_provider_to_workbench() {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use ed25519_dalek::{Signer, SigningKey};
    let _guard = theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    let provider = "studio.provider";
    let key = SigningKey::from_bytes(&[7; 32]);
    let publisher = STANDARD.encode(key.verifying_key().to_bytes());
    let install_provider = |mode: usize| {
        let image = std::path::PathBuf::from(
            std::env::var_os(format!("MONDRIAN_NATIVE_WEB_{mode}")).unwrap(),
        );
        let digest = blake3::hash(&std::fs::read(&image).unwrap()).to_string();
        let manifest = json!({
            "id":provider,"api":1,"revision":mode+1,
            "runtime_provider":{"service":"web-ui","protocols":[2],"web_script":mode>=4,
                "workers":[{"os":std::env::consts::OS,"arch":std::env::consts::ARCH,"blake3":digest}]}
        }).to_string();
        let signed = json!({
            "publisher":publisher,"manifest":manifest,
            "ed25519":STANDARD.encode(key.sign(&[b"mondrian.extension.v1\0".as_slice(), manifest.as_bytes()].concat()).to_bytes())
        });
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
                provider.into(),
                image.into_os_string(),
            ],
        )
        .unwrap();
    };
    install_provider(0);
    let mut guest: Value = serde_json::from_str(SOURCE_WEB).unwrap();
    guest["windows"][0]["provider"] = web_pin();
    install(&path, &guest.to_string(), FLAGS).unwrap();
    guest["id"] = json!("studio.second-guest");
    guest.as_object_mut().unwrap().remove("translations");
    install(&path, &guest.to_string(), FLAGS).unwrap();
    let reload = || {
        activate(storage::inspect(&path, None).unwrap().0);
    };
    let instances = dir.path().join("runtime-instances");
    let active_instances = || std::fs::read_dir(&instances).unwrap().count();
    let bounds = Rect::new(0., 0., 1280., 720.);
    let panel_id = |owner| PanelKind::Extension(super::super::dock::panel_id(owner, "shots"));
    let panel = panel_id("studio.web-shots");
    let pending = PendingUiActions::default();
    let run = |host: &mut AppUiHost, action| {
        pending.push(action);
        host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    };
    let click = |host: &mut AppUiHost, panels: &mut Panels, control: usize| {
        let position = mounted(host.root().dock(), panel)
            .unwrap()
            .child(control)
            .unwrap()
            .accessibility_bounds()
            .unwrap()
            .center();
        let mut router = EventRouter::new(host.active_root().id());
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
                router.route(
                    event,
                    &mut WidgetTreeView::new(host.active_root_mut()),
                    &|_| panic!("pointer bypassed provider")
                ),
                EventResult::Handled
            );
        }
        wait(host, panels, 1.)
    };

    reload();
    let (state, targets) = two_clips();
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        dir.path().join("prefs"),
    );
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
    let mut panels = Panels::new(4096);
    run(&mut host, Action::FocusPanel(panel));
    assert!(wait(&mut host, &mut panels, 1.).is_empty());
    let frame = panels.frames().next().expect("external provider did not render");
    assert_eq!(&frame.pixels[..8], &[1, 34, 56, 255, 12, 34, 56, 255]);
    assert_eq!(active_instances(), 1);

    let mut actions = click(&mut host, &mut panels, 0);
    assert_eq!(actions.len(), 1);
    run(&mut host, actions.pop().unwrap());
    assert_eq!(read(&host), before);
    let confirm = host
        .root()
        .extension_preview_action()
        .expect("native provider uses host preview");
    run(&mut host, confirm);
    assert_eq!(read(&host), before.map(|v| v * 0.5));
    run(&mut host, Action::Undo);
    assert_eq!(read(&host), before);
    assert!(wait(&mut host, &mut panels, 1.).is_empty());
    let float = float_menu_action(&host, "studio.second-guest#shots");
    run(&mut host, float);
    assert!(wait(&mut host, &mut panels, 1.).is_empty());
    assert_eq!(panels.frames().count(), 2);
    assert_eq!(active_instances(), 2);
    assert!(mounted(host.root(), panel_id("studio.second-guest")).is_some());
    // Both distinct private images must have live, exclusive owner locks.
    for entry in std::fs::read_dir(&instances).unwrap() {
        let owner = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(entry.unwrap().path().join("owner.lock"))
            .unwrap();
        assert!(matches!(
            owner.try_lock(),
            Err(std::fs::TryLockError::WouldBlock)
        ));
    }

    // Revoke and immediately restore the saved authority without delivering
    // the editor monitor wake. The original publication must never be
    // admitted again even if the final effective grants are identical.
    let before_revoke = storage::load_base(&path).unwrap().1;
    cli::manage(
        &path,
        &["revoke".into(), provider.into(), "provide-runtime".into()],
    )
    .unwrap();
    cli::manage(
        &path,
        &[
            "enable".into(),
            provider.into(),
            "--allow-provide-runtime".into(),
        ],
    )
    .unwrap();
    assert_ne!(storage::load_base(&path).unwrap().1, before_revoke);
    let deadline = Instant::now() + Duration::from_secs(8);
    while panels.frames().next().is_some() || active_instances() != 0 {
        assert!(
            Instant::now() < deadline,
            "revoked instances remained alive"
        );
        assert!(host.root_mut().poll_web_panels(&mut panels, 1.).actions.is_empty());
        std::thread::sleep(Duration::from_millis(20));
    }
    cli::manage(
        &path,
        &["revoke".into(), provider.into(), "provide-runtime".into()],
    )
    .unwrap();
    reload();
    assert!(shortcuts::action("studio.web-shots#shots").is_none());
    assert!(panels.shutdown());
    drop(host);
    cli::manage(
        &path,
        &[
            "enable".into(),
            provider.into(),
            "--allow-provide-runtime".into(),
        ],
    )
    .unwrap();

    for mode in 1..=3 {
        install_provider(mode);
        reload();
        let (state, _) = two_clips();
        let mut host = AppUiHost::new_with_preferences_path(
            state,
            AppUiPreferences::default(),
            dir.path().join(format!("prefs-{mode}")),
        );
        let mut panels = Panels::new(4096);
        run(&mut host, Action::FocusPanel(panel));
        assert!(wait(&mut host, &mut panels, 1.).is_empty());
        if mode == 1 {
            assert!(panels.frames().next().is_some());
            assert!(
                click(&mut host, &mut panels, 1).is_empty(),
                "forged hit executed a command"
            );
        }
        assert!(
            panels.frames().next().is_none(),
            "invalid native reply was published"
        );
        assert!(panels.shutdown());
        assert_eq!(active_instances(), 0);
    }
    let mut dynamic: Value = serde_json::from_str(SOURCE_WEB).unwrap();
    dynamic["revision"] = json!(dynamic["revision"].as_u64().unwrap() + 1);
    dynamic["windows"][0]["provider"] = web_pin();
    dynamic["windows"][0]["web"]["script"] = json!("document.body.dataset.dynamic = 'yes';");
    install(
        &path,
        &dynamic.to_string(),
        &[
            "--allow-edit",
            "--allow-selection",
            "--allow-metadata",
            "--allow-compute",
        ],
    )
    .unwrap();
    // An independently implemented signed renderer exercises the optional
    // semantic input/probe contract, including an attempted authority escape.
    for mode in 4..=5 {
        install_provider(mode);
        reload();
        let (state, _) = two_clips();
        let mut host = AppUiHost::new_with_preferences_path(
            state,
            AppUiPreferences::default(),
            dir.path().join(format!("prefs-{mode}")),
        );
        let mut panels = Panels::new(4096);
        run(&mut host, Action::FocusPanel(panel));
        assert!(wait(&mut host, &mut panels, 1.).is_empty());
        let original = panels.frames().next().unwrap().serial;
        let view = mounted(host.root().dock(), panel).unwrap();
        assert_eq!(view.child_count(), 3);
        let button = view.child(2).unwrap();
        assert_eq!(
            button.accessibility().unwrap().name.as_deref(),
            Some("Guest toggle")
        );
        assert!(activate_control(&mut host, panel, 2).is_empty());
        assert!(wait(&mut host, &mut panels, 1.).is_empty());
        if mode == 4 {
            let frame = panels.frames().next().unwrap();
            assert_ne!(frame.serial, original);
            assert_eq!(&frame.pixels[..4], &[2, 34, 56, 255]);
        } else {
            assert!(
                panels.frames().next().is_none(),
                "guest input returned a native command"
            );
        }
        assert!(host.root().extension_preview_action().is_none());
        assert!(current().unwrap().command_available("studio.web-shots#halve"));
        assert!(panels.shutdown());
        assert_eq!(active_instances(), 0);
    }
}

#[test]
#[ignore = "requires the deployed official Web engine and graphical session"]
fn browser_to_dock_official_disable_retires_the_live_session_without_monitor() {
    let _guard = theme_test_guard();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inventory");
    install(&path, SOURCE_WEB, FLAGS).unwrap();
    activate(snapshot(&path));
    let (state, _) = two_clips();
    let mut host = AppUiHost::new_with_preferences_path(
        state,
        AppUiPreferences::default(),
        dir.path().join("prefs"),
    );
    let panel = PanelKind::Extension(super::super::dock::panel_id("studio.web-shots", "shots"));
    let pending = PendingUiActions::default();
    pending.push(Action::FocusPanel(panel));
    let bounds = Rect::new(0., 0., 1280., 720.);
    host.drain_pending_actions(&pending, bounds, &NoopPlatformService);
    let mut panels = Panels::new(4096);
    assert!(wait(&mut host, &mut panels, 1.).is_empty());
    assert!(panels.frames().next().is_some());
    let action = activate_first(&mut host, panel).pop().unwrap();
    let loc = Localizer::new(AppUiLocale::EnUs).unwrap();
    let mut views = DockViews::project(&host.app_state(), &loc);
    let resolve = |views: &mut DockViews| {
        views.resolve(
            [host.root() as &dyn Widget],
            &action,
            &host.app_state(),
            AppUiLocale::EnUs,
            None,
        )
    };
    let Ok(Some(Request::Preview(mut preview))) = resolve(&mut views.clone()) else {
        panic!("live official panel did not produce an edit preview");
    };
    let approval = preview.approval();
    let change = |op: &str| {
        cli::manage(
            &path,
            &[op.into(), super::super::provider::OFFICIAL_WEB_ID.into()],
        )
        .unwrap();
    };
    // Publish as an independent manager would. Leave the old UI snapshot
    // mounted until it observes retirement from its own provider supervisor.
    change("disable");
    assert!(resolve(&mut views).is_err());
    assert!(preview.confirm(&approval, &host.app_state()).is_err());
    let deadline = Instant::now() + Duration::from_secs(8);
    while panels.frames().next().is_some() {
        assert!(
            Instant::now() < deadline,
            "official Web provider did not retire"
        );
        assert!(host.root_mut().poll_web_panels(&mut panels, 1.).actions.is_empty());
        std::thread::sleep(Duration::from_millis(10));
    }
    change("enable");
    assert!(wait(&mut host, &mut panels, 1.).is_empty());
    assert!(panels.frames().next().is_none());
    assert!(panels.shutdown());
    ACTIVE.with(|slot| slot.take());
}

#[cfg(windows)]
#[test]
#[ignore = "requires both qualified official Web versions in the isolated gate's deployment store"]
fn browser_to_dock_official_release_switch_retires_the_old_binding() {
    let _guard = theme_test_guard();
    // The ordinary test gate supplies a fresh, explicitly installed
    // deployment root. Do not modify a real editor's existing inventory.
    assert!(
        std::env::var_os("MONDRIAN_WEB_ROLLBACK_ARCHIVE").is_some(),
        "explicit version-switch gate required"
    );
    let path = storage::path().unwrap();
    assert!(
        !path.exists(),
        "version-switch test requires a fresh isolated user inventory"
    );
    let info = super::super::provider::official_web_deployment(
        &path,
        &super::super::manifest::OfficialWebSettings::default(),
    );
    let preferred = info.preferred.unwrap();
    let alternate = info.releases.iter().find(|offer| offer.version != preferred).unwrap();
    assert!(alternate.installed && info.selected_offer().unwrap().installed);
    let alternate = alternate.version;
    install(&path, SOURCE_WEB, FLAGS).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let panel = PanelKind::Extension(super::super::dock::panel_id("studio.web-shots", "shots"));
    let changes = [
        ("enable", preferred),
        ("select-web", alternate),
        ("rollback-web", preferred),
    ];
    let publish = |(operation, selected): (&str, &str)| {
        if operation == "enable" {
            cli::manage(
                &path,
                &[
                    "enable".into(),
                    super::super::provider::OFFICIAL_WEB_ID.into(),
                ],
            )
            .unwrap();
        } else if operation == "select-web" {
            cli::manage(&path, &["select-web".into(), selected.into()]).unwrap();
        } else {
            cli::manage(&path, &["rollback-web".into()]).unwrap();
        }
    };
    publish(changes[0]);
    for (index, (_, selected)) in changes.into_iter().enumerate() {
        activate(snapshot(&path));
        let snapshot = current().unwrap();
        let package = &snapshot.active_package("studio.web-shots").unwrap().package;
        let window = &package.windows[0];
        assert!(
            matches!(snapshot.web_provider(package,window),Some(super::super::provider::WebProvider::Official{release:Some(version),..}) if version==selected)
        );
        let (state, _) = two_clips();
        let mut host = AppUiHost::new_with_preferences_path(
            state,
            AppUiPreferences::default(),
            dir.path().join(format!("prefs-{index}")),
        );
        let pending = PendingUiActions::default();
        pending.push(Action::FocusPanel(panel));
        host.drain_pending_actions(
            &pending,
            Rect::new(0., 0., 1280., 720.),
            &NoopPlatformService,
        );
        let mut panels = Panels::new(4096);
        assert!(wait(&mut host, &mut panels, 1.).is_empty());
        assert!(panels.frames().next().is_some());
        let action = activate_first(&mut host, panel).pop().unwrap();
        let loc = Localizer::new(AppUiLocale::EnUs).unwrap();
        let mut views = DockViews::project(&host.app_state(), &loc);
        let resolve = |views: &mut DockViews| {
            views.resolve(
                [host.root() as &dyn Widget],
                &action,
                &host.app_state(),
                AppUiLocale::EnUs,
                None,
            )
        };
        let Ok(Some(Request::Preview(mut preview))) = resolve(&mut views.clone()) else {
            panic!("official release did not create a preview");
        };
        if let Some(next) = changes.get(index + 1) {
            let approval = preview.approval();
            publish(*next);
            assert!(resolve(&mut views).is_err());
            assert!(preview.confirm(&approval, &host.app_state()).is_err());
            let deadline = Instant::now() + Duration::from_secs(8);
            while panels.frames().next().is_some() {
                assert!(
                    Instant::now() < deadline,
                    "superseded official release still owns the frame"
                );
                assert!(host.root_mut().poll_web_panels(&mut panels, 1.).actions.is_empty());
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        assert!(panels.shutdown());
    }
    ACTIVE.with(|slot| slot.take());
    std::fs::remove_file(path).unwrap();
}
