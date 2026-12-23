//! Captured numeric drag handles reuse the typed value model and ValueEdit
//! transaction boundaries, independent of editable text selection.
use super::*;
use mondrian_ui_core::widget::CursorRequest;

#[derive(Clone, Copy)]
pub(super) struct NumericDrag<T> {
    gesture: mondrian_core::AuthoringGestureId,
    origin: T,
    pointer_origin: f32,
}

impl<T: NumberInputValue> NumberInput<T> {
    pub(super) fn dispatch_edit(&self, phase: ValueEdit, value: T, ctx: &mut EventContext) {
        if let Some(factory) = &self.on_edit
            && let Some(action) = factory(phase, value)
        {
            (ctx.dispatch)(action);
        }
    }

    fn begin_drag(&mut self, position: Point, ctx: &mut EventContext) {
        if !self.input.is_focused() {
            self.input.event(&UiEvent::focus_gained_pointer(), ctx);
            self.focused = true;
            self.focus_visible = false;
        }
        self.commit_pending_input(ctx);
        let origin = self.model.committed_value();
        let gesture = mondrian_core::AuthoringGestureId::new();
        self.drag = Some(NumericDrag { gesture, origin, pointer_origin: position.x });
        ctx.request_pointer_capture(self.id());
        ctx.set_cursor(CursorRequest::EwResize);
        self.dispatch_edit(ValueEdit::Begin(gesture), origin, ctx);
        ctx.request_repaint();
    }

    fn update_drag(&mut self, position: Point, modifiers: Modifiers, ctx: &mut EventContext) {
        let Some(drag) = self.drag else {
            return;
        };
        // Relative horizontal motion has a value-scale meaning even at an
        // edge of the viewport. It never projects through a hard-range ratio.
        let steps = ((position.x - drag.pointer_origin) / 3.0).round();
        let increment = self.model.keyboard_step(modifiers).scale(steps.abs() as u32);
        let proposed = drag.origin.offset(increment, steps >= 0.0);
        if let Some(update) = self.model.set_from_model(proposed) {
            self.input.set_text(update.text);
            self.dispatch_edit(ValueEdit::Update(drag.gesture), update.value, ctx);
            ctx.request_repaint();
        }
        ctx.set_cursor(CursorRequest::EwResize);
    }

    fn end_drag(&mut self, cancel: bool, ctx: &mut EventContext) {
        let Some(drag) = self.drag.take() else {
            return;
        };
        let phase = if cancel {
            if let Some(update) = self.model.set_from_model(drag.origin) {
                self.input.set_text(update.text);
            }
            ValueEdit::Cancel(drag.gesture)
        } else {
            ValueEdit::Finish(drag.gesture)
        };
        self.dispatch_edit(phase, self.model.committed_value(), ctx);
        ctx.release_pointer_capture(self.id());
        ctx.request_repaint();
    }

    pub(super) fn route_drag_event(
        &mut self,
        event: &UiEvent,
        ctx: &mut EventContext,
    ) -> Option<EventResult> {
        if self.drag.is_some() {
            match event {
                UiEvent::MouseMove { position, modifiers } => {
                    self.update_drag(*position, *modifiers, ctx)
                }
                UiEvent::MouseUp { position, button: MouseButton::Left, modifiers } => {
                    self.update_drag(*position, *modifiers, ctx);
                    self.end_drag(false, ctx);
                }
                UiEvent::KeyDown { key: KeyCode::Escape, .. } => self.end_drag(true, ctx),
                UiEvent::FocusLost => {
                    self.end_drag(false, ctx);
                    // Finish the text/focus session through the normal path below.
                    return None;
                }
                _ => return Some(EventResult::Handled),
            }
            return Some(EventResult::Handled);
        }
        match event {
            UiEvent::MouseDown { position, button: MouseButton::Left, .. }
                if self.drag_handle_contains(*position) =>
            {
                self.begin_drag(*position, ctx);
                return Some(EventResult::Handled);
            }
            UiEvent::MouseMove { position, .. } if self.drag_handle_contains(*position) => {
                ctx.set_cursor(CursorRequest::EwResize);
                return Some(EventResult::Handled);
            }
            _ => {}
        }
        None
    }
}
