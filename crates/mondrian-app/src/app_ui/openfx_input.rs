//! Ordered keyboard and pointer input for one focused OpenFX Viewer Interact.

use std::collections::{HashSet, VecDeque};
use std::num::NonZeroU64;
use std::sync::mpsc::TryRecvError;
use std::time::{Duration, Instant};

use mondrian_ui_core::types::{MouseButton, UiEvent, WidgetId};
use winit::event::{ElementState, KeyEvent};
use winit::keyboard::{Key, KeyCode, KeyLocation, NamedKey, PhysicalKey};

use super::host::AppUiHost;
use super::openfx_pointer::{OpenFxPointer, ViewerParameterEditTarget};
use super::runtime::KeyboardRoutePlan;
use crate::app::preview_viewer_overlay::{ViewerOverlayBinding, ViewerOverlayInputReply};
use crate::openfx_host::{
    OpenFxOverlayCompletion, OverlayInput, OverlayKeyEditGroup, OverlayKeyPhase, OverlayResult,
};

const MAX_PENDING_INPUTS: usize = 64;

pub(super) struct KeyAction {
    pub physical: PhysicalKey,
    pub phase: OverlayKeyPhase,
    pub symbol: i32,
    pub text: String,
    // A held modifier is delivered to the new Interact without replaying a
    // second physical Down or giving it a project edit transaction.
    pub fallback: Option<KeyboardRoutePlan>,
}

struct HeldModifier {
    physical: PhysicalKey,
    symbol: i32,
}

enum Input {
    Key(KeyAction),
    Pointer(UiEvent),
}

pub(super) enum ViewerFallback {
    Key(KeyboardRoutePlan),
    Pointer(UiEvent),
}

enum Pending {
    Focus(ViewerOverlayInputReply),
    Key(
        KeyAction,
        Option<ViewerParameterEditTarget>,
        ViewerOverlayInputReply,
    ),
}

struct Sequence {
    focus: WidgetId,
    scope: NonZeroU64,
    group_open: bool,
    binding: ViewerOverlayBinding,
    queue: VecDeque<Input>,
    pending: Option<Pending>,
    left_down: bool,
    widget_owns_left: bool,
    // Physical input advances on enqueue; widget ownership advances on reply.
    pressed: HashSet<PhysicalKey>,
    replayed_down: HashSet<PhysicalKey>,
    replacement: Option<(ViewerParameterEditTarget, Instant)>,
}

struct Blur {
    binding: ViewerOverlayBinding,
    scope: NonZeroU64,
    deadline: Instant,
    reply: Option<ViewerOverlayInputReply>,
}

#[derive(Default)]
pub(super) struct OpenFxViewerInput {
    pointer: OpenFxPointer,
    active: Option<Sequence>,
    blur: Option<Blur>,
    // Physical modifiers outlive a Viewer scope, but never window focus.
    held_modifiers: Vec<HeldModifier>,
    suppress_release: HashSet<PhysicalKey>,
    suppress_left_release: bool,
    last_scope: u64,
}

#[derive(Default)]
pub(super) struct ViewerInputPoll {
    pub replay: Vec<ViewerFallback>,
    pub repaint: bool,
}

impl OpenFxViewerInput {
    #[cfg(test)]
    pub fn owns_input(&self) -> bool {
        self.active.is_some() || self.blur.is_some()
    }

    pub fn has_pointer_scope(&self) -> bool {
        self.pointer.binding().is_some()
            || self.active.as_ref().is_some_and(|sequence| {
                sequence.left_down
                    || sequence.queue.iter().any(|event| matches!(event, Input::Pointer(_)))
            })
    }

    pub fn next_wake(&self) -> Option<Instant> {
        (self.blur.is_some()
            || self.active.as_ref().is_some_and(|sequence| {
                sequence.pending.is_some()
                    || sequence.replacement.is_some()
                    || !sequence.queue.is_empty()
                    || self.pointer.has_pending_action()
            }))
        .then(|| Instant::now() + Duration::from_millis(16))
    }

    pub fn cancel(&mut self) {
        if let Some(sequence) = self.active.take() {
            self.retire(sequence, true);
        }
    }

    pub fn window_blur(&mut self) {
        self.cancel();
        self.held_modifiers.clear();
        self.suppress_release.clear();
        self.suppress_left_release = false;
    }

