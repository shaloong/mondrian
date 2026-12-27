//! Native GUI evidence and real X-server input on the lab's private display.

use super::GuiTextSelection;
use std::time::Instant;
use xcb::{x, xtest, Xid};

pub struct Probe {
    connection: xcb::Connection,
    root: x::Window,
    title: x::Atom,
    utf8: x::Atom,
    protocols: x::Atom,
    delete: x::Atom,
    xembed: x::Atom,
    clients: x::Atom,
}

impl Probe {
    pub fn connect() -> Self {
        let (connection, screen) = xcb::Connection::connect(None).expect("explicit X11 display");
        let root = connection.get_setup().roots().nth(screen as usize).unwrap().root();
        let atom = |name: &[u8]| {
            connection
                .wait_for_reply(
                    connection.send_request(&x::InternAtom { only_if_exists: false, name }),
                )
                .unwrap()
                .atom()
        };
        let title = atom(b"_NET_WM_NAME");
        let utf8 = atom(b"UTF8_STRING");
        let protocols = atom(b"WM_PROTOCOLS");
        let delete = atom(b"WM_DELETE_WINDOW");
        let xembed = atom(b"_XEMBED_INFO");
        let clients = atom(b"_NET_CLIENT_LIST");
        Self {
            connection,
            root,
            title,
            utf8,
            protocols,
            delete,
            xembed,
            clients,
        }
    }

    pub fn find(&self, title: &str) -> Option<x::Window> {
        // A real WM reparents clients into its own frame windows. Bare Xvfb
        // has no client-list property, so retain its direct-root observation.
        let managed = self
            .connection
            .wait_for_reply(self.connection.send_request(&x::GetProperty {
                delete: false,
                window: self.root,
                property: self.clients,
                r#type: x::ATOM_WINDOW,
                long_offset: 0,
                long_length: 128,
            }))
            .expect("working X11 client list");
        assert_eq!(managed.bytes_after(), 0, "bounded native lab clients");
        let clients = if managed.format() == 32 {
            managed.value::<x::Window>().to_vec()
        } else {
            assert_eq!(managed.format(), 0, "absent or correctly typed client list");
            self.connection
                .wait_for_reply(self.connection.send_request(&x::QueryTree { window: self.root }))
                .unwrap()
                .children()
                .to_vec()
        };
        clients.iter().copied().find(|window| {
            let property =
                self.connection.wait_for_reply(self.connection.send_request(&x::GetProperty {
                    delete: false,
                    window: *window,
                    property: self.title,
                    r#type: self.utf8,
                    long_offset: 0,
                    long_length: 1024,
                }));
            match property {
                Ok(reply) => reply.format() == 8 && reply.value::<u8>() == title.as_bytes(),
                Err(xcb::Error::Protocol(xcb::ProtocolError::X(x::Error::Window(_), _))) => {
                    // BadWindow confirms this stale list/tree entry. A
                    // working root reply distinguishes it from I/O failure.
                    self.connection
                        .wait_for_reply(
                            self.connection.send_request(&x::QueryTree { window: self.root }),
                        )
                        .expect("working X11 server after property race");
                    false
                }
                Err(error) => panic!("native client property request failed: {error:?}"),
            }
        })
    }

    pub fn size(&self, window: x::Window) -> (u32, u32) {
        let geometry = self
            .connection
            .wait_for_reply(
                self.connection
                    .send_request(&x::GetGeometry { drawable: x::Drawable::Window(window) }),
            )
            .expect("live native parent geometry");
        (u32::from(geometry.width()), u32::from(geometry.height()))
    }

    fn readback(&self, window: x::Window) -> (u32, u32, x::GetImageReply) {
        let (width, height) = self.size(window);
        assert!(u64::from(width) * u64::from(height) <= 4 * 1024 * 1024);
        let image = self
            .connection
            .wait_for_reply(self.connection.send_request(&x::GetImage {
                format: x::ImageFormat::ZPixmap,
                drawable: x::Drawable::Window(window),
                x: 0,
                y: 0,
                width: width.try_into().unwrap(),
                height: height.try_into().unwrap(),
                plane_mask: u32::MAX,
            }))
            .expect("native client readback");
        (width, height, image)
    }

