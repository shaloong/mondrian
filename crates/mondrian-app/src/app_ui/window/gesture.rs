//! Translate physical gestures once, before the normal pointer capture and overlay router.
//! A contact has one owner: lifting after a scroll or pinch never activates a control.

use std::time::{Duration, Instant};

use super::UiWindowCoordinates;
use mondrian_ui_core::tree::{WidgetTree, WidgetTreeView};
use mondrian_ui_core::types::{Modifiers, MouseButton, Point, UiEvent};
use mondrian_ui_core::widget::{TouchDrag, Widget};
use mondrian_ui_events::hit_test::hit_test_path;
use winit::event::{TouchPhase, WindowEvent};

const SLOP: f32 = 7.0;
const HOLD: Duration = Duration::from_millis(500);
const DRAG_DELAY: Duration = Duration::from_millis(240);

fn intent(root: &mut dyn Widget, point: Point) -> TouchDrag {
    let tree = WidgetTreeView::new(root);
    let path = hit_test_path(&tree, point);
    for id in path.into_iter().rev() {
        if let Some(widget) = tree.get(id) {
            if widget.overlay_hit_test(point) {
                return TouchDrag::Scroll;
            }
            let drag = widget.touch_drag(point);
            if drag != TouchDrag::Inherit {
                return drag;
            }
        }
    }
    TouchDrag::Direct
}

#[derive(Clone, Copy, PartialEq)]
enum PairStage {
    FirstSample,
    Decide,
    Pan,
    Zoom,
}

#[derive(Clone, Copy, Default)]
enum Motion {
    #[default]
    Idle,
    Pending(Instant),
    Drag,
    Scroll {
        horizontal: bool,
    },
    Pair {
        span: f32,
        stage: PairStage,
    },
    Consumed,
}

pub(super) struct GestureInput {
    contacts: Vec<(u64, Point)>,
    origin: Point,
    anchor: Point,
    policy: TouchDrag,
    motion: Motion,
    modifiers: Modifiers,
    last_touch: Option<(Point, Instant)>,
}

impl Default for GestureInput {
    fn default() -> Self {
        Self {
            contacts: Vec::new(),
            origin: Point::ZERO,
            anchor: Point::ZERO,
            policy: TouchDrag::Inherit,
            motion: Motion::Idle,
            modifiers: Modifiers::none(),
            last_touch: None,
        }
    }
}

fn distance(a: Point, b: Point) -> f32 {
    (a.x - b.x).hypot(a.y - b.y)
}

fn midpoint(a: Point, b: Point) -> Point {
    Point::new((a.x + b.x) * 0.5, (a.y + b.y) * 0.5)
}

fn click(position: Point, button: MouseButton, modifiers: Modifiers) -> Vec<UiEvent> {
    vec![
        UiEvent::MouseMove { position, modifiers },
        UiEvent::MouseDown { position, button, modifiers },
        UiEvent::MouseUp { position, button, modifiers },
    ]
}

/// The router already uses Shift-wheel for horizontal scroll. Keep fractional
/// deltas and discard the smaller jitter axis rather than emitting two edits.
fn scroll(position: Point, dx: f32, dy: f32, mut modifiers: Modifiers) -> Option<UiEvent> {
    if !dx.is_finite() || !dy.is_finite() || (dx == 0.0 && dy == 0.0) {
        return None;
    }
    let horizontal = dx.abs() > dy.abs();
    if horizontal && (modifiers.ctrl || modifiers.meta) {
        return None;
    }
    modifiers.shift |= horizontal;
    Some(UiEvent::MouseWheel {
        delta: if horizontal { dx } else { dy },
        position,
        modifiers,
    })
}

fn pinch(position: Point, ratio: f32) -> Option<UiEvent> {
    if !ratio.is_finite() || ratio <= 0.0 || ratio == 1.0 {
        return None;
    }
    Some(UiEvent::MouseWheel {
        delta: -100.0 * ratio.ln().clamp(-1.0, 1.0),
        position,
        modifiers: Modifiers::ctrl(),
    })
}

