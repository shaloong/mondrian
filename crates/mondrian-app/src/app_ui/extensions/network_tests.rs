//! Actual local-service broker and independently authorized runtime guests.
use super::*;
use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::{Duration, Instant},
};

fn response_body(scales: [[f32; 2]; 2]) -> String {
    json!({"api":1,"rows":scales.map(|scale| [json!({"scale":scale})])}).to_string()
}

fn shot_server(
    body: String,
    requests: usize,
    held: Option<usize>,
) -> (String, Receiver<String>, Sender<()>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let (arrived, received) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let reply=format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len());
    let handle = thread::spawn(move || {
        for index in 0..requests {
            let deadline = Instant::now() + Duration::from_secs(20);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            Instant::now() < deadline,
                            "expected a mediated network request"
                        );
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(e) => panic!("{e}"),
                }
            };
            // Accepted sockets can inherit nonblocking mode on Windows.
            stream.set_nonblocking(false).unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                let mut buffer = [0; 512];
                let n = stream.read(&mut buffer).unwrap();
                assert!(n > 0 && request.len() + n <= 4096);
                request.extend_from_slice(&buffer[..n]);
            }
            arrived.send(String::from_utf8(request).unwrap()).unwrap();
            if held == Some(index) {
                wait.recv_timeout(Duration::from_secs(15)).unwrap();
                // The revoked request may have already closed the socket.
                let _ = stream.write_all(reply.as_bytes());
            } else {
                stream.write_all(reply.as_bytes()).unwrap();
            }
        }
    });
    (
        format!("http://127.0.0.1:{port}/shots"),
        received,
        release,
        handle,
    )
}

fn received_get(received: &Receiver<String>) {
    let request = received.recv_timeout(Duration::from_secs(8)).unwrap().to_lowercase();
    assert!(request.starts_with("get /shots http/1.1\r\n"));
    for header in ["\r\nauthorization:", "\r\ncookie:", "\r\nreferer:"] {
        assert!(!request.contains(header), "{header}");
    }
}

fn invoke(ui: &mut ScriptUi, key: &str) {
    let action = current().unwrap().action(&ui.host.app_state(), key.to_owned(), None);
    ui.run(action, &NoopPlatformService);
}

fn apply_preview(ui: &mut ScriptUi) {
    let action = ui.host.root().extension_preview_action().unwrap_or_else(|| {
        panic!(
            "missing mediated preview: {:?}",
            ui.host.app_state().status_hint()
        )
    });
    ui.run(action, &NoopPlatformService);
}

#[test]
fn network_import_requires_approval_and_retires_a_revoked_response() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("inventory");
    let (state, targets) = two_clips();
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
    let before = read(&state);
    let expected = before.map(|scale| scale * 0.5);
    let (url, received, release, server) =
        shot_server(response_body(expected.map(|v| [v.x, v.y])), 2, Some(1));
    let id = "studio.shot-service";
    let key = "studio.shot-service#fetch";
    let manifest = json!({"api":1,"id":id,"revision":1,"optional_permissions":["network"],
        "commands":[{"id":"fetch","title":"Read shot service","multiple":true,"preview":true,"menus":["edit"],
            "when":"selection","steps":[{"fetch":{"endpoint":{"url":url,"scope":"local"},"fields":["scale"]}}]}]});
    activate(snapshot(&path));
    let package = crate::app_ui::extensions::artifact::Artifact::local(
        serde_json::from_value(manifest.clone()).unwrap(),
    );
    let mut review =
        crate::app_ui::extensions::Manager::review_generated(AppUiLocale::EnUs, &state, package)
            .unwrap();
    mondrian_ui_core::Widget::layout(&mut review.view, Rect::new(0., 0., 1280., 720.));
    let nodes = mondrian_ui_core::widget::collect_accessibility_nodes(&review.view);
    assert!(nodes.iter().any(|node| node
        .name
        .as_ref()
        .is_some_and(|name| name.contains("Local destination") && name.contains(&url))));
    assert!(!path.exists(), "review must not grant access");
    drop(review);
    install(&path, &manifest.to_string(), &["--allow-edit"]).unwrap();
    let mut ui = ScriptUi::new(state, folder.path(), &path);
    let access: Value =
        serde_json::from_str(&cli::manage(&path, &["access".into(), id.into()]).unwrap()).unwrap();
    assert_eq!(
        access["network_endpoints"],
        json!([{"url":url,"scope":"local"}])
    );
    assert_eq!(access["blocked_commands"]["fetch"], json!(["network"]));
    invoke(&mut ui, key);
    assert!(!ui.host.root().has_extension_job());
    assert!(received.try_recv().is_err());

    cli::manage(&path, &["grant".into(), id.into(), "network".into()]).unwrap();
    activate(snapshot(&path));
    invoke(&mut ui, key);
    assert!(ui.host.root().has_extension_job());
    received_get(&received);
    ui.wait();
    assert_eq!(read(&ui.host.app_state()), before);
    apply_preview(&mut ui);
    assert_eq!(read(&ui.host.app_state()), expected);
    ui.run(Action::Undo, &NoopPlatformService);
    assert_eq!(read(&ui.host.app_state()), before);

    invoke(&mut ui, key);
    received_get(&received);
    cli::manage(&path, &["revoke".into(), id.into(), "network".into()]).unwrap();
    // Keep the HTTP server waiting until the old request has retired.
    ui.wait();
    assert!(ui.host.root().extension_preview_action().is_none());
    assert_eq!(read(&ui.host.app_state()), before);
    release.send(()).unwrap();
    server.join().unwrap();
    activate(snapshot(&path));
    invoke(&mut ui, key);
    assert!(!ui.host.root().has_extension_job());
    ACTIVE.with(|slot| slot.take());
}

