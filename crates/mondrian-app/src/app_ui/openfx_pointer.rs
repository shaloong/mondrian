//! One ordered mouse gesture for the selected OpenFX Viewer interact.

#[cfg(test)]
use std::collections::VecDeque;
use std::num::NonZeroU64;
use std::sync::mpsc::TryRecvError;

use mondrian_ui_core::types::{MouseButton, Point, UiEvent};

use crate::app::preview_viewer_overlay::{
    OpenFxViewerCanonicalProjection, ViewerOverlayBinding, ViewerOverlayInputReply,
};
use crate::openfx_host::{OpenFxOverlayCompletion, OverlayInput, OverlayPenPhase, OverlayResult};

// Keep pointer bursts bounded while a supervised native callback is in flight.
#[cfg(test)]
const MAX_DEFERRED_EVENTS: usize = 64;

#[cfg(test)]
pub(super) enum DeferredPointerEvent {
    Pass,
    Waiting,
    WidgetFallback(VecDeque<UiEvent>),
}

#[test]
fn overflow_returns_the_queued_stroke_and_releases_capture() {
    let mut pointer = OpenFxPointer { owns_button: true, ..Default::default() };
    let event = UiEvent::MouseUp {
        position: Point::new(1.0, 2.0),
        button: MouseButton::Left,
        modifiers: mondrian_ui_core::types::Modifiers::none(),
    };
    pointer.deferred.resize(MAX_DEFERRED_EVENTS, event.clone());
    let DeferredPointerEvent::WidgetFallback(events) = pointer.defer_live(&event) else {
        panic!("full pointer queue must fall back to the widget");
    };
    assert_eq!(events.len(), MAX_DEFERRED_EVENTS);
    assert!(pointer.deferred.is_empty());
    assert!(!pointer.owns_button);
}

type Submit<'a> =
    dyn FnMut(&ViewerOverlayBinding, OverlayInput) -> Option<ViewerOverlayInputReply> + 'a;

#[derive(Clone, Copy)]
enum Action {
    Focus,
    Down,
    Move,
    Up,
    Blur,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct ViewerParameterEditTarget {
    pub view: mondrian_editor_state::NativeVisualAuthorView,
    pub timeline_time: mondrian_core::TimelineTime,
}

struct Gesture {
    author: Option<ViewerParameterEditTarget>,
    live: Option<NonZeroU64>,
    binding: ViewerOverlayBinding,
    projection: OpenFxViewerCanonicalProjection,
    shared_focus: bool,
    press: Option<UiEvent>,
    motion: Option<UiEvent>,
    release: Option<UiEvent>,
    pending: Option<(Action, ViewerOverlayInputReply)>,
    captured: bool,
    cancelled: bool,
}

#[derive(Default)]
pub(super) struct OpenFxPointer {
    gesture: Option<Gesture>,
    next_live: u64,
    owns_button: bool,
    #[cfg(test)]
    deferred: VecDeque<UiEvent>,
}

#[derive(Default)]
pub(super) struct PointerPoll {
    pub replay: Vec<UiEvent>,
    pub live_phase: Option<OverlayPenPhase>,
    pub interrupted: bool,
    pub completion: Option<(
        ViewerOverlayBinding,
        OpenFxOverlayCompletion,
        Option<ViewerParameterEditTarget>,
    )>,
}

impl OpenFxPointer {
    pub fn binding(&self) -> Option<&ViewerOverlayBinding> {
        Some(&self.gesture.as_ref()?.binding)
    }

    pub fn is_cancelled(&self) -> bool {
        self.gesture.as_ref().is_none_or(|gesture| gesture.cancelled)
    }

    pub fn rebind(
        &mut self,
        binding: ViewerOverlayBinding,
        projection: OpenFxViewerCanonicalProjection,
    ) {
        if let Some(gesture) = &mut self.gesture {
            gesture.binding = binding;
            gesture.projection = projection;
        }
    }