impl GestureInput {
    pub(super) fn translate(
        &mut self,
        event: &WindowEvent,
        coordinates: UiWindowCoordinates,
        cursor: Point,
        modifiers: Modifiers,
        root: &mut dyn Widget,
    ) -> Vec<UiEvent> {
        match event {
            WindowEvent::Touch(touch) => {
                let position = coordinates.point(touch.location);
                let policy = if touch.phase == TouchPhase::Started && !self.active() {
                    intent(root, position)
                } else {
                    TouchDrag::Inherit
                };
                return self.contact(
                    touch.id,
                    touch.phase,
                    position,
                    Instant::now(),
                    policy,
                    modifiers,
                );
            }
            WindowEvent::MouseWheel { delta, phase, .. } if *phase != TouchPhase::Cancelled => {
                let (dx, dy) = coordinates.scroll_axes(*delta);
                scroll(cursor, dx, dy, modifiers)
            }
            WindowEvent::PanGesture { delta, phase, .. }
                if *phase != TouchPhase::Cancelled && !self.active() =>
            {
                let scale = coordinates.pixels_per_point();
                scroll(cursor, -delta.x / scale, -delta.y / scale, modifiers)
            }
            WindowEvent::PinchGesture { delta, phase, .. }
                if *phase != TouchPhase::Cancelled
                    && !self.active()
                    && intent(root, cursor) == TouchDrag::Canvas =>
            {
                pinch(cursor, 1.0 + *delta as f32)
            }
            _ => None,
        }
        .into_iter()
        .collect()
    }

    fn active(&self) -> bool {
        !self.contacts.is_empty()
    }

    // Some drivers promote primary contact to a mouse click. Only suppress a
    // nearby echo after release, so a mouse on another panel still works.
    pub(super) fn mouse_echo(&self, point: Point, now: Instant) -> bool {
        self.active()
            || self.last_touch.is_some_and(|(last, time)| {
                now.saturating_duration_since(time) < Duration::from_millis(220)
                    && distance(point, last) <= SLOP * 2.0
            })
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        if let Motion::Pending(start) = self.motion {
            Some(start + HOLD)
        } else {
            None
        }
    }

    pub(super) fn hold(&mut self, now: Instant) -> Vec<UiEvent> {
        if self.deadline().is_some_and(|deadline| deadline <= now) {
            self.motion = Motion::Consumed;
            return click(self.origin, MouseButton::Right, self.modifiers);
        }
        Vec::new()
    }

    pub(super) fn cancel(&mut self) -> Vec<UiEvent> {
        let dragging = matches!(self.motion, Motion::Drag);
        self.contacts.clear();
        self.motion = Motion::Idle;
        // FocusLost is the router's cancellation path for both drag-and-drop
        // and captured editing. A synthetic release would commit the edit.
        if dragging {
            vec![UiEvent::FocusLost]
        } else {
            Vec::new()
        }
    }