#[test]
#[ignore = "requires the independently built TypeScript provider"]
fn shared_provider_network_guests_have_independent_authority() {
    let _guard = crate::app_ui::test_utils::theme_test_guard();
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("inventory");
    let publisher = install_typescript_provider(&path);
    let (state, targets) = two_clips();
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
    let before = read(&state);
    // Network values intentionally differ from the existing project selection.
    let service_scales = before.map(|scale| scale * 8.);
    let (url, received, _release, server) =
        shot_server(response_body(service_scales.map(|v| [v.x, v.y])), 1, None);
    let code = r#"interface Clip {scale:[number,number]}
function transform(clips: Clip[]) {
    if ("fetch" in globalThis || "require" in globalThis || "process" in globalThis) throw new Error("unexpected system access");
    return clips.map(c=>({scale:c.scale.map(v=>v/4)}));
}
"#;
    let command = |input| {
        json!({"id":"run","title":"Transform","multiple":true,"preview":true,"menus":["edit"],"when":"selection",
        "steps":[{"runtime":{"api":1,"input":input,"reads":["scale"],"fields":["scale"],"source":code,
            "provider":{"id":"studio.typescript","minimum":1,"publisher":publisher}}}]})
    };
    let local_id = "studio.selection-consumer";
    let network_id = "studio.network-consumer";
    let local_key = "studio.selection-consumer#run";
    let network_key = "studio.network-consumer#run";
    let local =
        json!({"id":local_id,"api":1,"revision":1,"commands":[command(json!("selection"))]});
    install(&path, &local.to_string(), COMPUTE_GRANTS).unwrap();
    let external = json!({"id":network_id,"api":1,"revision":1,"optional_permissions":["network"],
        "commands":[command(json!({"network":{"url":url,"scope":"local"}}))]});
    install(
        &path,
        &external.to_string(),
        &["--allow-compute", "--allow-edit"],
    )
    .unwrap();
    let mut ui = ScriptUi::new(state, folder.path(), &path);
    invoke(&mut ui, local_key);
    ui.wait();
    apply_preview(&mut ui);
    assert_eq!(read(&ui.host.app_state()), before.map(|v| v / 4.));
    ui.run(Action::Undo, &NoopPlatformService);
    invoke(&mut ui, network_key);
    assert!(!ui.host.root().has_extension_job());
    assert!(received.try_recv().is_err());

    cli::manage(
        &path,
        &["grant".into(), network_id.into(), "network".into()],
    )
    .unwrap();
    activate(snapshot(&path));
    let access: Value =
        serde_json::from_str(&cli::manage(&path, &["access".into(), network_id.into()]).unwrap())
            .unwrap();
    assert!(access["command_providers"]["run"]["selection_fields"]
        .as_array()
        .unwrap()
        .is_empty());
    invoke(&mut ui, network_key);
    received_get(&received);
    ui.wait();
    assert_eq!(read(&ui.host.app_state()), before);
    apply_preview(&mut ui);
    assert_eq!(read(&ui.host.app_state()), before.map(|v| v * 2.));
    ui.run(Action::Undo, &NoopPlatformService);
    server.join().unwrap();

    cli::manage(
        &path,
        &["revoke".into(), network_id.into(), "network".into()],
    )
    .unwrap();
    activate(snapshot(&path));
    invoke(&mut ui, network_key);
    assert!(!ui.host.root().has_extension_job());
    invoke(&mut ui, local_key);
    ui.wait();
    apply_preview(&mut ui);
    assert_eq!(read(&ui.host.app_state()), before.map(|v| v / 4.));
    ui.run(Action::Undo, &NoopPlatformService);
    assert_eq!(read(&ui.host.app_state()), before);
    ACTIVE.with(|slot| slot.take());
}