    pub fn press_shared(
        &mut self,
        event: &UiEvent,
        binding: ViewerOverlayBinding,
        projection: OpenFxViewerCanonicalProjection,
        author: Option<ViewerParameterEditTarget>,
    ) -> bool {
        let Some(next) = self.next_live.checked_add(1).and_then(NonZeroU64::new) else {
            return false;
        };
        if !self.can_press(event, projection) {
            return false;
        }
        self.next_live = next.get();
        let live = author.is_some().then_some(next);
        self.start(event, binding, projection, author, live, None);
        true
    }

    pub fn has_pending_action(&self) -> bool {
        self.gesture.as_ref().is_some_and(|gesture| {
            gesture.pending.is_some()
                || gesture.press.is_some()
                || gesture.motion.is_some()
                || gesture.release.is_some()
        })
    }

    pub fn clear_shared(&mut self) {
        self.gesture = None;
        self.owns_button = false;
    }

    #[cfg(test)]
    pub fn press_live(
        &mut self,
        event: &UiEvent,
        binding: ViewerOverlayBinding,
        projection: OpenFxViewerCanonicalProjection,
        author: Option<ViewerParameterEditTarget>,
        submit: &mut Submit<'_>,
    ) -> bool {
        let Some(next) = self.next_live.checked_add(1).and_then(NonZeroU64::new) else {
            return false;
        };
        let editable = author.is_some();
        if !self.press(event, binding, projection, author, submit) {
            return false;
        }
        self.next_live = next.get();
        if editable {
            self.gesture.as_mut().unwrap().live = Some(next);
        }
        true
    }

    #[cfg(test)]
    pub fn press(
        &mut self,
        event: &UiEvent,
        binding: ViewerOverlayBinding,
        projection: OpenFxViewerCanonicalProjection,
        author: Option<ViewerParameterEditTarget>,
        submit: &mut Submit<'_>,
    ) -> bool {
        if !self.can_press(event, projection) {
            return false;
        }
        let Some(reply) = submit(&binding, OverlayInput::GainFocus) else {
            return false;
        };
        self.start(event, binding, projection, author, None, Some(reply));
        true
    }

    fn can_press(&self, event: &UiEvent, projection: OpenFxViewerCanonicalProjection) -> bool {
        self.gesture.is_none()
            && matches!(event,
            UiEvent::MouseDown { position, button: MouseButton::Left, .. }
                if projection.clip().contains(*position))
    }

    fn start(
        &mut self,
        event: &UiEvent,
        binding: ViewerOverlayBinding,
        projection: OpenFxViewerCanonicalProjection,
        author: Option<ViewerParameterEditTarget>,
        live: Option<NonZeroU64>,
        focus: Option<ViewerOverlayInputReply>,
    ) {
        self.gesture = Some(Gesture {
            author,
            live,
            binding,
            projection,
            shared_focus: focus.is_none(),
            press: Some(event.clone()),
            motion: None,
            release: None,
            pending: focus.map(|reply| (Action::Focus, reply)),
            captured: false,
            cancelled: false,
        });
        self.owns_button = true;
    }

    /// Hold the most recent motion and the matching release during the
    /// asynchronous claim. A cancelled, already claimed press still owns its up.
    pub fn buffer(&mut self, event: &UiEvent) -> bool {
        if !self.owns_button {
            return false;
        }
        match event {
            UiEvent::MouseMove { .. } => {
                if let Some(gesture) = &mut self.gesture
                    && !gesture.cancelled
                {
                    gesture.motion = Some(event.clone());
                }
            }
            UiEvent::MouseUp { button: MouseButton::Left, .. } => {
                self.owns_button = false;
                if let Some(gesture) = &mut self.gesture
                    && !gesture.cancelled
                {
                    gesture.release = Some(event.clone());
                }
            }
            _ => return false,
        }
        true
    }

    pub fn cancel(&mut self) {
        if let Some(gesture) = &mut self.gesture {
            gesture.cancelled = true;
        }
    }

    #[cfg(test)]
    pub fn window_blur(&mut self) {
        self.cancel();
        self.owns_button = false;
        self.deferred.clear();
    }