    fn retire(&mut self, sequence: Sequence, suppress_release: bool) {
        if suppress_release {
            self.suppress_release
                .extend(sequence.pressed.difference(&sequence.replayed_down).copied());
            self.suppress_left_release |= sequence.left_down && !sequence.widget_owns_left;
        }
        self.pointer.clear_shared();
        self.blur = Some(Blur {
            binding: sequence.binding,
            scope: sequence.scope,
            deadline: Instant::now() + Duration::from_secs(2),
            reply: None,
        });
    }

    pub fn offer(
        &mut self,
        host: &AppUiHost,
        focus: Option<WidgetId>,
        density: f32,
        event: &KeyEvent,
        fallback: &KeyboardRoutePlan,
    ) -> bool {
        let phase = if event.state == ElementState::Released {
            OverlayKeyPhase::Up
        } else if event.repeat {
            OverlayKeyPhase::Repeat
        } else {
            OverlayKeyPhase::Down
        };
        // Tab belongs to the widget focus traversal.
        if matches!(event.logical_key, Key::Named(NamedKey::Tab)) {
            return false;
        }
        let (symbol, text) = key_payload(&event.logical_key, event.location, event.text.as_deref());
        self.offer_action(
            host,
            focus,
            density,
            KeyAction {
                physical: event.physical_key,
                phase,
                symbol,
                text,
                fallback: Some(fallback.clone()),
            },
        )
    }

    pub(super) fn offer_action(
        &mut self,
        host: &AppUiHost,
        focus: Option<WidgetId>,
        density: f32,
        key: KeyAction,
    ) -> bool {
        let KeyAction { physical, phase, symbol, .. } = key;
        let offered = self.route_key(host, focus, density, key);
        match phase {
            OverlayKeyPhase::Down
                if symbol != 0
                    && matches!(
                        physical,
                        PhysicalKey::Code(
                            KeyCode::ShiftLeft
                                | KeyCode::ShiftRight
                                | KeyCode::ControlLeft
                                | KeyCode::ControlRight
                                | KeyCode::AltLeft
                                | KeyCode::AltRight
                                | KeyCode::SuperLeft
                                | KeyCode::SuperRight
                        )
                    )
                    && !self.held_modifiers.iter().any(|held| held.physical == physical) =>
            {
                self.held_modifiers.push(HeldModifier { physical, symbol });
            }
            OverlayKeyPhase::Up => self.held_modifiers.retain(|held| held.physical != physical),
            _ => {}
        }
        offered
    }

    fn route_key(
        &mut self,
        host: &AppUiHost,
        focus: Option<WidgetId>,
        density: f32,
        key: KeyAction,
    ) -> bool {
        if self.suppress_release.contains(&key.physical) {
            match key.phase {
                OverlayKeyPhase::Repeat => return true,
                OverlayKeyPhase::Up => {
                    self.suppress_release.remove(&key.physical);
                    return true;
                }
                OverlayKeyPhase::Down => {
                    self.suppress_release.remove(&key.physical);
                }
            }
        }
        if let Some(sequence) = &mut self.active {
            let down = matches!(key.phase, OverlayKeyPhase::Down);
            let already_pressed = sequence.pressed.contains(&key.physical);
            let handles_event = if down {
                !already_pressed
                    && sequence.pressed.len() < MAX_PENDING_INPUTS
                    && (key.symbol != 0 || !key.text.is_empty())
            } else {
                already_pressed
            };
            let up = matches!(key.phase, OverlayKeyPhase::Up);
            if focus != Some(sequence.focus)
                || (handles_event && sequence.queue.len() == MAX_PENDING_INPUTS)
            {
                let owned =
                    !down && already_pressed && !sequence.replayed_down.contains(&key.physical);
                if up {
                    sequence.pressed.remove(&key.physical);
                }
                self.cancel();
                return owned;
            }
            if !handles_event {
                return false;
            }
            if down {
                sequence.pressed.insert(key.physical);
            } else if up {
                sequence.pressed.remove(&key.physical);
            }
            sequence.queue.push_back(Input::Key(key));
            return true;
        }
        if self.blur.is_some()
            || !matches!(key.phase, OverlayKeyPhase::Down)
            || key.symbol == 0 && key.text.is_empty()
        {
            return false;
        }
        let Some(focus) = focus else { return false };
        let Some(sequence) = self.begin_scope(host, focus, density) else {
            return false;
        };
        sequence.pressed.insert(key.physical);
        sequence.queue.push_back(Input::Key(key));
        true
    }

