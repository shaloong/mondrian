//! XEmbed input stays on the existing container's control thread and connection.
//! Activation is an X focus fact; logical widget focus is independent of it.
use super::{X11Parent, MAX_EVENTS_PER_TURN};
use xcb::{x, Raw, Xid};

impl X11Parent {
    pub(super) fn forget_child(&self, window: x::Window) {
        self.embedded.borrow_mut().retain(|child| *child != window);
        if self.focused.get() == Some(window) {
            self.focused.set(None);
        }
    }

    pub(super) fn send_input<E: xcb::BaseEvent>(
        &self,
        window: x::Window,
        event: &E,
    ) -> xcb::Result<()> {
        if !self.embedded.borrow().contains(&window) {
            return Ok(());
        }
        let result = (|| {
            let tree = self
                .connection
                .wait_for_reply(self.connection.send_request(&x::QueryTree { window }))?;
            if tree.parent() != self.window {
                self.forget_child(window);
                return Ok(());
            }
            self.connection.send_and_check_request(&x::SendEvent {
                propagate: false,
                destination: x::SendEventDest::Window(window),
                event_mask: x::EventMask::NO_EVENT,
                event,
            })?;
            Ok(())
        })();
        match result {
            Err(xcb::Error::Protocol(xcb::ProtocolError::X(x::Error::Window(_), _))) => {
                self.forget_child(window);
                Ok(())
            }
            other => other,
        }
    }

    pub(super) fn send_xembed(
        &self,
        window: x::Window,
        time: x::Timestamp,
        opcode: u32,
        detail: u32,
    ) -> xcb::Result<()> {
        let event = x::ClientMessageEvent::new(
            window,
            self.xembed,
            x::ClientMessageData::Data32([time, opcode, detail, 0, 0]),
        );
        self.send_input(window, &event)
    }

    pub(super) fn focus_child(
        &self,
        window: x::Window,
        time: x::Timestamp,
        detail: u32,
    ) -> xcb::Result<()> {
        if let Some(old) = self.focused.get().filter(|old| *old != window) {
            self.send_xembed(old, time, 5, 0)?;
            self.focused.set(None);
        }
        self.send_xembed(window, time, 4, detail)?;
        if self.embedded.borrow().contains(&window) {
            self.focused.set(Some(window));
        }
        Ok(())
    }

    pub(super) fn take_keyboard_focus(&self, time: x::Timestamp) -> xcb::Result<()> {
        // A real WM_TAKE_FOCUS supplies server time. CurrentTime would let an
        // obsolete activation race steal focus from a newer user interaction.
        if time == x::CURRENT_TIME {
            return Ok(());
        }
        self.activation_time.set(time);
        let focus = if self.embedded.borrow().is_empty() {
            self.window
        } else {
            self.focus_proxy
        };
        self.connection.send_and_check_request(&x::SetInputFocus {
            revert_to: x::InputFocus::Parent,
            focus,
            time,
        })?;
        self.refresh_activation(time)
    }

    pub(super) fn ensure_keyboard_proxy(&self, time: x::Timestamp) -> xcb::Result<()> {
        if time == x::CURRENT_TIME {
            return Ok(());
        }
        // Late toolkits must switch an already active plain parent to its
        // proxy. Re-prove activation now; an old queued embed/focus request
        // cannot reclaim keyboard focus from another application. X also
        // rejects an obsolete timestamp racing a newer activation.
        self.refresh_activation(time)?;
        if self.active.get() {
            self.connection.send_and_check_request(&x::SetInputFocus {
                revert_to: x::InputFocus::Parent,
                focus: self.focus_proxy,
                time,
            })?;
            self.refresh_activation(time)?;
        }
        Ok(())
    }

    pub(super) fn refresh_activation(&self, time: x::Timestamp) -> xcb::Result<()> {
        let mut focus = self
            .connection
            .wait_for_reply(self.connection.send_request(&x::GetInputFocus {}))?
            .focus();
        let mut active = false;
        // The input owner must be proved within a bounded native service turn.
        // Unknown/deeper ancestry cannot grant keyboard forwarding authority.
        for _ in 0..MAX_EVENTS_PER_TURN {
            if focus == self.window || focus == self.focus_proxy {
                active = true;
                break;
            }
            if focus.resource_id() <= 1 {
                break;
            }
            match self.connection.wait_for_reply(
                self.connection
                    .send_request(&x::QueryTree { window: focus }),
            ) {
                Ok(tree) if tree.parent() != focus => focus = tree.parent(),
                Ok(_) => break,
                Err(xcb::Error::Protocol(xcb::ProtocolError::X(x::Error::Window(_), _))) => break,
                Err(error) => return Err(error),
            }
        }
        if self.active.replace(active) != active {
            // No borrow is held over foreign-window requests or retirement.
            let clients = self.embedded.borrow().clone();
            for client in clients {
                self.send_xembed(client, time, if active { 1 } else { 2 }, 0)?;
            }
        }
        Ok(())
    }

