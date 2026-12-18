//! Server-backed XEmbed controls, independent of a plugin's toolkit or defaults.
use super::*;
use std::time::{Duration, Instant};
use xcb::Raw;

#[derive(Debug, PartialEq)]
enum Input {
    Message([u32; 5]),
    Key(
        bool,
        u8,
        u32,
        x::Window,
        x::Window,
        x::Window,
        (i16, i16),
        (i16, i16),
        x::KeyButMask,
        bool,
    ),
}

fn drain(client: &xcb::Connection, xembed: x::Atom) -> Vec<Input> {
    let mut result = Vec::new();
    while let Some(event) = client.poll_for_event().unwrap() {
        match event {
            xcb::Event::X(x::Event::ClientMessage(event)) if event.r#type() == xembed => {
                let x::ClientMessageData::Data32(data) = event.data() else {
                    panic!("native XEmbed messages must have format32")
                };
                result.push(Input::Message(data));
            }
            xcb::Event::X(x::Event::KeyPress(event)) => result.push(Input::Key(
                false,
                event.detail(),
                event.time(),
                event.root(),
                event.event(),
                event.child(),
                (event.root_x(), event.root_y()),
                (event.event_x(), event.event_y()),
                event.state(),
                event.same_screen(),
            )),
            xcb::Event::X(x::Event::KeyRelease(event)) => result.push(Input::Key(
                true,
                event.detail(),
                event.time(),
                event.root(),
                event.event(),
                event.child(),
                (event.root_x(), event.root_y()),
                (event.event_x(), event.event_y()),
                event.state(),
                event.same_screen(),
            )),
            _ => {}
        }
    }
    result
}

fn until(container: &LinuxNativeEditorContainer, mut observed: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        container.service().unwrap();
        if observed() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "native XEmbed focus/input observation deadline"
        );
        std::thread::yield_now();
    }
}

fn send(client: &xcb::Connection, window: x::Window, atom: x::Atom, data: [u32; 5]) {
    let event = x::ClientMessageEvent::new(window, atom, x::ClientMessageData::Data32(data));
    client
        .send_and_check_request(&x::SendEvent {
            propagate: false,
            destination: x::SendEventDest::Window(window),
            event_mask: x::EventMask::NO_EVENT,
            event: &event,
        })
        .unwrap();
}