    fn begin_scope(
        &mut self,
        host: &AppUiHost,
        focus: WidgetId,
        density: f32,
    ) -> Option<&mut Sequence> {
        if self.blur.is_some() {
            return None;
        }
        let scope = self.last_scope.checked_add(1).and_then(NonZeroU64::new)?;
        let (binding, _) = host.openfx_pointer_target(density)?;
        let reply = host.submit_openfx_pointer_input(&binding, OverlayInput::GainFocus)?;
        self.last_scope = scope.get();
        let mut sequence = Sequence {
            focus,
            scope,
            group_open: false,
            binding,
            pressed: HashSet::new(),
            replayed_down: HashSet::new(),
            queue: VecDeque::new(),
            pending: Some(Pending::Focus(reply)),
            replacement: None,
            left_down: false,
            widget_owns_left: false,
        };
        for held in &self.held_modifiers {
            sequence.pressed.insert(held.physical);
            // Outside a scope, the observed Down belongs to the widget path
            // unless the previous Interact claimed it.
            if !self.suppress_release.remove(&held.physical) {
                sequence.replayed_down.insert(held.physical);
            }
            sequence.queue.push_back(Input::Key(KeyAction {
                physical: held.physical,
                phase: OverlayKeyPhase::Down,
                symbol: held.symbol,
                text: String::new(),
                fallback: None,
            }));
        }
        Some(self.active.insert(sequence))
    }

    /// MouseDown supplies the hit-tested Viewer. Continuations belong to the
    /// same physical stroke even if the pointer leaves its original hit area.
    pub fn offer_pointer(
        &mut self,
        host: &AppUiHost,
        viewer: Option<WidgetId>,
        density: f32,
        event: &UiEvent,
    ) -> bool {
        match event {
            UiEvent::MouseDown { button: MouseButton::Left, .. } => {
                self.suppress_left_release = false;
                let Some(viewer) = viewer else {
                    if self.active.as_ref().is_some_and(|sequence| sequence.group_open) {
                        self.cancel();
                    }
                    return false;
                };
                if self.active.as_ref().is_some_and(|sequence| {
                    sequence.focus != viewer
                        || sequence.group_open
                        || sequence.queue.len() >= MAX_PENDING_INPUTS
                }) {
                    self.cancel();
                    return false;
                }
                let sequence = match &mut self.active {
                    Some(_) => self.active.as_mut(),
                    None => self.begin_scope(host, viewer, density),
                };
                let Some(sequence) = sequence else {
                    return false;
                };
                if sequence.left_down {
                    return true;
                }
                sequence.left_down = true;
                sequence.queue.push_back(Input::Pointer(event.clone()));
                true
            }
            UiEvent::MouseMove { .. } | UiEvent::MouseUp { button: MouseButton::Left, .. } => {
                let up = matches!(event, UiEvent::MouseUp { .. });
                if up && std::mem::take(&mut self.suppress_left_release) {
                    return true;
                }
                let Some(sequence) = self.active.as_mut().filter(|sequence| sequence.left_down)
                else {
                    return false;
                };
                if !up
                    && let Some(Input::Pointer(last @ UiEvent::MouseMove { .. })) =
                        sequence.queue.back_mut()
                {
                    *last = event.clone();
                    return true;
                }
                if sequence.queue.len() >= MAX_PENDING_INPUTS {
                    if up {
                        sequence.left_down = false;
                    }
                    let owned = !sequence.widget_owns_left;
                    self.cancel();
                    return owned;
                }
                if up {
                    sequence.left_down = false;
                }
                sequence.queue.push_back(Input::Pointer(event.clone()));
                true
            }
            _ => false,
        }
    }