    pub fn input_failure_context(&self, window: x::Window) -> String {
        let focus = self
            .connection
            .wait_for_reply(self.connection.send_request(&x::GetInputFocus {}))
            .unwrap()
            .focus();
        if let Some(path) = std::env::var_os("MONDRIAN_GUI_FAILURE_CAPTURE") {
            let path = std::path::PathBuf::from(path);
            let (width, height, image) = self.readback(window);
            let setup = self.connection.get_setup();
            let format =
                setup.pixmap_formats().iter().find(|f| f.depth() == image.depth()).unwrap();
            std::fs::write(path.with_extension("raw"), image.data()).unwrap();
            std::fs::write(
                path.with_extension("json"),
                serde_json::to_vec(&serde_json::json!({
                    "width": width, "height": height, "depth": image.depth(),
                    "bits": format.bits_per_pixel(), "scanline_pad": format.scanline_pad(),
                    "little_endian": setup.image_byte_order() == x::ImageOrder::LsbFirst,
                }))
                .unwrap(),
            )
            .unwrap();
        }
        format!(
            "input_focus={focus:?}, windows={:?}",
            self.describe_windows()
        )
    }

    pub fn owns_keyboard_focus(&self, window: x::Window) -> bool {
        let mut focused = self
            .connection
            .wait_for_reply(self.connection.send_request(&x::GetInputFocus {}))
            .unwrap()
            .focus();
        for _ in 0..64 {
            if focused == window {
                return true;
            }
            if focused == self.root || focused.resource_id() <= 1 {
                return false;
            }
            focused = self
                .connection
                .wait_for_reply(self.connection.send_request(&x::QueryTree { window: focused }))
                .expect("live keyboard focus ancestry")
                .parent();
        }
        panic!("bounded private keyboard focus ancestry");
    }