    fn mapped_child(&self, window: x::Window) -> xcb::Result<bool> {
        let result = (|| {
            let tree = self
                .connection
                .wait_for_reply(self.connection.send_request(&x::QueryTree { window }))?;
            if tree.parent() != self.window {
                return Ok(false);
            }
            let info = self
                .connection
                .wait_for_reply(self.connection.send_request(&x::GetProperty {
                    delete: false,
                    window,
                    property: self.xembed_info,
                    r#type: self.xembed_info,
                    long_offset: 0,
                    long_length: 2,
                }))?;
            Ok(info.r#type() == self.xembed_info
                && info.format() == 32
                && info.bytes_after() == 0
                && info.value::<u32>().len() == 2
                && info.value::<u32>()[1] & 1 != 0)
        })();
        match result {
            Err(xcb::Error::Protocol(xcb::ProtocolError::X(x::Error::Window(_), _))) => {
                self.forget_child(window);
                Ok(false)
            }
            other => other,
        }
    }

    pub(super) fn handle_focus_request(&self, data: [u32; 5]) -> xcb::Result<()> {
        // The v0 request has no detail/data words. Unknown opcodes and malformed
        // requests cannot acquire focus or activate another application window.
        if data[2..] != [0, 0, 0] || !matches!(data[1], 3 | 6 | 7) {
            return Ok(());
        }
        let clients = self.embedded.borrow().clone();
        let mut mapped = Vec::new();
        for client in clients {
            if self.mapped_child(client)? {
                mapped.push(client);
            }
        }
        if mapped.is_empty() {
            return Ok(());
        }
        let current = self
            .focused
            .get()
            .and_then(|current| mapped.iter().position(|c| *c == current));
        let index = match (data[1], current) {
            (6, Some(index)) => (index + 1) % mapped.len(),
            (7, Some(index)) => (index + mapped.len() - 1) % mapped.len(),
            (7, None) => mapped.len() - 1,
            (_, Some(index)) => index,
            _ => 0,
        };
        let detail = match data[1] {
            6 => 1,
            7 => 2,
            _ => 0,
        };
        self.focus_child(mapped[index], data[0], detail)?;
        self.ensure_keyboard_proxy(data[0])
    }

    fn key_target(&self) -> xcb::Result<Option<x::Window>> {
        self.refresh_activation(x::CURRENT_TIME)?;
        if let Some(window) = self.focused.get().filter(|_| self.active.get()) {
            // XEMBED_MAPPED is a request. The client or an ancestor may
            // already be unmapped while the proxy still owns keyboard focus.
            // Pipeline the independent lookup with the existing child checks
            // and consume both replies even if the client disappears.
            let attributes = self
                .connection
                .send_request(&x::GetWindowAttributes { window });
            let mapped = self.mapped_child(window);
            let viewable = match self.connection.wait_for_reply(attributes) {
                Ok(reply) => reply.map_state() == x::MapState::Viewable,
                Err(xcb::Error::Protocol(xcb::ProtocolError::X(x::Error::Window(_), _))) => {
                    self.forget_child(window);
                    false
                }
                Err(error) => return Err(error),
            };
            if mapped? && viewable {
                return Ok(Some(window));
            }
        }
        Ok(None)
    }

    pub(super) fn forward_key(&self, event: x::KeyPressEvent) -> xcb::Result<()> {
        let Some(child) = self.key_target()? else {
            return Ok(());
        };
        // xcb aliases KeyReleaseEvent to KeyPressEvent: both constructors emit
        // the press opcode. Retarget the actual owned event without rebuilding
        // or allocating. SAFETY: the caller transfers an admitted core key
        // event, whose XCB-owned writable buffer has at least32 bytes. The core
        // protocol's EVENT window occupies bytes12..16 (also xcb's event()
        // getter). Only this u32 changes; type, flags and all input facts stay.
        unsafe {
            event
                .as_raw()
                .cast::<u8>()
                .add(12)
                .cast::<u32>()
                .write_unaligned(child.resource_id());
        }
        self.send_input(child, &event)
    }
}