#[test]
#[ignore = "explicit authenticated X11 display; server-backed XEmbed focus and key routing"]
fn xembed_focus_proxy_preserves_activation_and_forwards_key_pairs() {
    let main = Rc::new(LinuxEditorMainThread::initialize().unwrap());
    let mut container = LinuxNativeEditorContainer::create(main, "XEmbed input", 240, 120).unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let parent = container.parent().unwrap();
        let (client, screen) = xcb::Connection::connect(None).unwrap();
        let root = client
            .get_setup()
            .roots()
            .nth(screen as usize)
            .unwrap()
            .root();
        let outside = client.generate_id();
        client
            .send_and_check_request(&x::CreateWindow {
                depth: x::COPY_FROM_PARENT as u8,
                wid: outside,
                parent: root,
                x: 0,
                y: 0,
                width: 2,
                height: 2,
                border_width: 0,
                class: x::WindowClass::InputOutput,
                visual: x::COPY_FROM_PARENT,
                value_list: &[x::Cw::EventMask(x::EventMask::PROPERTY_CHANGE)],
            })
            .unwrap();
        client
            .send_and_check_request(&x::MapWindow { window: outside })
            .unwrap();
        client
            .send_and_check_request(&x::ChangeProperty {
                mode: x::PropMode::Replace,
                window: outside,
                property: x::ATOM_WM_NAME,
                r#type: x::ATOM_STRING,
                data: b"server timestamp",
            })
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        let time = loop {
            if let Some(xcb::Event::X(x::Event::PropertyNotify(event))) =
                client.poll_for_event().unwrap()
            {
                if event.window() == outside && event.atom() == x::ATOM_WM_NAME {
                    break event.time();
                }
            }
            assert!(Instant::now() < deadline, "actual server timestamp");
        };
        let take_focus = client
            .wait_for_reply(client.send_request(&x::InternAtom {
                only_if_exists: false,
                name: b"WM_TAKE_FOCUS",
            }))
            .unwrap()
            .atom();
        let protocols = client
            .wait_for_reply(client.send_request(&x::GetProperty {
                delete: false,
                window: parent.window,
                property: parent.protocols,
                r#type: x::ATOM_ATOM,
                long_offset: 0,
                long_length: 32,
            }))
            .unwrap();
        assert!(
            protocols.value::<x::Atom>().contains(&take_focus),
            "native parent must negotiate timestamped WM_TAKE_FOCUS"
        );
        assert!(protocols.value::<x::Atom>().contains(&parent.delete_window));

        // Toolkits can attach their XEmbed root after the native toplevel has
        // already been activated. Plain X11 views must retain normal input
        // until such a root actually negotiates embedding.
        container.set_visible(true).unwrap();
        send(
            &client,
            parent.window,
            parent.protocols,
            [take_focus.resource_id(), time, 0, 0, 0],
        );
        until(&container, || {
            client
                .wait_for_reply(client.send_request(&x::GetInputFocus {}))
                .unwrap()
                .focus()
                == parent.window
        });

        let child = client.generate_id();
        client
            .send_and_check_request(&x::CreateWindow {
                depth: x::COPY_FROM_PARENT as u8,
                wid: child,
                parent: parent.window,
                x: 0,
                y: 0,
                width: 24,
                height: 12,
                border_width: 0,
                class: x::WindowClass::InputOutput,
                visual: x::COPY_FROM_PARENT,
                value_list: &[],
            })
            .unwrap();
        client
            .send_and_check_request(&x::ChangeProperty {
                mode: x::PropMode::Replace,
                window: child,
                property: parent.xembed_info,
                r#type: parent.xembed_info,
                data: &[0_u32, 1],
            })
            .unwrap();
        let mut observed = Vec::new();
        until(&container, || {
            observed.extend(drain(&client, parent.xembed));
            observed.contains(&Input::Message([0, 0, 0, parent.window.resource_id(), 0]))
                && observed
                    .iter()
                    .any(|event| matches!(event, Input::Message(data) if data[1] == 1))
        });
        let focus = client
            .wait_for_reply(client.send_request(&x::GetInputFocus {}))
            .unwrap()
            .focus();
        assert_ne!(
            focus, parent.window,
            "late XEmbed admission must move owned focus to the proxy"
        );
        assert_ne!(
            focus, child,
            "native keyboard focus stays in an owned proxy"
        );
        let tree = client
            .wait_for_reply(client.send_request(&x::QueryTree { window: focus }))
            .unwrap();
        assert_eq!(tree.parent(), parent.window);

        // Logical focus is independent of toplevel activation. This request
        // must receive a focus confirmation, not another activation message.
        drain(&client, parent.xembed);
        send(&client, parent.window, parent.xembed, [time, 3, 0, 0, 0]);
        let mut focused = Vec::new();
        until(&container, || {
            focused.extend(drain(&client, parent.xembed));
            focused
                .iter()
                .any(|event| matches!(event, Input::Message(data) if data[1] == 4))
        });
        assert!(focused
            .iter()
            .all(|event| matches!(event, Input::Message(data) if data[1] == 4)));

        let key = client.get_setup().min_keycode();
        let state = x::KeyButMask::SHIFT | x::KeyButMask::CONTROL;
        let press = x::KeyPressEvent::new(
            key,
            time,
            root,
            focus,
            x::Window::none(),
            9,
            -4,
            21,
            -18,
            state,
            true,
        );
        let release = x::KeyReleaseEvent::new(
            key,
            time,
            root,
            focus,
            x::Window::none(),
            9,
            -4,
            21,
            -18,
            state,
            true,
        );
        // Independently construct a real wire release, not the alias's press
        // constructor. SAFETY: this newly owned core event has 32 writable
        // bytes; byte zero is the protocol response type, release opcode3.
        unsafe {
            *release.as_raw().cast::<u8>() = 3;
        }
        assert_eq!(press.response_type(), 2);
        assert_eq!(release.response_type(), 3);
        let send_pair = || {
            client
                .send_and_check_request(&x::SendEvent {
                    propagate: false,
                    destination: x::SendEventDest::Window(focus),
                    event_mask: x::EventMask::KEY_PRESS,
                    event: &press,
                })
                .unwrap();
            client
                .send_and_check_request(&x::SendEvent {
                    propagate: false,
                    destination: x::SendEventDest::Window(focus),
                    event_mask: x::EventMask::KEY_RELEASE,
                    event: &release,
                })
                .unwrap();
        };
        // Source and recipient round trips delimit each negative observation;
        // no sleeps or empty nonblocking polls masquerade as delivery proof.
        let expect_no_input = || {
            parent
                .connection
                .wait_for_reply(parent.connection.send_request(&x::GetInputFocus {}))
                .unwrap();
            container.service().unwrap();
            client
                .wait_for_reply(client.send_request(&x::GetInputFocus {}))
                .unwrap();
            assert!(
                drain(&client, parent.xembed).is_empty(),
                "inadmissible input must not cross the native boundary"
            );
        };
        send_pair();
        let mut keys = Vec::new();
        until(&container, || {
            keys.extend(drain(&client, parent.xembed));
            keys.len() >= 2
        });
        assert_eq!(
            keys,
            [
                Input::Key(
                    false,
                    key,
                    time,
                    root,
                    child,
                    x::Window::none(),
                    (9, -4),
                    (21, -18),
                    state,
                    true
                ),
                Input::Key(
                    true,
                    key,
                    time,
                    root,
                    child,
                    x::Window::none(),
                    (9, -4),
                    (21, -18),
                    state,
                    true
                )
            ]
        );

        // A toolkit can hide its window while XEMBED_MAPPED still expresses
        // the previous intent. Even a queued key pair must not reach it.
        send_pair();
        client
            .send_and_check_request(&x::UnmapWindow { window: child })
            .unwrap();
        expect_no_input();
        client
            .send_and_check_request(&x::MapWindow { window: child })
            .unwrap();
        send_pair();
        let mut resumed = Vec::new();
        until(&container, || {
            resumed.extend(drain(&client, parent.xembed));
            resumed.len() >= keys.len()
        });
        assert_eq!(resumed, keys);

        client
            .send_and_check_request(&x::SetInputFocus {
                revert_to: x::InputFocus::PointerRoot,
                focus: outside,
                time,
            })
            .unwrap();
        let mut deactivated = Vec::new();
        until(&container, || {
            deactivated.extend(drain(&client, parent.xembed));
            deactivated
                .iter()
                .any(|event| matches!(event, Input::Message(data) if data[1] == 2))
        });
        assert!(
            deactivated
                .iter()
                .all(|event| matches!(event, Input::Message(data) if data[1] == 2)),
            "activation loss cannot clear logical focus"
        );
        send(&client, parent.window, parent.xembed, [time, 3, 0, 0, 0]);
        let mut inactive_focus = Vec::new();
        until(&container, || {
            inactive_focus.extend(drain(&client, parent.xembed));
            !inactive_focus.is_empty()
        });
        assert!(inactive_focus
            .iter()
            .all(|event| matches!(event, Input::Message(data) if data[1] == 4)));
        assert_eq!(
            client
                .wait_for_reply(client.send_request(&x::GetInputFocus {}))
                .unwrap()
                .focus(),
            outside,
            "a client focus request cannot steal global activation"
        );
        send_pair();
        expect_no_input();
        for data in [[time, 3, 1, 0, 0], [time, 3, 0, 1, 0], [time, 99, 0, 0, 0]] {
            send(&client, parent.window, parent.xembed, data);
            expect_no_input();
        }
        send(
            &client,
            parent.window,
            parent.protocols,
            [take_focus.resource_id(), x::CURRENT_TIME, 0, 0, 0],
        );
        expect_no_input();
        assert_eq!(
            client
                .wait_for_reply(client.send_request(&x::GetInputFocus {}))
                .unwrap()
                .focus(),
            outside
        );
        for (request, detail) in [(6, 1), (7, 2)] {
            send(
                &client,
                parent.window,
                parent.xembed,
                [time, request, 0, 0, 0],
            );
            let mut traversal = Vec::new();
            until(&container, || {
                traversal.extend(drain(&client, parent.xembed));
                !traversal.is_empty()
            });
            assert_eq!(traversal, [Input::Message([time, 4, detail, 0, 0])]);
        }
        client
            .send_and_check_request(&x::ChangeProperty {
                mode: x::PropMode::Replace,
                window: child,
                property: parent.xembed_info,
                r#type: parent.xembed_info,
                data: &[0_u32, 0],
            })
            .unwrap();
        let mut hidden = Vec::new();
        until(&container, || {
            hidden.extend(drain(&client, parent.xembed));
            !hidden.is_empty()
        });
        assert_eq!(hidden, [Input::Message([0, 5, 0, 0, 0])]);
        send(
            &client,
            parent.window,
            parent.protocols,
            [take_focus.resource_id(), time, 0, 0, 0],
        );
        let mut reactivated = Vec::new();
        until(&container, || {
            reactivated.extend(drain(&client, parent.xembed));
            !reactivated.is_empty()
        });
        assert_eq!(reactivated, [Input::Message([time, 1, 0, 0, 0])]);
        send_pair();
        expect_no_input();
        client
            .send_and_check_request(&x::ChangeProperty {
                mode: x::PropMode::Replace,
                window: child,
                property: parent.xembed_info,
                r#type: parent.xembed_info,
                data: &[0_u32, 1],
            })
            .unwrap();
        let mut remapped = Vec::new();
        until(&container, || {
            remapped.extend(drain(&client, parent.xembed));
            !remapped.is_empty()
        });
        assert_eq!(remapped, [Input::Message([0, 4, 0, 0, 0])]);
        client
            .send_and_check_request(&x::ReparentWindow {
                window: child,
                parent: root,
                x: 0,
                y: 0,
            })
            .unwrap();
        send_pair();
        expect_no_input();
        // Queue an attachment while the cached owner is still active, then
        // activate another window before the native service consumes it.
        let late = client.generate_id();
        client
            .send_and_check_request(&x::CreateWindow {
                depth: x::COPY_FROM_PARENT as u8,
                wid: late,
                parent: parent.window,
                x: 0,
                y: 0,
                width: 24,
                height: 12,
                border_width: 0,
                class: x::WindowClass::InputOutput,
                visual: x::COPY_FROM_PARENT,
                value_list: &[],
            })
            .unwrap();
        client
            .send_and_check_request(&x::ChangeProperty {
                mode: x::PropMode::Replace,
                window: late,
                property: parent.xembed_info,
                r#type: parent.xembed_info,
                data: &[0_u32, 1],
            })
            .unwrap();
        client
            .send_and_check_request(&x::SetInputFocus {
                revert_to: x::InputFocus::PointerRoot,
                focus: outside,
                time,
            })
            .unwrap();
        let mut late_messages = Vec::new();
        until(&container, || {
            late_messages.extend(drain(&client, parent.xembed));
            late_messages
                .iter()
                .any(|event| matches!(event, Input::Message(data) if data[1] == 0))
        });
        assert!(
            late_messages
                .iter()
                .all(|event| !matches!(event, Input::Message(data) if data[1] == 1)),
            "stale cached activation cannot authorize an attachment"
        );
        assert_eq!(
            client
                .wait_for_reply(client.send_request(&x::GetInputFocus {}))
                .unwrap()
                .focus(),
            outside
        );
        client
            .send_and_check_request(&x::DestroyWindow { window: late })
            .unwrap();
        client
            .send_and_check_request(&x::DestroyWindow { window: child })
            .unwrap();
        container.service().unwrap();
        client
            .send_and_check_request(&x::DestroyWindow { window: outside })
            .unwrap();
    }));
    container.destroy().unwrap();
    if let Err(error) = result {
        std::panic::resume_unwind(error);
    }
}