    pub fn replace_field_text(
        &self,
        window: x::Window,
        point: (i16, i16),
        text: &str,
        selection: GuiTextSelection,
        deadline: Instant,
        mut service_editor: impl FnMut(),
    ) {
        let version = self
            .connection
            .wait_for_reply(
                self.connection
                    .send_request(&xtest::GetVersion { major_version: 2, minor_version: 2 }),
            )
            .expect("private X server with XTEST input support");
        assert_eq!(version.major_version(), 2);
        assert!(version.minor_version() >= 2);
        assert!(
            !text.is_empty()
                && text.len() <= 32
                && text.bytes().all(|b| b.is_ascii_digit() || b == b'-' || b == b'.')
        );
        let root_point = self
            .connection
            .wait_for_reply(self.connection.send_request(&x::TranslateCoordinates {
                src_window: window,
                dst_window: self.root,
                src_x: point.0,
                src_y: point.1,
            }))
            .unwrap();
        assert!(root_point.same_screen());
        let setup = self.connection.get_setup();
        let first = setup.min_keycode();
        let count = u8::try_from(u16::from(setup.max_keycode()) - u16::from(first) + 1).unwrap();
        let mapping = self
            .connection
            .wait_for_reply(
                self.connection
                    .send_request(&x::GetKeyboardMapping { first_keycode: first, count }),
            )
            .unwrap();
        let keycode = |symbol: u32| {
            let index = mapping
                .keysyms()
                .chunks_exact(usize::from(mapping.keysyms_per_keycode()))
                .position(|row| row[0] == symbol)
                .expect("requested unshifted symbol in actual server keymap");
            first.checked_add(u8::try_from(index).unwrap()).unwrap()
        };
        // X11 core protocol event opcodes; these are wire identities, not UI defaults.
        const KEY_DOWN: u8 = 2;
        const KEY_UP: u8 = 3;
        const BUTTON_DOWN: u8 = 4;
        const BUTTON_UP: u8 = 5;
        const MOTION: u8 = 6;
        let mut cookies = Vec::new();
        let event = |kind, detail| {
            self.connection.send_request_checked(&xtest::FakeInput {
                r#type: kind,
                detail,
                time: 0,
                root: self.root,
                root_x: root_point.dst_x(),
                root_y: root_point.dst_y(),
                deviceid: 0,
            })
        };
        let pointer = || {
            self.connection
                .wait_for_reply(
                    self.connection.send_request(&x::QueryPointer { window: self.root }),
                )
                .expect("private pointer state")
        };
        self.connection
            .check_request(event(MOTION, 0))
            .expect("private pointer motion accepted");
        loop {
            let reply = pointer();
            if (reply.root_x(), reply.root_y()) == (root_point.dst_x(), root_point.dst_y()) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "pointer must reach the edit field"
            );
            std::thread::yield_now();
        }
        // Observe only the edit field. A meter elsewhere in the editor is
        // not evidence that the plugin has processed our click.
        let field = || {
            self.connection
                .wait_for_reply(self.connection.send_request(&x::GetImage {
                    format: x::ImageFormat::ZPixmap,
                    drawable: x::Drawable::Window(window),
                    x: point.0 - 7,
                    y: point.1 - 4,
                    width: 15,
                    height: 9,
                    plane_mask: u32::MAX,
                }))
                .expect("read the centre of the editable field")
        };
        let before_click = field();
        // A real double-click enters the foreign editable label. The WM and
        // plugin retain focus policy; the lab never calls SetInputFocus. Check
        // both transitions before injecting the next event. XTEST request
        // acceptance alone can leave a press pending when the keys are sent.
        for _ in 0..2 {
            for (kind, pressed) in [(BUTTON_DOWN, true), (BUTTON_UP, false)] {
                self.connection
                    .check_request(event(kind, 1))
                    .expect("private mouse input accepted");
                while pointer().mask().contains(x::KeyButMask::BUTTON1) != pressed {
                    assert!(
                        Instant::now() < deadline,
                        "pointer button must complete its transition"
                    );
                    std::thread::yield_now();
                }
            }
        }
        // A server-side button transition does not prove the plugin has
        // entered text editing. Wait for a repaint inside the same deadline.
        loop {
            service_editor();
            assert!(
                Instant::now() < deadline,
                "edit field did not react to double-click"
            );
            if field().data() != before_click.data() {
                break;
            }
            std::thread::yield_now();
        }
        match selection {
            GuiTextSelection::ControlA => {
                let control = keycode(0xffe3); // XK_Control_L
                cookies.push(event(KEY_DOWN, control));
                cookies.push(event(KEY_DOWN, keycode(u32::from(b'a'))));
                cookies.push(event(KEY_UP, keycode(u32::from(b'a'))));
                cookies.push(event(KEY_UP, control));
            }
            GuiTextSelection::HomeShiftEnd => {
                let home = keycode(0xff50); // XK_Home
                let end = keycode(0xff57); // XK_End
                let shift = keycode(0xffe1); // XK_Shift_L
                cookies.push(event(KEY_DOWN, home));
                cookies.push(event(KEY_UP, home));
                cookies.push(event(KEY_DOWN, shift));
                cookies.push(event(KEY_DOWN, end));
                cookies.push(event(KEY_UP, end));
                cookies.push(event(KEY_UP, shift));
            }
        }
        for symbol in text.bytes() {
            cookies.push(event(KEY_DOWN, keycode(u32::from(symbol))));
            cookies.push(event(KEY_UP, keycode(u32::from(symbol))));
        }
        let enter = keycode(0xff0d); // XK_Return
        cookies.push(event(KEY_DOWN, enter));
        cookies.push(event(KEY_UP, enter));
        self.connection.flush().unwrap();
        for cookie in cookies {
            self.connection
                .check_request(cookie)
                .expect("real private X-server input accepted");
        }
    }

    pub fn describe_windows(&self) -> Vec<String> {
        let mut pending = vec![self.root];
        let mut descriptions = Vec::new();
        while let Some(window) = pending.pop() {
            assert!(descriptions.len() < 128, "bounded native lab window tree");
            let tree = self
                .connection
                .wait_for_reply(self.connection.send_request(&x::QueryTree { window }))
                .unwrap();
            let attributes = self
                .connection
                .wait_for_reply(self.connection.send_request(&x::GetWindowAttributes { window }))
                .unwrap();
            let info = self
                .connection
                .wait_for_reply(self.connection.send_request(&x::GetProperty {
                    delete: false,
                    window,
                    property: self.xembed,
                    r#type: self.xembed,
                    long_offset: 0,
                    long_length: 2,
                }))
                .expect("working X11 property query during failure attribution");
            let xembed = (info.format() == 32).then(|| info.value::<u32>().to_vec());
            descriptions.push(format!(
                "{:#x}: {:?}, {:?}, children {:?}, xembed {xembed:?}",
                window.resource_id(),
                self.size(window),
                attributes.map_state(),
                tree.children()
            ));
            pending.extend_from_slice(tree.children());
        }
        descriptions
    }

    pub fn foreign_view_is_painted(&self, window: x::Window) -> bool {
        let tree = self
            .connection
            .wait_for_reply(self.connection.send_request(&x::QueryTree { window }))
            .expect("live actual parent");
        if tree.children().is_empty() {
            return false;
        }
        let attributes = self
            .connection
            .wait_for_reply(self.connection.send_request(&x::GetWindowAttributes { window }))
            .unwrap();
        if attributes.map_state() != x::MapState::Viewable {
            return false;
        }
        let (width, height, image) = self.readback(window);
        let setup = self.connection.get_setup();
        let format = setup.pixmap_formats().iter().find(|f| f.depth() == image.depth()).unwrap();
        let bits = usize::from(format.bits_per_pixel());
        assert!(bits > 0 && bits <= 32 && bits.is_multiple_of(8));
        let pad = usize::from(format.scanline_pad());
        assert!(pad > 0 && pad.is_multiple_of(8) && usize::from(image.depth()) <= bits);
        let stride = (width as usize * bits).div_ceil(pad) * pad / 8;
        assert_eq!(image.data().len(), stride * height as usize);
        let little = setup.image_byte_order() == x::ImageOrder::LsbFirst;
        let mask = (1_u64 << image.depth()) - 1;
        let mut first = None;
        for row in image.data().chunks_exact(stride) {
            for pixel in row[..width as usize * bits / 8].chunks_exact(bits / 8) {
                let mut value = 0_u64;
                for (index, byte) in pixel.iter().enumerate() {
                    let shift = if little {
                        index
                    } else {
                        pixel.len() - index - 1
                    };
                    value |= u64::from(*byte) << (shift * 8);
                }
                let value = value & mask;
                if *first.get_or_insert(value) != value {
                    return true;
                }
            }
        }
        false
    }

    pub fn foreign_view_fills_parent(&self, window: x::Window) -> bool {
        let size = self.size(window);
        let tree = self
            .connection
            .wait_for_reply(self.connection.send_request(&x::QueryTree { window }))
            .expect("live actual parent");
        tree.children().iter().any(|child| {
            let geometry = self
                .connection
                .wait_for_reply(
                    self.connection
                        .send_request(&x::GetGeometry { drawable: x::Drawable::Window(*child) }),
                )
                .expect("actual foreign child geometry");
            let attributes = self
                .connection
                .wait_for_reply(
                    self.connection.send_request(&x::GetWindowAttributes { window: *child }),
                )
                .expect("actual foreign child visibility");
            attributes.map_state() == x::MapState::Viewable
                && geometry.x() == 0
                && geometry.y() == 0
                && (u32::from(geometry.width()), u32::from(geometry.height())) == size
        })
    }

    pub fn request_resize(&self, window: x::Window, width: u32, height: u32) {
        self.connection
            .send_and_check_request(&x::ConfigureWindow {
                window,
                value_list: &[
                    x::ConfigWindow::Width(width),
                    x::ConfigWindow::Height(height),
                ],
            })
            .unwrap();
    }

    pub fn request_close(&self, window: x::Window) {
        let event = x::ClientMessageEvent::new(
            window,
            self.protocols,
            x::ClientMessageData::Data32([self.delete.resource_id(), 0, 0, 0, 0]),
        );
        self.connection
            .send_and_check_request(&x::SendEvent {
                propagate: false,
                destination: x::SendEventDest::Window(window),
                event_mask: x::EventMask::NO_EVENT,
                event: &event,
            })
            .unwrap();
    }
}