    /// A later stroke belongs after the current reply and any compensating
    /// focus loss. Preserve button order and coalesce adjacent motions.
    #[cfg(test)]
    pub fn defer_live(&mut self, event: &UiEvent) -> DeferredPointerEvent {
        let down = matches!(event, UiEvent::MouseDown { button: MouseButton::Left, .. });
        let motion = matches!(event, UiEvent::MouseMove { .. });
        let up = matches!(event, UiEvent::MouseUp { button: MouseButton::Left, .. });
        if !(down || motion || up) {
            return DeferredPointerEvent::Pass;
        }
        if self.deferred.is_empty() {
            let new_stroke_waits = down
                && !self.owns_button
                && self.gesture.as_ref().is_some_and(|gesture| !gesture.cancelled);
            if !new_stroke_waits {
                if down && self.gesture.as_ref().is_none_or(|gesture| gesture.cancelled) {
                    self.owns_button = false;
                }
                return DeferredPointerEvent::Pass;
            }
        }
        if motion
            && let Some(last) = self.deferred.back_mut()
            && matches!(last, UiEvent::MouseMove { .. })
        {
            *last = event.clone();
            return DeferredPointerEvent::Waiting;
        }
        if self.deferred.len() == MAX_DEFERRED_EVENTS {
            tracing::warn!("OpenFX Viewer pointer backlog exceeded its capacity");
            self.cancel();
            self.owns_button = false;
            return DeferredPointerEvent::WidgetFallback(std::mem::take(&mut self.deferred));
        }
        self.deferred.push_back(event.clone());
        DeferredPointerEvent::Waiting
    }

    #[cfg(test)]
    pub fn has_ready_deferred(&self) -> bool {
        self.deferred.front().is_some_and(|event| {
            self.gesture.is_none()
                || self.owns_button && !matches!(event, UiEvent::MouseDown { .. })
        })
    }

    #[cfg(test)]
    pub fn take_ready_deferred(&mut self) -> Option<UiEvent> {
        self.has_ready_deferred().then(|| self.deferred.pop_front()).flatten()
    }