    fn contact(
        &mut self,
        id: u64,
        phase: TouchPhase,
        point: Point,
        now: Instant,
        policy: TouchDrag,
        modifiers: Modifiers,
    ) -> Vec<UiEvent> {
        if !point.x.is_finite() || !point.y.is_finite() {
            return self.cancel();
        }
        let index = self.contacts.iter().position(|(key, _)| *key == id);
        if phase == TouchPhase::Started {
            if index.is_some() {
                return Vec::new();
            }
            self.contacts.push((id, point));
            if self.contacts.len() == 1 {
                self.origin = point;
                self.anchor = point;
                self.policy = policy;
                self.motion = Motion::Pending(now);
                self.modifiers = modifiers;
            } else if self.contacts.len() == 2
                && matches!(self.motion, Motion::Pending(_) | Motion::Scroll { .. })
            {
                let first = self.contacts[0].1;
                self.anchor = midpoint(first, point);
                self.origin = self.anchor;
                self.motion = Motion::Pair {
                    span: distance(first, point),
                    stage: if self.policy == TouchDrag::Canvas {
                        PairStage::FirstSample
                    } else {
                        PairStage::Pan
                    },
                };
            }
            return Vec::new();
        }
        let Some(index) = index else {
            return Vec::new();
        };
        if phase == TouchPhase::Cancelled {
            self.last_touch = Some((point, now));
            return self.cancel();
        }
        let previous = self.contacts[index].1;
        self.contacts[index].1 = point;
        if phase == TouchPhase::Ended {
            let mut events = Vec::new();
            if index == 0 {
                match self.motion {
                    Motion::Pending(start) if distance(self.origin, point) <= SLOP => {
                        let button = if now.saturating_duration_since(start) >= HOLD {
                            MouseButton::Right
                        } else {
                            MouseButton::Left
                        };
                        events = click(self.origin, button, self.modifiers);
                    }
                    Motion::Drag => events.push(UiEvent::MouseUp {
                        position: point,
                        button: MouseButton::Left,
                        modifiers: self.modifiers,
                    }),
                    _ => {}
                }
                self.motion = Motion::Consumed;
            } else if index == 1 && matches!(self.motion, Motion::Pair { .. }) {
                self.motion = Motion::Consumed;
            }
            self.contacts.remove(index);
            if self.contacts.is_empty() {
                self.motion = Motion::Idle;
                self.last_touch = Some((point, now));
            }
            return events;
        }
        if let Motion::Pair { span, stage } = self.motion {
            if index > 1 {
                return Vec::new();
            }
            let a = self.contacts[0].1;
            let b = self.contacts[1].1;
            let center = midpoint(a, b);
            let next = distance(a, b);
            // Native touch reports fingers one at a time. A fast parallel swipe
            // first looks like a large span change until its second sample arrives.
            if stage == PairStage::FirstSample {
                self.motion = Motion::Pair { span, stage: PairStage::Decide };
                return Vec::new();
            }
            let travel = distance(center, self.anchor);
            if stage == PairStage::Zoom
                || (stage == PairStage::Decide
                    && span > SLOP
                    && (next - span).abs() > (travel * 1.4).max(SLOP))
            {
                if next <= SLOP {
                    return Vec::new();
                }
                self.motion = Motion::Pair { span: next, stage: PairStage::Zoom };
                return pinch(self.origin, next / span).into_iter().collect();
            }
            if stage == PairStage::Decide && travel <= SLOP {
                return Vec::new();
            }
            self.motion = Motion::Pair { span, stage: PairStage::Pan };
            let event = scroll(
                self.origin,
                self.anchor.x - center.x,
                self.anchor.y - center.y,
                Modifiers::none(),
            );
            self.anchor = center;
            return event.into_iter().collect();
        }
        if index != 0 {
            return Vec::new();
        }
        let mut events = Vec::new();
        let mut from = previous;
        if let Motion::Pending(start) = self.motion {
            if distance(self.origin, point) <= SLOP {
                return events;
            }
            let along_x = (point.x - self.origin.x).abs() > (point.y - self.origin.y).abs();
            let drag = match self.policy {
                TouchDrag::Scroll => false,
                TouchDrag::Horizontal => along_x,
                TouchDrag::DragSource => {
                    along_x || now.saturating_duration_since(start) >= DRAG_DELAY
                }
                TouchDrag::Vertical => !along_x,
                _ => true,
            };
            from = self.origin;
            self.motion = if drag {
                events
                    .push(UiEvent::MouseMove { position: self.origin, modifiers: self.modifiers });
                events.push(UiEvent::MouseDown {
                    position: self.origin,
                    button: MouseButton::Left,
                    modifiers: self.modifiers,
                });
                Motion::Drag
            } else {
                Motion::Scroll { horizontal: along_x }
            };
        }
        match self.motion {
            Motion::Drag => {
                events.push(UiEvent::MouseMove { position: point, modifiers: self.modifiers })
            }
            Motion::Scroll { horizontal } => events.extend(scroll(
                self.origin,
                if horizontal { from.x - point.x } else { 0.0 },
                if horizontal { 0.0 } else { from.y - point.y },
                Modifiers::none(),
            )),
            _ => {}
        }
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use TouchPhase::{Cancelled, Ended, Moved, Started};

    fn touch(
        g: &mut GestureInput,
        id: u64,
        phase: TouchPhase,
        p: Point,
        at: Instant,
        mode: TouchDrag,
    ) -> Vec<UiEvent> {
        g.contact(id, phase, p, at, mode, Modifiers::none())
    }

    #[test]
    fn tap_tolerates_jitter_and_suppresses_promoted_mouse_click_only_near_touch() {
        let now = Instant::now();
        let mut g = GestureInput::default();
        let mut send = |phase, p| touch(&mut g, 0, phase, p, now, TouchDrag::Scroll);
        assert!(send(Started, Point::ZERO).is_empty());
        assert!(send(Moved, Point::new(2.0, 3.0)).is_empty());
        assert!(matches!(
            send(Ended, Point::new(2.0, 1.0)).as_slice(),
            [
                UiEvent::MouseMove { .. },
                UiEvent::MouseDown { button: MouseButton::Left, .. },
                UiEvent::MouseUp { button: MouseButton::Left, .. }
            ]
        ));
        assert!(g.mouse_echo(Point::ZERO, now));
        assert!(!g.mouse_echo(Point::new(50.0, 50.0), now));
        assert!(!g.mouse_echo(Point::ZERO, now + HOLD));
        assert_eq!(g.deadline(), None);
    }

    #[test]
    fn hold_right_clicks_once_and_release_cannot_activate_menu() {
        let now = Instant::now();
        let mut g = GestureInput::default();
        touch(&mut g, 0, Started, Point::ZERO, now, TouchDrag::Direct);
        assert_eq!(g.deadline(), Some(now + HOLD));
        assert!(g.hold(now + DRAG_DELAY).is_empty());
        assert!(matches!(
            g.hold(now + HOLD).as_slice(),
            [
                _,
                UiEvent::MouseDown { button: MouseButton::Right, .. },
                UiEvent::MouseUp { button: MouseButton::Right, .. }
            ]
        ));
        assert!(g.hold(now + HOLD).is_empty());
        assert!(touch(&mut g, 0, Ended, Point::ZERO, now + HOLD, TouchDrag::Direct).is_empty());
    }

    #[test]
    fn vertical_swipe_scrolls_over_a_field_while_horizontal_drag_is_captured() {
        let now = Instant::now();
        let mut g = GestureInput::default();
        let mut send = |phase, x, y| {
            touch(
                &mut g,
                1,
                phase,
                Point::new(x, y),
                now,
                TouchDrag::Horizontal,
            )
        };
        send(Started, 0.0, 100.0);
        assert!(
            matches!(send(Moved, 1.0, 84.5).as_slice(), [UiEvent::MouseWheel {delta,modifiers,..}] if *delta == 15.5 && !modifiers.shift)
        );
        assert!(send(Ended, 1.0, 84.5).is_empty());
        send(Started, 0.0, 100.0);
        assert!(matches!(
            send(Moved, 20.0, 100.0).as_slice(),
            [_, UiEvent::MouseDown { .. }, UiEvent::MouseMove { .. }]
        ));
        assert!(matches!(
            send(Cancelled, 20.0, 100.0).as_slice(),
            [UiEvent::FocusLost]
        ));
        assert!(send(Ended, 20.0, 100.0).is_empty());
    }

    #[test]
    fn direct_drag_stays_with_first_finger_until_release() {
        let now = Instant::now();
        let mut g = GestureInput::default();
        let mut send = |id, phase, y| {
            touch(
                &mut g,
                id,
                phase,
                Point::new(0.0, y),
                now,
                TouchDrag::Vertical,
            )
        };
        send(3, Started, 0.0);
        assert!(matches!(
            send(3, Moved, 20.0).as_slice(),
            [_, UiEvent::MouseDown { .. }, UiEvent::MouseMove { .. }]
        ));
        assert!(send(9, Started, 80.0).is_empty());
        assert!(send(9, Moved, 10.0).is_empty());
        assert!(matches!(
            send(3, Ended, 30.0).as_slice(),
            [UiEvent::MouseUp { .. }]
        ));
        assert!(send(9, Ended, 10.0).is_empty());
    }

    #[test]
    fn two_finger_pinch_zooms_canvas_at_center_without_editing_clip() {
        let now = Instant::now();
        let mut g = GestureInput::default();
        let mut send = |id, phase, x| {
            touch(
                &mut g,
                id,
                phase,
                Point::new(x, 10.0),
                now,
                TouchDrag::Canvas,
            )
        };
        send(1, Started, 10.0);
        send(2, Started, 90.0);
        assert!(send(2, Moved, 100.0).is_empty());
        assert!(
            matches!(send(2, Moved, 110.0).as_slice(), [UiEvent::MouseWheel { delta, modifiers, position }] if
            modifiers.ctrl && *position == Point::new(50.0,10.0) && ((-*delta/100.0).exp() - 1.25).abs() < 1e-5)
        );
        assert!(send(2, Ended, 110.0).is_empty());
        assert!(send(1, Ended, 10.0).is_empty());
    }

    #[test]
    fn pan_is_fractional_and_never_converts_invalid_deltas_into_zoom() {
        assert!(
            matches!(scroll(Point::ZERO, 0.45, 0.05, Modifiers::none()), Some(UiEvent::MouseWheel{delta, modifiers, ..}) if delta == 0.45 && modifiers.shift)
        );
        assert!(scroll(Point::ZERO, f32::NAN, 0.0, Modifiers::none()).is_none());
        assert!(scroll(Point::ZERO, 4.0, 0.0, Modifiers::ctrl()).is_none());
        for ratio in [0.0, f32::NAN, f32::INFINITY, 1.0] {
            assert!(pinch(Point::ZERO, ratio).is_none());
        }
    }

    #[test]
    fn parallel_swipe_over_timeline_cannot_turn_into_a_pinch() {
        let now = Instant::now();
        let mut g = GestureInput::default();
        let mut send = |id, phase, x| {
            touch(
                &mut g,
                id,
                phase,
                Point::new(x, 50.0),
                now,
                TouchDrag::Canvas,
            )
        };
        send(1, Started, 20.0);
        send(2, Started, 100.0);
        assert!(send(1, Moved, 40.0).is_empty());
        assert!(matches!(send(2, Moved, 120.0).as_slice(),
            [UiEvent::MouseWheel {delta, modifiers,..}] if *delta == -20.0 && modifiers.shift && !modifiers.ctrl));
        assert!(matches!(send(1, Moved, 70.0).as_slice(),
            [UiEvent::MouseWheel {modifiers,..}] if modifiers.shift && !modifiers.ctrl));
    }

    #[test]
    fn slow_vertical_swipe_only_starts_drag_and_drop_on_draggable_items() {
        let now = Instant::now();
        for policy in [TouchDrag::Horizontal, TouchDrag::DragSource] {
            let mut g = GestureInput::default();
            touch(&mut g, 1, Started, Point::ZERO, now, policy);
            let events = touch(
                &mut g,
                1,
                Moved,
                Point::new(0.0, 20.0),
                now + DRAG_DELAY,
                policy,
            );
            assert_eq!(
                matches!(events.as_slice(), [_, UiEvent::MouseDown { .. }, _]),
                policy == TouchDrag::DragSource
            );
        }
    }

    #[test]
    fn hit_test_chooses_control_before_its_enclosing_scroll_view() {
        use mondrian_ui_core::types::Rect;
        use mondrian_ui_widgets::{NumberInput, ScrollView, TimelineView};
        let mut view = ScrollView::new(Some(Box::new(NumberInput::new(2_i64, 0, 100))));
        view.layout(Rect::new(0.0, 0.0, 480.0, 300.0));
        assert_eq!(
            intent(&mut view, Point::new(20.0, 10.0)),
            TouchDrag::Horizontal
        );
        assert_eq!(
            intent(&mut view, Point::new(380.0, 10.0)),
            TouchDrag::Scroll
        );
        let mut timeline = TimelineView::new(Vec::new());
        timeline.layout(Rect::new(0.0, 0.0, 800.0, 480.0));
        assert_eq!(
            intent(&mut timeline, Point::new(420.0, 180.0)),
            TouchDrag::Canvas
        );
    }
}