    pub fn poll(
        &mut self,
        host: &mut AppUiHost,
        focus: Option<WidgetId>,
        density: f32,
        pointer_preempted: bool,
    ) -> ViewerInputPoll {
        let mut output = ViewerInputPoll::default();
        if let Some(blur) = &mut self.blur {
            output.repaint |= host.cancel_openfx_keyboard_edits(blur.scope);
            output.repaint |= host.cancel_openfx_pointer_edits();
            if Instant::now() >= blur.deadline {
                self.blur = None;
            } else if let Some(reply) = &blur.reply {
                match reply.try_recv() {
                    Ok(Ok(completion)) => {
                        if host
                            .openfx_pointer_target(density)
                            .is_some_and(|(binding, _)| binding == blur.binding)
                        {
                            output.repaint |= redraw_requested(&completion);
                            let _ =
                                host.finish_openfx_key_input(&blur.binding, completion, None, None);
                        }
                        self.blur = None;
                    }
                    Err(TryRecvError::Empty) => {}
                    _ => self.blur = None,
                }
            } else {
                blur.reply =
                    host.submit_openfx_pointer_input(&blur.binding, OverlayInput::LoseFocus);
            }
        }
        let Some(mut sequence) = self.active.take() else {
            return output;
        };
        if focus != Some(sequence.focus)
            || (pointer_preempted && (sequence.left_down || self.pointer.binding().is_some()))
            || (sequence.group_open && !host.openfx_keyboard_group_is_current(sequence.scope))
        {
            self.retire(sequence, true);
            return output;
        }

        let current = host.openfx_pointer_target(density).map(|(binding, _)| binding);
        if let Some((author, deadline)) = &sequence.replacement {
            if host.openfx_pointer_author_target().as_ref() != Some(author)
                || Instant::now() >= *deadline
            {
                self.retire(sequence, true);
                return output;
            }
            let Some(current) = current.filter(|binding| *binding != sequence.binding) else {
                self.active = Some(sequence);
                return output;
            };
            if current.frame.worker() != sequence.binding.frame.worker()
                || !current.frame.origin().same_instance(sequence.binding.frame.origin())
                || current.presentation != sequence.binding.presentation
                || current.frame.projection() != sequence.binding.frame.projection()
            {
                self.retire(sequence, true);
                return output;
            }
            sequence.binding = current;
            sequence.replacement = None;
        } else if current.as_ref() != Some(&sequence.binding) {
            self.retire(sequence, true);
            return output;
        }

        if let Some(pending) = sequence.pending.take() {
            let reply = match &pending {
                Pending::Focus(reply) | Pending::Key(_, _, reply) => reply,
            };
            let completion = match reply.try_recv() {
                Ok(Ok(completion)) => Some(completion),
                Err(TryRecvError::Empty) => {
                    sequence.pending = Some(pending);
                    self.active = Some(sequence);
                    return output;
                }
                _ => None,
            };
            match pending {
                Pending::Focus(_) => {
                    let Some(completion) = completion.filter(|reply| {
                        matches!(reply.result, OverlayResult::Input { status: 0 | 14, .. })
                    }) else {
                        sequence.replay_unsubmitted(&mut output);
                        self.retire(sequence, true);
                        return output;
                    };
                    output.repaint |= redraw_requested(&completion);
                    let _ = host.finish_openfx_key_input(&sequence.binding, completion, None, None);
                }
                Pending::Key(key, author, _) => {
                    let Some(completion) = completion else {
                        // An unknown terminal outcome cannot authorize shortcut replay.
                        self.retire(sequence, true);
                        return output;
                    };
                    let OverlayResult::Input { status, key_edit_group, .. } = &completion.result
                    else {
                        self.retire(sequence, true);
                        return output;
                    };
                    let status = *status;
                    if !matches!(status, 0 | 14) {
                        if matches!(key.phase, OverlayKeyPhase::Up)
                            && sequence.replayed_down.contains(&key.physical)
                            && let Some(plan) = key.fallback
                        {
                            output.replay.push(ViewerFallback::Key(plan));
                        }
                        self.retire(sequence, true);
                        return output;
                    }
                    let declined = status == 14;
                    let group_open = match (sequence.group_open, *key_edit_group) {
                        (false, Some(OverlayKeyEditGroup::Begin))
                        | (true, Some(OverlayKeyEditGroup::Continue)) => true,
                        (true, Some(OverlayKeyEditGroup::End)) | (false, None) => false,
                        (true, None) if declined => true,
                        _ => {
                            self.retire(sequence, true);
                            return output;
                        }
                    };
                    output.repaint |= redraw_requested(&completion);
                    let changed = match host.finish_openfx_key_input(
                        &sequence.binding,
                        completion,
                        author,
                        Some(sequence.scope),
                    ) {
                        Ok(changed) => changed,
                        Err(error) => {
                            tracing::warn!(%error, "OpenFX Viewer keyboard edit rejected");
                            self.retire(sequence, true);
                            return output;
                        }
                    };
                    sequence.group_open = group_open;
                    output.repaint |= changed;

                    let replay = match key.phase {
                        OverlayKeyPhase::Down if declined && key.fallback.is_some() => {
                            sequence.replayed_down.insert(key.physical);
                            true
                        }
                        OverlayKeyPhase::Repeat => {
                            declined && sequence.replayed_down.contains(&key.physical)
                        }
                        // A widget that received Down must also receive Up.
                        OverlayKeyPhase::Up => sequence.replayed_down.remove(&key.physical),
                        _ => false,
                    };
                    if replay && let Some(plan) = key.fallback {
                        output.replay.push(ViewerFallback::Key(plan));
                    }

                    if changed && !sequence.wait_for_authoring_frame(host) {
                        self.retire(sequence, true);
                        return output;
                    }
                }
            }
        }

        // Consume the previous action before advancing the single ingress
        // queue. In particular, the pen must observe modifier transitions
        // in their physical order even when Preview replaces the frame.
        if sequence.replacement.is_none() && self.pointer.binding().is_some() {
            let pointer = host.poll_openfx_pointer_session(&mut self.pointer, density, false);
            output.repaint |= pointer.repaint;
            for event in pointer.replay {
                sequence.note_pointer_fallback(&event);
                output.replay.push(ViewerFallback::Pointer(event));
            }
            if pointer.interrupted || (pointer.authored && !sequence.wait_for_authoring_frame(host))
            {
                self.retire(sequence, true);
                return output;
            }
        }
        if !sequence.group_open
            && sequence.pressed.is_empty()
            && sequence.queue.is_empty()
            && self.pointer.binding().is_none()
        {
            self.retire(sequence, false);
            return output;
        }
        if sequence.replacement.is_none()
            && !self.pointer.has_pending_action()
            && output.replay.is_empty()
            && let Some(event) = sequence.queue.pop_front()
        {
            match event {
                Input::Key(key) => {
                    // The pointer owns any project transaction for this
                    // stroke. Key callbacks may update native Interact state.
                    let author = if key.fallback.is_some() && self.pointer.binding().is_none() {
                        host.openfx_pointer_author_target()
                    } else {
                        None
                    };
                    let input = OverlayInput::Key {
                        phase: key.phase,
                        symbol: key.symbol,
                        text: key.text.clone(),
                        gesture: author.as_ref().map(|_| sequence.scope),
                    };
                    if let Some(reply) = host.submit_openfx_pointer_input(&sequence.binding, input)
                    {
                        sequence.pending = Some(Pending::Key(key, author, reply));
                    } else {
                        sequence.queue.push_front(Input::Key(key));
                    }
                }
                Input::Pointer(event) => {
                    if matches!(event, UiEvent::MouseDown { .. }) && sequence.group_open {
                        // A newly opened keyboard transaction owns the project.
                        // Replay the competing pointer input after rollback.
                        output.repaint |= host.cancel_openfx_keyboard_edits(sequence.scope);
                        sequence.note_pointer_fallback(&event);
                        output.replay.push(ViewerFallback::Pointer(event));
                        sequence.replay_unsubmitted(&mut output);
                        self.retire(sequence, true);
                        return output;
                    }
                    let admitted = if matches!(event, UiEvent::MouseDown { .. }) {
                        host.openfx_pointer_target(density).is_some_and(|(binding, projection)| {
                            binding == sequence.binding
                                && self.pointer.press_shared(
                                    &event,
                                    binding,
                                    projection,
                                    host.openfx_pointer_author_target(),
                                )
                        })
                    } else {
                        self.pointer.buffer(&event)
                    };
                    if !admitted {
                        sequence.note_pointer_fallback(&event);
                        output.replay.push(ViewerFallback::Pointer(event));
                    }
                }
            }
        }
        self.active = Some(sequence);
        output
    }
}