    pub fn poll(&mut self, submit: &mut Submit<'_>) -> PointerPoll {
        let mut output = PointerPoll::default();
        let Some(gesture) = &mut self.gesture else {
            return output;
        };

        let mut next = None;
        if let Some((action, reply)) = &gesture.pending {
            let (action, completion) = match reply.try_recv() {
                Err(TryRecvError::Empty) => return output,
                Ok(Ok(completion)) => (*action, Some(completion)),
                Ok(Err(error)) => {
                    tracing::warn!(%error, "OpenFX Viewer input stopped");
                    (*action, None)
                }
                Err(TryRecvError::Disconnected) => (*action, None),
            };
            gesture.pending = None;
            let status = completion.as_ref().and_then(|completion| match completion.result {
                OverlayResult::Input { status, .. } => Some(status),
                _ => None,
            });
            if gesture.live.is_some() && !gesture.cancelled {
                let has_edits = completion.as_ref().is_some_and(|completion| {
                    !completion.keys.is_empty()
                        || matches!(&completion.result, OverlayResult::Input { edits, .. } if !edits.is_empty())
                });
                output.live_phase = match action {
                    Action::Down if status == Some(0) && has_edits => Some(OverlayPenPhase::Down),
                    Action::Move if matches!(status, Some(0 | 14)) && has_edits => {
                        Some(OverlayPenPhase::Motion)
                    }
                    Action::Up if gesture.captured && matches!(status, Some(0 | 14)) => {
                        Some(OverlayPenPhase::Up)
                    }
                    _ => None,
                };
            }
            let author = if output.live_phase.is_some() {
                gesture.author.clone()
            } else if gesture.live.is_none()
                && matches!(action, Action::Up)
                && !gesture.cancelled
                && gesture.captured
                && matches!(status, Some(0 | 14))
            {
                gesture.author.take()
            } else {
                None
            };
            output.completion =
                completion.map(|completion| (gesture.binding.clone(), completion, author));
            if matches!(action, Action::Blur) {
                self.gesture = None;
                return output;
            }
            if !gesture.cancelled {
                match action {
                    Action::Down if gesture.shared_focus && !matches!(status, Some(0 | 14)) => {
                        gesture.cancelled = true;
                    }
                    Action::Focus if matches!(status, Some(0 | 14)) => {
                        next = gesture
                            .press
                            .as_ref()
                            .and_then(|event| gesture.input(event, 1.0, OverlayPenPhase::Down))
                            .map(|input| (Action::Down, input));
                    }
                    Action::Down if status == Some(0) => {
                        gesture.press = None;
                        gesture.captured = true;
                    }
                    Action::Move if matches!(status, Some(0 | 14)) => {}
                    Action::Move => gesture.cancelled = true,
                    Action::Up if matches!(status, Some(0 | 14)) => gesture.captured = false,
                    Action::Up => gesture.cancelled = true,
                    _ => {}
                }
                if output.live_phase.is_some() {
                    if gesture.shared_focus && matches!(action, Action::Up) {
                        self.clear_shared();
                    }
                    // Give the authoring side the reply before issuing another
                    // callback. A changed value may replace the native frame.
                    return output;
                }
                if !gesture.captured && next.is_none() {
                    output.replay.extend(gesture.press.take());
                    output.replay.extend(gesture.motion.take());
                    output.replay.extend(gesture.release.take());
                    self.owns_button = false;
                }
            }
        }

        if next.is_none()
            && gesture.shared_focus
            && !gesture.cancelled
            && let Some(press) = gesture.press.as_ref()
        {
            next = gesture
                .input(press, 1.0, OverlayPenPhase::Down)
                .map(|input| (Action::Down, input));
        }

        if next.is_none() && gesture.captured && !gesture.cancelled {
            next = if let Some(event) = gesture.motion.as_ref() {
                gesture
                    .input(event, 1.0, OverlayPenPhase::Motion)
                    .map(|input| (Action::Move, input))
            } else if let Some(event) = gesture.release.as_ref() {
                gesture.input(event, 0.0, OverlayPenPhase::Up).map(|input| (Action::Up, input))
            } else {
                return output;
            };
        }

        if next.is_none() && gesture.shared_focus {
            output.interrupted = gesture.cancelled || gesture.captured;
            self.clear_shared();
            return output;
        }
        let (action, input) = next.unwrap_or((Action::Blur, OverlayInput::LoseFocus));
        if let Some(reply) = submit(&gesture.binding, input) {
            match action {
                Action::Move => {
                    gesture.motion = None;
                }
                Action::Up => {
                    gesture.release = None;
                }
                _ => {}
            }
            gesture.pending = Some((action, reply));
        } else {
            if gesture.shared_focus {
                // The serialized Preview lane can be busy with other control
                // work. This stroke has not been submitted, so retry in order.
                return output;
            }
            if !gesture.cancelled && !gesture.captured {
                output.replay.extend(gesture.press.take());
                output.replay.extend(gesture.motion.take());
                output.replay.extend(gesture.release.take());
                self.owns_button = false;
            }
            self.gesture = None;
        }
        output
    }
}

impl Gesture {
    fn input(
        &self,
        event: &UiEvent,
        pressure: f64,
        phase: OverlayPenPhase,
    ) -> Option<OverlayInput> {
        let geometry = self.pen(event, pressure)?;
        Some(if let Some(gesture) = self.live {
            OverlayInput::LivePen { phase, geometry, gesture }
        } else {
            match phase {
                OverlayPenPhase::Down => {
                    OverlayInput::PenDown { geometry, authoring: self.author.is_some() }
                }
                OverlayPenPhase::Motion => OverlayInput::PenMotion(geometry),
                OverlayPenPhase::Up => OverlayInput::PenUp(geometry),
            }
        })
    }

    fn pen(&self, event: &UiEvent, pressure: f64) -> Option<crate::openfx_host::OverlayPen> {
        let (UiEvent::MouseDown { position, .. }
        | UiEvent::MouseMove { position, .. }
        | UiEvent::MouseUp { position, .. }) = event
        else {
            return None;
        };
        let Point { x, y } = *position;
        self.projection.pen_at([f64::from(x), f64::from(y)], pressure)
    }
}