impl Sequence {
    fn replay_unsubmitted(&mut self, output: &mut ViewerInputPoll) {
        while let Some(event) = self.queue.pop_front() {
            match event {
                Input::Key(key) => {
                    let Some(plan) = key.fallback else { continue };
                    let replay = match key.phase {
                        OverlayKeyPhase::Down => self.replayed_down.insert(key.physical),
                        OverlayKeyPhase::Repeat => self.replayed_down.contains(&key.physical),
                        OverlayKeyPhase::Up => self.replayed_down.remove(&key.physical),
                    };
                    if replay {
                        output.replay.push(ViewerFallback::Key(plan));
                    }
                }
                Input::Pointer(event) => {
                    self.note_pointer_fallback(&event);
                    output.replay.push(ViewerFallback::Pointer(event));
                }
            }
        }
    }

    fn note_pointer_fallback(&mut self, event: &UiEvent) {
        match event {
            UiEvent::MouseDown { .. } => self.widget_owns_left = true,
            UiEvent::MouseUp { .. } => self.widget_owns_left = false,
            _ => {}
        }
    }

    fn wait_for_authoring_frame(&mut self, host: &AppUiHost) -> bool {
        let Some(author) = host.openfx_pointer_author_target() else {
            return false;
        };
        self.replacement = Some((author, Instant::now() + Duration::from_secs(2)));
        true
    }
}

fn redraw_requested(completion: &OpenFxOverlayCompletion) -> bool {
    matches!(completion.result, OverlayResult::Input { redraw: true, .. })
}

fn key_payload(key: &Key, location: KeyLocation, text: Option<&str>) -> (i32, String) {
    // OFX uses X11 KeySyms for named and Latin-1 keys. Character content is
    // independently carried by kOfxPropKeyString, including non-Latin text.
    let right = i32::from(location == KeyLocation::Right);
    let symbol = match key {
        Key::Character(logical) => {
            let mut chars = logical.chars();
            match (chars.next(), chars.next()) {
                (Some(ch), None)
                    if (' '..='~').contains(&ch) || ('\u{a0}'..='\u{ff}').contains(&ch) =>
                {
                    ch as i32
                }
                _ => 0,
            }
        }
        Key::Named(named) => match named {
            NamedKey::Backspace => 0xff08,
            NamedKey::Tab => 0xff09,
            NamedKey::Enter if location == KeyLocation::Numpad => 0xff8d,
            NamedKey::Enter => 0xff0d,
            NamedKey::Pause => 0xff13,
            NamedKey::ScrollLock => 0xff14,
            NamedKey::Escape => 0xff1b,
            NamedKey::Space => 0x20,
            NamedKey::Home => 0xff50,
            NamedKey::ArrowLeft => 0xff51,
            NamedKey::ArrowUp => 0xff52,
            NamedKey::ArrowRight => 0xff53,
            NamedKey::ArrowDown => 0xff54,
            NamedKey::PageUp => 0xff55,
            NamedKey::PageDown => 0xff56,
            NamedKey::End => 0xff57,
            NamedKey::PrintScreen => 0xff61,
            NamedKey::Insert => 0xff63,
            NamedKey::ContextMenu => 0xff67,
            NamedKey::NumLock => 0xff7f,
            NamedKey::F1 => 0xffbe,
            NamedKey::F2 => 0xffbf,
            NamedKey::F3 => 0xffc0,
            NamedKey::F4 => 0xffc1,
            NamedKey::F5 => 0xffc2,
            NamedKey::F6 => 0xffc3,
            NamedKey::F7 => 0xffc4,
            NamedKey::F8 => 0xffc5,
            NamedKey::F9 => 0xffc6,
            NamedKey::F10 => 0xffc7,
            NamedKey::F11 => 0xffc8,
            NamedKey::F12 => 0xffc9,
            NamedKey::Shift => 0xffe1 + right,
            NamedKey::Control => 0xffe3 + right,
            NamedKey::CapsLock => 0xffe5,
            NamedKey::Meta => 0xffe7 + right,
            NamedKey::Alt => 0xffe9 + right,
            NamedKey::Super => 0xffeb + right,
            NamedKey::Delete => 0xffff,
            _ => 0,
        },
        _ => 0,
    };
    let text =
        text.filter(|text| !text.chars().any(char::is_control))
            .unwrap_or_else(|| match key {
                Key::Character(logical) if !logical.chars().any(char::is_control) => {
                    logical.as_str()
                }
                Key::Named(NamedKey::Space) => " ",
                _ => "",
            });
    (symbol, text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_payload_respects_ofx_symbol_and_text_independently() {
        assert_eq!(
            key_payload(
                &Key::Named(NamedKey::Enter),
                KeyLocation::Numpad,
                Some("\r")
            ),
            (0xff8d, String::new())
        );
        assert_eq!(
            key_payload(
                &Key::Named(NamedKey::Enter),
                KeyLocation::Standard,
                Some("\r")
            ),
            (0xff0d, String::new())
        );
        assert_eq!(
            key_payload(
                &Key::Character("β".into()),
                KeyLocation::Standard,
                Some("β")
            ),
            (0, "β".into())
        );
        assert_eq!(
            key_payload(&Key::Character("é".into()), KeyLocation::Standard, None),
            (0xe9, "é".into())
        );
        assert_eq!(
            key_payload(&Key::Named(NamedKey::Shift), KeyLocation::Right, None),
            (0xffe2, String::new())
        );
    }
}
