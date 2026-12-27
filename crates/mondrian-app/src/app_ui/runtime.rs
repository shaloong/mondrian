//! Runtime glue for the custom winit UI shells.
//!
//! Widgets express side effects as `EventRequests`; this module is the app
//! shell adapter that applies those requests to winit and platform services.

#![allow(deprecated)]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use mondrian_core::Color;
use mondrian_editor_state::Action;
use mondrian_platform::{DesktopEyedropper, DesktopPoint, DesktopRgba8};
use mondrian_ui_core::tree::WidgetTreeView;
use mondrian_ui_core::types::{
    DragPayload, EventResult, KeyCode, Modifiers, MouseButton, Point, Rect, SplitDirection, UiEvent,
};
use mondrian_ui_core::widget::{CursorRequest, DrawCommandEncoder, ImeRequest, PaintContext};
use mondrian_ui_core::Widget;
use mondrian_ui_events::{EventRouteDiagnostics, EventRouter};
use mondrian_ui_theme::Theme;
use mondrian_ui_tooltip::TooltipWidget;
use winit::event::{
    ElementState, Ime, KeyEvent, MouseButton as WinitMouseButton, MouseScrollDelta,
};
use winit::event_loop::{ActiveEventLoop, ControlFlow};
use winit::keyboard::{Key, NamedKey};

/// One Window's only UI coordinate conversion: winit/surface pixels versus
/// widget layout points. Query the Window again after a monitor-scale change.
#[derive(Debug, Clone, Copy)]
pub struct UiWindowCoordinates {
    pixels_per_point: f32,
}

impl UiWindowCoordinates {
    pub fn from_window(window: &winit::window::Window) -> Self {
        Self::new(window.scale_factor())
    }

    pub fn new(scale_factor: f64) -> Self {
        assert!(scale_factor.is_finite() && scale_factor > 0.0);
        Self { pixels_per_point: scale_factor as f32 }
    }

    pub const fn pixels_per_point(self) -> f32 {
        self.pixels_per_point
    }

    pub fn bounds(self, physical: winit::dpi::PhysicalSize<u32>) -> Rect {
        Rect::new(
            0.0,
            0.0,
            physical.width as f32 / self.pixels_per_point,
            physical.height as f32 / self.pixels_per_point,
        )
    }

    pub fn point(self, physical: winit::dpi::PhysicalPosition<f64>) -> Point {
        Point::new(
            (physical.x / f64::from(self.pixels_per_point)) as f32,
            (physical.y / f64::from(self.pixels_per_point)) as f32,
        )
    }

    pub fn scroll_delta(self, delta: MouseScrollDelta) -> f32 {
        self.scroll_axes(delta).1
    }

    pub(super) fn scroll_axes(self, delta: MouseScrollDelta) -> (f32, f32) {
        match delta {
            MouseScrollDelta::LineDelta(x, y) => (-x * 20.0, -y * 20.0),
            MouseScrollDelta::PixelDelta(position) => (
                -(position.x as f32) / self.pixels_per_point,
                -(position.y as f32) / self.pixels_per_point,
            ),
        }
    }

    fn physical_point(self, point: Point) -> winit::dpi::PhysicalPosition<f64> {
        winit::dpi::PhysicalPosition::new(
            f64::from(point.x * self.pixels_per_point),
            f64::from(point.y * self.pixels_per_point),
        )
    }
}

/// Winit-backed runtime state shared by custom UI app shells.
pub struct WinitUiRuntime {
    eyedropper: DesktopEyedropper,
    tooltip: TooltipWidget,
    widget_cursor: Option<CursorRequest>,
    last_timer_tick: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShellOverlayLayer {
    Eyedropper,
    Tooltip,
}

impl Default for WinitUiRuntime {
    fn default() -> Self {
        Self {
            eyedropper: DesktopEyedropper::new(),
            tooltip: TooltipWidget::new(),
            widget_cursor: None,
            last_timer_tick: Instant::now(),
        }
    }
}

impl WinitUiRuntime {
    /// Create runtime state with no active platform sessions.
    pub fn new() -> Self {
        Self::default()
    }

    /// End transient native input sessions when replacing the visible widget root.
    // Windows reuses the native window; other backends replace this Runtime.
    #[cfg(windows)]
    pub(crate) fn reset_for_root_change(&mut self, window: &winit::window::Window) {
        self.eyedropper.cancel();
        self.tooltip = TooltipWidget::new();
        self.widget_cursor = None;
        window.set_ime_allowed(false);
        window.set_cursor(winit::window::CursorIcon::Default);
    }

    /// Whether a platform eyedropper session is active.
    pub fn is_eyedropper_active(&self) -> bool {
        self.eyedropper.is_active()
    }

    /// Current preview color for shell-rendered eyedropper affordances.
    pub fn eyedropper_preview_color(&self) -> Color {
        desktop_sample_to_ui_color(self.eyedropper.preview_color())
    }

    /// Latest cursor requested by routed widgets.
    ///
    /// This is transient pointer state: pointer and drag events that do not
    /// request a cursor clear the previous widget request.
    pub fn widget_cursor_request(&self) -> Option<CursorRequest> {
        self.widget_cursor
    }

    /// Route one UI event through the framework and apply shell side effects.
    pub fn route_window_event(
        &mut self,
        window: &winit::window::Window,
        router: &mut EventRouter,
        root: &mut dyn Widget,
        event: UiEvent,
        dispatch: &dyn Fn(Action),
    ) -> EventResult {
        self.tick_tooltip(window, router);
        let tooltip_was_visible = router.current_tooltip().is_some();
        let updates_cursor = event_updates_widget_cursor(&event);
        let mut tree = WidgetTreeView::new(root);
        let result = router.route(event, &mut tree, dispatch);
        self.apply_router_requests(window, router, tooltip_was_visible, updates_cursor);
        log_route_diagnostics(router.take_diagnostics());
        result
    }

    /// Apply a native focus request through the existing router.
    pub fn focus_native_widget(
        &mut self,
        window: &winit::window::Window,
        router: &mut EventRouter,
        root: &mut dyn Widget,
        widget_id: mondrian_ui_core::types::WidgetId,
        dispatch: &dyn Fn(Action),
    ) -> bool {
        let mut tree = WidgetTreeView::new(root);
        let focused = router.focus_widget(&mut tree, widget_id, dispatch);
        if focused {
            self.apply_router_requests(window, router, false, false);
        }
        focused
    }

    /// Route one winit keyboard event through the custom UI event model.
    pub fn route_keyboard_input(
        &mut self,
        window: &winit::window::Window,
        router: &mut EventRouter,
        root: &mut dyn Widget,
        event: &KeyEvent,
        modifiers: &mut Modifiers,
        dispatch: &dyn Fn(Action),
    ) -> EventResult {
        self.route_keyboard_plan(
            window,
            router,
            root,
            KeyboardRoutePlan::from_event(event, modifiers),
            dispatch,
        )
    }

    pub(super) fn route_keyboard_plan(
        &mut self,
        window: &winit::window::Window,
        router: &mut EventRouter,
        root: &mut dyn Widget,
        plan: KeyboardRoutePlan,
        dispatch: &dyn Fn(Action),
    ) -> EventResult {
        let mut result = EventResult::Ignored;
        if let Some(key_event) = plan.key_event {
            result =
                self.route_window_event(window, router, root, key_event.into_ui_event(), dispatch);
        }

        if let Some(text) = plan.text_input {
            let text_result =
                self.route_window_event(window, router, root, UiEvent::TextInput(text), dispatch);
            if text_result == EventResult::Handled {
                result = EventResult::Handled;
            }
        }

        result
    }

    /// Route one winit IME event through the custom UI event model.
    pub fn route_ime_event(
        &mut self,
        window: &winit::window::Window,
        router: &mut EventRouter,
        root: &mut dyn Widget,
        event: Ime,
        dispatch: &dyn Fn(Action),
    ) -> EventResult {
        match winit_ime_to_ui_event(event) {
            Some(event) => self.route_window_event(window, router, root, event, dispatch),
            None => EventResult::Ignored,
        }
    }

    /// Route a native file-hover event into the UI drag/drop model.
    pub fn route_hovered_file(
        &mut self,
        window: &winit::window::Window,
        router: &mut EventRouter,
        root: &mut dyn Widget,
        path: PathBuf,
        position: Point,
        dispatch: &dyn Fn(Action),
    ) -> EventResult {
        self.route_window_event(
            window,
            router,
            root,
            UiEvent::DragEnter { payload: DragPayload::File(vec![path]), position },
            dispatch,
        )
    }

    /// Route a native file-hover cancellation into the UI drag/drop model.
    pub fn route_hovered_file_cancelled(
        &mut self,
        window: &winit::window::Window,
        router: &mut EventRouter,
        root: &mut dyn Widget,
        dispatch: &dyn Fn(Action),
    ) -> EventResult {
        self.route_window_event(window, router, root, UiEvent::DragLeave, dispatch)
    }

    /// Route a native file-drop event into the UI drag/drop model.
    pub fn route_dropped_file(
        &mut self,
        window: &winit::window::Window,
        router: &mut EventRouter,
        root: &mut dyn Widget,
        path: PathBuf,
        position: Point,
        dispatch: &dyn Fn(Action),
    ) -> EventResult {
        self.route_window_event(
            window,
            router,
            root,
            UiEvent::Drop { payload: DragPayload::File(vec![path]), position },
            dispatch,
        )
    }

    /// Update eyedropper preview from a window-local pointer position.
    pub fn update_eyedropper_preview_at_window_point(
        &mut self,
        window: &winit::window::Window,
        point: Point,
    ) {
        if !self.eyedropper.is_active() {
            return;
        }
        if let Some(screen) = window_to_desktop_point(window, point) {
            let _ = self.eyedropper.update_preview(screen);
        }
    }

    /// Finish an active eyedropper session at a window-local pointer position.
    pub fn finish_eyedropper_at_window_point(
        &mut self,
        window: &winit::window::Window,
        router: &mut EventRouter,
        root: &mut dyn Widget,
        point: Point,
        dispatch: &dyn Fn(Action),
    ) {
        let screen = window_to_desktop_point(window, point)
            .unwrap_or_else(|| DesktopPoint::new(point.x.round() as i32, point.y.round() as i32));
        let color = desktop_sample_to_ui_color(self.eyedropper.finish_at(screen));
        let _ = self.route_window_event(
            window,
            router,
            root,
            UiEvent::EyedropperSample { color },
            dispatch,
        );
    }

    /// Poll global eyedropper state for cross-window sampling.
    pub fn poll_eyedropper(
        &mut self,
        window: &winit::window::Window,
        router: &mut EventRouter,
        root: &mut dyn Widget,
        last_cursor: &mut Point,
        modifiers: Modifiers,
        dispatch: &dyn Fn(Action),
    ) {
        if !self.eyedropper.is_active() {
            return;
        }

        if let Some(screen) = self.eyedropper.poll_global_cursor()
            && let Some(local) = desktop_to_window_point(window, screen)
        {
            *last_cursor = local;
            let _ = self.route_window_event(
                window,
                router,
                root,
                UiEvent::MouseMove { position: *last_cursor, modifiers },
                dispatch,
            );
        }

        if let Some((screen, color)) = self.eyedropper.poll_global_primary_press() {
            if let Some(local) = desktop_to_window_point(window, screen) {
                *last_cursor = local;
            }
            let _ = self.route_window_event(
                window,
                router,
                root,
                UiEvent::EyedropperSample { color: desktop_sample_to_ui_color(color) },
                dispatch,
            );
        }
    }

    /// Paint shell-owned overlays after the widget tree overlay pass.
    pub fn paint_shell_overlays(
        &mut self,
        encoder: &mut dyn DrawCommandEncoder,
        theme: &Theme,
        clip_rect: Rect,
        cursor: Point,
        router: &EventRouter,
        pixels_per_point: f32,
    ) {
        let tooltip_visible = router.current_tooltip().is_some();
        if let Some(state) = router.current_tooltip().cloned() {
            self.tooltip.update_state(state);
        } else {
            self.tooltip.clear();
        }

        for layer in shell_overlay_layers(self.eyedropper.is_active(), tooltip_visible) {
            match layer {
                ShellOverlayLayer::Eyedropper => {
                    paint_eyedropper_overlay(
                        encoder,
                        theme,
                        cursor,
                        desktop_sample_to_ui_color(self.eyedropper.preview_color()),
                    );
                }
                ShellOverlayLayer::Tooltip => {
                    let mut ctx = PaintContext { encoder, theme, clip_rect, pixels_per_point };
                    self.tooltip.paint_overlay(&mut ctx);
                }
            }
        }
    }

    /// Advance shell timers and schedule the next native wakeup if needed.
    pub fn drive_timers(
        &mut self,
        window: &winit::window::Window,
        router: &mut EventRouter,
        elwt: &ActiveEventLoop,
    ) {
        self.tick_tooltip(window, router);
        if let Some(ms) = router.next_tooltip_update_in_ms() {
            let now = Instant::now();
            if ms == 0 {
                elwt.set_control_flow(ControlFlow::Poll);
            } else {
                elwt.set_control_flow(ControlFlow::WaitUntil(now + Duration::from_millis(ms)));
            }
        }
    }

    fn tick_tooltip(&mut self, window: &winit::window::Window, router: &mut EventRouter) {
        if self.advance_tooltip_timer(router, Instant::now()) {
            window.request_redraw();
        }
    }

    fn advance_tooltip_timer(&mut self, router: &mut EventRouter, now: Instant) -> bool {
        let delta_ms = now
            .saturating_duration_since(self.last_timer_tick)
            .as_millis()
            .min(u128::from(u64::MAX)) as u64;
        // Advance only the milliseconds consumed by the router. Frequent
        // events must not discard the fractional remainder of its delay.
        self.last_timer_tick += Duration::from_millis(delta_ms);
        let tooltip_was_visible = router.current_tooltip().is_some();
        router.update_tooltip(delta_ms);
        // The timer only reveals delayed tooltips. An unchanged visible tooltip
        // must not request another redraw and keep the native event loop awake.
        tooltip_was_visible != router.current_tooltip().is_some()
    }

    fn apply_router_requests(
        &mut self,
        window: &winit::window::Window,
        router: &mut EventRouter,
        tooltip_was_visible: bool,
        event_updates_cursor: bool,
    ) {
        if tooltip_was_visible && router.current_tooltip().is_none() {
            window.request_redraw();
        }
        if let Some(request) = router.take_ime_request() {
            apply_ime_request(window, request);
        }
        if let Some(cursor) = router.take_cursor_request() {
            self.widget_cursor = Some(cursor);
            apply_cursor_request(window, cursor);
        } else if event_updates_cursor {
            self.widget_cursor = None;
        }
        if let Some(request) = router.take_eyedropper_request() {
            if request.active {
                let fallback = request
                    .hotspot
                    .and_then(|point| window_to_desktop_point(window, point))
                    .or_else(|| window_to_desktop_point(window, Point::ZERO))
                    .unwrap_or_else(|| DesktopPoint::new(0, 0));
                self.eyedropper.begin_at_cursor_or(fallback);
            } else {
                self.eyedropper.cancel();
            }
        }
        if router.take_repaint_request() {
            window.request_redraw();
        }
    }
}

fn desktop_sample_to_ui_color(sample: DesktopRgba8) -> Color {
    Color {
        r: f32::from(sample.r) / 255.0,
        g: f32::from(sample.g) / 255.0,
        b: f32::from(sample.b) / 255.0,
        a: f32::from(sample.a) / 255.0,
    }
}

fn shell_overlay_layers(eyedropper_active: bool, tooltip_visible: bool) -> Vec<ShellOverlayLayer> {
    let mut layers = Vec::with_capacity(2);
    if eyedropper_active {
        layers.push(ShellOverlayLayer::Eyedropper);
    }
    if tooltip_visible {
        layers.push(ShellOverlayLayer::Tooltip);
    }
    layers
}

fn log_route_diagnostics(diagnostics: EventRouteDiagnostics) {
    if !diagnostics.has_events() {
        return;
    }

    if diagnostics.stale_captured_widgets > 0
        || diagnostics.stale_hovered_widgets > 0
        || diagnostics.stale_drag_targets > 0
        || diagnostics.stale_focused_widgets > 0
        || diagnostics.unfocusable_focused_widgets > 0
        || diagnostics.overlay_capture_preemptions > 0
    {
        tracing::warn!(
            stale_captured_widgets = diagnostics.stale_captured_widgets,
            stale_hovered_widgets = diagnostics.stale_hovered_widgets,
            stale_drag_targets = diagnostics.stale_drag_targets,
            stale_focused_widgets = diagnostics.stale_focused_widgets,
            unfocusable_focused_widgets = diagnostics.unfocusable_focused_widgets,
            overlay_capture_preemptions = diagnostics.overlay_capture_preemptions,
            "app UI event router repaired route state"
        );
    }

    if diagnostics.unmatched_shortcut_chords > 0 {
        tracing::debug!(
            unmatched_shortcut_chords = diagnostics.unmatched_shortcut_chords,
            "app UI event router left shortcut-like chords unhandled"
        );
    }
}

/// Convert a winit IME event into Mondrian's platform-neutral UI event.
///
/// Winit reports composition cancellation as `Ime::Disabled`; the app UI
/// model keeps that distinct from an empty preedit update so widgets can clear
/// local composition state without treating a sentinel string as protocol.
pub fn winit_ime_to_ui_event(event: Ime) -> Option<UiEvent> {
    match event {
        Ime::Commit(text) => Some(UiEvent::ImeCommit(text)),
        Ime::Preedit(text, _cursor) => Some(UiEvent::ImePreedit(text)),
        Ime::Disabled => Some(UiEvent::ImeCancel),
        Ime::Enabled => None,
    }
}

/// Convert winit logical keys into Mondrian UI key codes.
pub fn winit_key_to_keycode(key: &Key) -> Option<KeyCode> {
    match key {
        Key::Named(named) => match named {
            NamedKey::Backspace => Some(KeyCode::Backspace),
            NamedKey::Delete => Some(KeyCode::Delete),
            NamedKey::ArrowLeft => Some(KeyCode::Left),
            NamedKey::ArrowRight => Some(KeyCode::Right),
            NamedKey::ArrowUp => Some(KeyCode::Up),
            NamedKey::ArrowDown => Some(KeyCode::Down),
            NamedKey::Home => Some(KeyCode::Home),
            NamedKey::End => Some(KeyCode::End),
            NamedKey::PageUp => Some(KeyCode::PageUp),
            NamedKey::PageDown => Some(KeyCode::PageDown),
            NamedKey::Enter => Some(KeyCode::Enter),
            NamedKey::Space => Some(KeyCode::Space),
            NamedKey::Tab => Some(KeyCode::Tab),
            NamedKey::Escape => Some(KeyCode::Escape),
            NamedKey::F1 => Some(KeyCode::F1),
            NamedKey::F2 => Some(KeyCode::F2),
            NamedKey::F3 => Some(KeyCode::F3),
            NamedKey::F4 => Some(KeyCode::F4),
            NamedKey::F5 => Some(KeyCode::F5),
            NamedKey::F6 => Some(KeyCode::F6),
            NamedKey::F7 => Some(KeyCode::F7),
            NamedKey::F8 => Some(KeyCode::F8),
            NamedKey::F9 => Some(KeyCode::F9),
            NamedKey::F10 => Some(KeyCode::F10),
            NamedKey::F11 => Some(KeyCode::F11),
            NamedKey::F12 => Some(KeyCode::F12),
            _ => None,
        },
        Key::Character(ch) if ch.as_str() == " " => Some(KeyCode::Space),
        Key::Character(ch) => match ch.as_str().to_ascii_lowercase().as_str() {
            "a" => Some(KeyCode::A),
            "b" => Some(KeyCode::B),
            "c" => Some(KeyCode::C),
            "d" => Some(KeyCode::D),
            "e" => Some(KeyCode::E),
            "f" => Some(KeyCode::F),
            "g" => Some(KeyCode::G),
            "h" => Some(KeyCode::H),
            "i" => Some(KeyCode::I),
            "j" => Some(KeyCode::J),
            "k" => Some(KeyCode::K),
            "l" => Some(KeyCode::L),
            "m" => Some(KeyCode::M),
            "n" => Some(KeyCode::N),
            "o" => Some(KeyCode::O),
            "p" => Some(KeyCode::P),
            "q" => Some(KeyCode::Q),
            "r" => Some(KeyCode::R),
            "s" => Some(KeyCode::S),
            "t" => Some(KeyCode::T),
            "u" => Some(KeyCode::U),
            "v" => Some(KeyCode::V),
            "w" => Some(KeyCode::W),
            "x" => Some(KeyCode::X),
            "y" => Some(KeyCode::Y),
            "z" => Some(KeyCode::Z),
            "0" => Some(KeyCode::Digit0),
            "1" => Some(KeyCode::Digit1),
            "2" => Some(KeyCode::Digit2),
            "3" => Some(KeyCode::Digit3),
            "4" => Some(KeyCode::Digit4),
            "5" => Some(KeyCode::Digit5),
            "6" => Some(KeyCode::Digit6),
            "7" => Some(KeyCode::Digit7),
            "8" => Some(KeyCode::Digit8),
            "9" => Some(KeyCode::Digit9),
            _ => None,
        },
        _ => None,
    }
}

/// Convert a winit mouse button into Mondrian's UI mouse button model.
pub fn winit_mouse_button_to_ui_button(button: WinitMouseButton) -> MouseButton {
    match button {
        WinitMouseButton::Left => MouseButton::Left,
        WinitMouseButton::Right => MouseButton::Right,
        WinitMouseButton::Middle => MouseButton::Middle,
        WinitMouseButton::Back => MouseButton::Back,
        WinitMouseButton::Forward => MouseButton::Forward,
        WinitMouseButton::Other(code) => MouseButton::Other(code),
    }
}

/// Convert winit's authoritative modifier snapshot into Mondrian UI modifiers.
pub fn winit_modifiers_to_ui_modifiers(modifiers: winit::event::Modifiers) -> Modifiers {
    let state = modifiers.state();
    Modifiers {
        ctrl: state.control_key(),
        alt: state.alt_key(),
        shift: state.shift_key(),
        meta: state.super_key(),
    }
}

/// Choose the shell cursor icon from transient UI state.
///
/// Priority is global sampling first, routed widget requests second, splitter
/// resize affordances third, then focused text editing. The bins provide state;
/// the runtime owns the precedence so demo and app shells do not drift.
pub fn winit_cursor_icon_for_ui_state(
    eyedropper_active: bool,
    widget_cursor: Option<CursorRequest>,
    splitter_direction: Option<SplitDirection>,
    focused_text: bool,
) -> winit::window::CursorIcon {
    if eyedropper_active {
        return winit::window::CursorIcon::Crosshair;
    }
    if let Some(cursor) = widget_cursor {
        return winit_cursor_icon_for_request(cursor);
    }
    match splitter_direction {
        Some(SplitDirection::Horizontal) => winit::window::CursorIcon::ColResize,
        Some(SplitDirection::Vertical) => winit::window::CursorIcon::RowResize,
        None if focused_text => winit::window::CursorIcon::Text,
        None => winit::window::CursorIcon::Default,
    }
}

fn event_updates_widget_cursor(event: &UiEvent) -> bool {
    matches!(
        event,
        UiEvent::MouseMove { .. }
            | UiEvent::MouseDown { .. }
            | UiEvent::MouseUp { .. }
            | UiEvent::MouseWheel { .. }
            | UiEvent::DragEnter { .. }
            | UiEvent::DragOver { .. }
            | UiEvent::Drop { .. }
            | UiEvent::FocusLost
    )
}

fn winit_cursor_icon_for_request(cursor: CursorRequest) -> winit::window::CursorIcon {
    match cursor {
        CursorRequest::Crosshair => winit::window::CursorIcon::Crosshair,
        CursorRequest::Default => winit::window::CursorIcon::Default,
        CursorRequest::Grab => winit::window::CursorIcon::Grab,
        CursorRequest::Grabbing => winit::window::CursorIcon::Grabbing,
        CursorRequest::EwResize => winit::window::CursorIcon::EwResize,
        CursorRequest::NsResize => winit::window::CursorIcon::NsResize,
        CursorRequest::Text => winit::window::CursorIcon::Text,
    }
}

fn update_modifiers_from_key(key: &Key, pressed: bool, modifiers: &mut Modifiers) {
    match key {
        Key::Named(NamedKey::Control) => modifiers.ctrl = pressed,
        Key::Named(NamedKey::Alt) | Key::Named(NamedKey::AltGraph) => modifiers.alt = pressed,
        Key::Named(NamedKey::Shift) => modifiers.shift = pressed,
        Key::Named(NamedKey::Super | NamedKey::Meta | NamedKey::Hyper) => {
            modifiers.meta = pressed;
        }
        _ => {}
    }
}

fn printable_key_text(text: Option<&str>) -> Option<String> {
    let text = text?;
    (!text.is_empty() && !text.chars().any(char::is_control)).then(|| text.to_string())
}

fn should_route_printable_text(modifiers: Modifiers) -> bool {
    !modifiers.ctrl && !modifiers.meta
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct KeyboardRoutePlan {
    key_event: Option<RoutedKeyEvent>,
    text_input: Option<String>,
}

impl KeyboardRoutePlan {
    pub(super) fn from_event(event: &KeyEvent, modifiers: &mut Modifiers) -> Self {
        let pressed = event.state == ElementState::Pressed;
        update_modifiers_from_key(&event.logical_key, pressed, modifiers);
        let key = &event.logical_key;
        #[cfg(windows)]
        let fallback = {
            use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;
            needs_shortcut_key_fallback(key, *modifiers).then(|| event.key_without_modifiers())
        };
        #[cfg(windows)]
        let key = fallback.as_ref().unwrap_or(key);
        keyboard_route_plan(key, event.text.as_deref(), pressed, *modifiers)
    }
}

// Ctrl+Alt can select an undefined AltGr mapping on Windows. Recover the
// layout's base key for shortcuts without stealing printable AltGr input.
#[cfg(windows)]
fn needs_shortcut_key_fallback(key: &Key, modifiers: Modifiers) -> bool {
    modifiers.ctrl
        && modifiers.alt
        && (matches!(key, Key::Unidentified(_))
            || matches!(key, Key::Character(text) if text.chars().all(char::is_control)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RoutedKeyEvent {
    Down { key: KeyCode, modifiers: Modifiers },
    Up { key: KeyCode, modifiers: Modifiers },
}

impl RoutedKeyEvent {
    fn into_ui_event(self) -> UiEvent {
        match self {
            Self::Down { key, modifiers } => UiEvent::KeyDown { key, modifiers },
            Self::Up { key, modifiers } => UiEvent::KeyUp { key, modifiers },
        }
    }
}

pub(super) fn keyboard_route_plan(
    key: &Key,
    text: Option<&str>,
    pressed: bool,
    modifiers: Modifiers,
) -> KeyboardRoutePlan {
    let key_event = winit_key_to_keycode(key).map(|key| {
        if pressed {
            RoutedKeyEvent::Down { key, modifiers }
        } else {
            RoutedKeyEvent::Up { key, modifiers }
        }
    });
    let text_input = (pressed && should_route_printable_text(modifiers))
        .then(|| printable_key_text(text))
        .flatten();

    KeyboardRoutePlan { key_event, text_input }
}

/// Paint the shell-owned eyedropper magnifier.
pub fn paint_eyedropper_overlay(
    encoder: &mut dyn DrawCommandEncoder,
    theme: &Theme,
    cursor: Point,
    preview: Color,
) {
    encoder.draw_rect(
        Rect::new(cursor.x - 47.0, cursor.y - 67.0, 96.0, 96.0),
        theme.colors.eyedropper_overlay,
        48.0,
    );
    encoder.draw_rect(
        Rect::new(cursor.x - 41.0, cursor.y - 61.0, 84.0, 84.0),
        preview,
        42.0,
    );
    encoder.draw_rect(
        Rect::new(cursor.x - 2.0, cursor.y - 62.0, 4.0, 4.0),
        theme.colors.color_handle_inner,
        2.0,
    );
}

fn apply_cursor_request(window: &winit::window::Window, cursor: CursorRequest) {
    window.set_cursor_icon(winit_cursor_icon_for_request(cursor));
}

fn apply_ime_request(window: &winit::window::Window, request: ImeRequest) {
    window.set_ime_allowed(request.enabled);
    if request.enabled
        && let Some(area) = request.cursor_area
    {
        let coordinates = UiWindowCoordinates::from_window(window);
        let scale = coordinates.pixels_per_point();
        window.set_ime_cursor_area(
            coordinates.physical_point(Point::new(area.x, area.y)),
            winit::dpi::PhysicalSize::new(
                (area.width * scale).max(1.0).ceil() as u32,
                (area.height * scale).max(1.0).ceil() as u32,
            ),
        );
    }
}

fn window_to_desktop_point(window: &winit::window::Window, point: Point) -> Option<DesktopPoint> {
    let origin = window.inner_position().ok()?;
    let physical = UiWindowCoordinates::from_window(window).physical_point(point);
    Some(DesktopPoint::new(
        origin.x + physical.x.round() as i32,
        origin.y + physical.y.round() as i32,
    ))
}

fn desktop_to_window_point(window: &winit::window::Window, point: DesktopPoint) -> Option<Point> {
    let origin = window.inner_position().ok()?;
    Some(
        UiWindowCoordinates::from_window(window).point(winit::dpi::PhysicalPosition::new(
            f64::from(point.x - origin.x),
            f64::from(point.y - origin.y),
        )),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_ui_core::widget::DrawCommandEncoder;

    #[test]
    fn tooltip_timer_redraws_once_when_delayed_tooltip_appears() {
        use mondrian_ui_core::tooltip::TooltipManager;

        let mut tooltip = mondrian_ui_tooltip::TooltipManagerImpl::new(450);
        tooltip.show("Play".into(), Point::new(10.0, 20.0));
        let mut router = EventRouter::with_platform_and_tooltip(
            mondrian_ui_core::types::WidgetId::new(),
            Box::new(mondrian_platform::NoopPlatformService),
            Box::new(tooltip),
        );

        let mut runtime = WinitUiRuntime::new();
        let started = runtime.last_timer_tick;
        // Frequent native events still accumulate the real 450 ms delay.
        for tick in 1..4_500 {
            let observed_at = started + Duration::from_micros(tick * 100);
            assert!(!runtime.advance_tooltip_timer(&mut router, observed_at));
        }
        assert!(runtime.advance_tooltip_timer(&mut router, started + Duration::from_millis(450)));
        assert_eq!(router.current_tooltip().unwrap().text, "Play");
        assert_eq!(router.next_tooltip_update_in_ms(), None);
        for tick in 4_501..5_500 {
            let observed_at = started + Duration::from_micros(tick * 100);
            assert!(!runtime.advance_tooltip_timer(&mut router, observed_at));
        }
        assert!(router.current_tooltip().is_some());
    }

    #[test]
    fn retina_window_coordinates_keep_layout_and_hit_testing_in_points() {
        let coordinates = UiWindowCoordinates::new(2.0);
        assert_eq!(
            coordinates.bounds(winit::dpi::PhysicalSize::new(2880, 1720)),
            Rect::new(0.0, 0.0, 1440.0, 860.0)
        );
        assert_eq!(
            coordinates.point(winit::dpi::PhysicalPosition::new(320.0, 160.0)),
            Point::new(160.0, 80.0)
        );
        assert_eq!(
            coordinates.physical_point(Point::new(160.0, 80.0)),
            winit::dpi::PhysicalPosition::new(320.0, 160.0)
        );
    }

    #[derive(Default)]
    struct RecordingEncoder {
        rect_colors: Vec<Color>,
    }

    impl DrawCommandEncoder for RecordingEncoder {
        fn push_clip(&mut self, _bounds: Rect) {}
        fn pop_clip(&mut self) {}

        fn draw_rect(&mut self, _bounds: Rect, color: Color, _corner_radius: f32) {
            self.rect_colors.push(color);
        }

        fn draw_line(&mut self, _start: Point, _end: Point, _width: f32, _color: Color) {}
        fn draw_text(&mut self, _text: &str, _font_size: f32, _position: Point, _color: Color) {}
        fn push_translate(&mut self, _offset: glam::Vec2) {}
        fn pop_transform(&mut self) {}
    }

    #[test]
    fn maps_named_navigation_keys() {
        assert_eq!(
            winit_key_to_keycode(&Key::Named(NamedKey::Escape)),
            Some(KeyCode::Escape)
        );
        assert_eq!(
            winit_key_to_keycode(&Key::Named(NamedKey::ArrowLeft)),
            Some(KeyCode::Left)
        );
        assert_eq!(
            winit_key_to_keycode(&Key::Named(NamedKey::F12)),
            Some(KeyCode::F12)
        );
    }

    #[test]
    fn maps_uppercase_character_shortcuts() {
        assert_eq!(
            winit_key_to_keycode(&Key::Character("A".into())),
            Some(KeyCode::A)
        );
        assert_eq!(
            winit_key_to_keycode(&Key::Character("z".into())),
            Some(KeyCode::Z)
        );
        assert_eq!(
            winit_key_to_keycode(&Key::Character("5".into())),
            Some(KeyCode::Digit5)
        );
    }

    #[test]
    fn maps_character_space_as_space_key() {
        assert_eq!(
            winit_key_to_keycode(&Key::Character(" ".into())),
            Some(KeyCode::Space)
        );
        assert_eq!(printable_key_text(Some(" ")).as_deref(), Some(" "));
    }

    #[test]
    fn printable_text_rejects_control_sequences() {
        assert_eq!(printable_key_text(Some("你")).as_deref(), Some("你"));
        assert!(printable_key_text(Some("\u{8}")).is_none());
        assert!(printable_key_text(Some("")).is_none());
        assert!(printable_key_text(None).is_none());
    }

    #[test]
    fn winit_ime_conversion_preserves_commit_preedit_cancel_semantics() {
        assert!(matches!(
            winit_ime_to_ui_event(Ime::Commit("你".into())),
            Some(UiEvent::ImeCommit(text)) if text == "你"
        ));
        assert!(matches!(
            winit_ime_to_ui_event(Ime::Preedit("ni".into(), Some((0, 2)))),
            Some(UiEvent::ImePreedit(text)) if text == "ni"
        ));
        assert!(matches!(
            winit_ime_to_ui_event(Ime::Disabled),
            Some(UiEvent::ImeCancel)
        ));
        assert!(winit_ime_to_ui_event(Ime::Enabled).is_none());
    }

    #[test]
    fn printable_text_routing_ignores_shortcut_modifiers() {
        assert!(should_route_printable_text(Modifiers::none()));
        assert!(should_route_printable_text(Modifiers::shift()));
        assert!(should_route_printable_text(Modifiers {
            alt: true,
            ..Modifiers::none()
        }));
        assert!(!should_route_printable_text(Modifiers::ctrl()));
        assert!(!should_route_printable_text(Modifiers {
            meta: true,
            ..Modifiers::none()
        }));
        assert!(!should_route_printable_text(Modifiers {
            ctrl: true,
            alt: true,
            ..Modifiers::none()
        }));
        assert!(!should_route_printable_text(Modifiers {
            ctrl: true,
            shift: true,
            ..Modifiers::none()
        }));
    }

    #[test]
    #[cfg(windows)]
    fn ctrl_alt_recovers_unmapped_keys_but_preserves_alt_graph_text() {
        let chord = Modifiers { ctrl: true, alt: true, ..Modifiers::none() };
        let unknown = Key::Unidentified(winit::keyboard::NativeKey::Unidentified);
        assert!(needs_shortcut_key_fallback(&unknown, chord));
        assert!(needs_shortcut_key_fallback(
            &Key::Character("\u{18}".into()),
            chord
        ));
        assert!(!needs_shortcut_key_fallback(
            &Key::Character("@".into()),
            chord
        ));
        assert!(!needs_shortcut_key_fallback(&Key::Dead(None), chord));
        assert!(!needs_shortcut_key_fallback(&unknown, Modifiers::none()));
    }

    #[test]
    fn keyboard_route_plan_leaves_system_shortcuts_as_key_events_without_text() {
        assert_eq!(
            keyboard_route_plan(
                &Key::Character(" ".into()),
                Some(" "),
                true,
                Modifiers::ctrl()
            ),
            KeyboardRoutePlan {
                key_event: Some(RoutedKeyEvent::Down {
                    key: KeyCode::Space,
                    modifiers: Modifiers::ctrl(),
                }),
                text_input: None,
            }
        );
        assert_eq!(
            keyboard_route_plan(
                &Key::Character(" ".into()),
                Some(" "),
                true,
                Modifiers { meta: true, ..Modifiers::none() }
            ),
            KeyboardRoutePlan {
                key_event: Some(RoutedKeyEvent::Down {
                    key: KeyCode::Space,
                    modifiers: Modifiers { meta: true, ..Modifiers::none() },
                }),
                text_input: None,
            }
        );
    }

    #[test]
    fn keyboard_route_plan_does_not_route_modifier_only_input_switch_chords() {
        assert_eq!(
            keyboard_route_plan(
                &Key::Named(NamedKey::Alt),
                None,
                true,
                Modifiers { alt: true, shift: true, ..Modifiers::none() },
            ),
            KeyboardRoutePlan { key_event: None, text_input: None }
        );
        assert_eq!(
            keyboard_route_plan(
                &Key::Named(NamedKey::Shift),
                None,
                true,
                Modifiers { alt: true, shift: true, ..Modifiers::none() },
            ),
            KeyboardRoutePlan { key_event: None, text_input: None }
        );
    }

    #[test]
    fn keyboard_route_plan_preserves_platform_text_for_alt_graph_and_dead_keys() {
        assert_eq!(
            keyboard_route_plan(
                &Key::Character("é".into()),
                Some("é"),
                true,
                Modifiers { alt: true, ..Modifiers::none() },
            ),
            KeyboardRoutePlan { key_event: None, text_input: Some("é".into()) }
        );
        assert_eq!(
            keyboard_route_plan(
                &Key::Character("é".into()),
                Some("é"),
                false,
                Modifiers::none()
            ),
            KeyboardRoutePlan { key_event: None, text_input: None }
        );
    }

    #[test]
    fn modifier_tracking_updates_on_key_edges() {
        let mut modifiers = Modifiers::none();

        update_modifiers_from_key(&Key::Named(NamedKey::Control), true, &mut modifiers);
        update_modifiers_from_key(&Key::Named(NamedKey::Shift), true, &mut modifiers);
        assert_eq!(
            modifiers,
            Modifiers { ctrl: true, shift: true, ..Modifiers::none() }
        );

        update_modifiers_from_key(&Key::Named(NamedKey::Control), false, &mut modifiers);
        assert_eq!(modifiers, Modifiers { shift: true, ..Modifiers::none() });
    }

    #[test]
    fn modifier_key_edge_tracking_maps_alt_graph_to_alt() {
        let mut modifiers = Modifiers::none();

        update_modifiers_from_key(&Key::Named(NamedKey::AltGraph), true, &mut modifiers);
        assert_eq!(modifiers, Modifiers { alt: true, ..Modifiers::none() });
        assert!(should_route_printable_text(modifiers));

        update_modifiers_from_key(&Key::Named(NamedKey::AltGraph), false, &mut modifiers);
        assert_eq!(modifiers, Modifiers::none());
    }

    #[test]
    fn modifier_key_edge_tracking_updates_system_meta_keys() {
        for key in [NamedKey::Super, NamedKey::Meta, NamedKey::Hyper] {
            let mut modifiers = Modifiers::none();

            update_modifiers_from_key(&Key::Named(key), true, &mut modifiers);
            assert_eq!(
                modifiers,
                Modifiers { meta: true, ..Modifiers::none() },
                "{key:?} press should set meta"
            );

            update_modifiers_from_key(&Key::Named(key), false, &mut modifiers);
            assert_eq!(
                modifiers,
                Modifiers::none(),
                "{key:?} release should clear meta"
            );
        }
    }

    #[test]
    fn modifier_snapshot_conversion_uses_winit_state() {
        let modifiers = winit::keyboard::ModifiersState::CONTROL
            | winit::keyboard::ModifiersState::SHIFT
            | winit::keyboard::ModifiersState::SUPER;

        assert_eq!(
            winit_modifiers_to_ui_modifiers(modifiers.into()),
            Modifiers {
                ctrl: true,
                shift: true,
                meta: true,
                ..Modifiers::none()
            }
        );
        assert_eq!(
            winit_modifiers_to_ui_modifiers(winit::keyboard::ModifiersState::ALT.into()),
            Modifiers { alt: true, ..Modifiers::none() }
        );
    }

    #[test]
    fn scroll_delta_conversion_uses_pc_scroll_direction() {
        let coordinates = UiWindowCoordinates::new(1.0);
        assert_eq!(
            coordinates.scroll_delta(MouseScrollDelta::LineDelta(0.0, 1.0)),
            -20.0
        );
        assert_eq!(
            coordinates.scroll_delta(MouseScrollDelta::LineDelta(0.0, -2.0)),
            40.0
        );
        assert_eq!(
            coordinates.scroll_delta(MouseScrollDelta::PixelDelta(
                winit::dpi::PhysicalPosition::new(0.0, 12.5)
            )),
            -12.5
        );
        assert_eq!(
            UiWindowCoordinates::new(2.0).scroll_delta(MouseScrollDelta::PixelDelta(
                winit::dpi::PhysicalPosition::new(0.0, 12.5)
            )),
            -6.25
        );
        assert_eq!(
            coordinates.scroll_axes(MouseScrollDelta::LineDelta(-1.0, 2.0)),
            (20.0, -40.0)
        );
        assert_eq!(
            UiWindowCoordinates::new(2.0).scroll_axes(MouseScrollDelta::PixelDelta(
                winit::dpi::PhysicalPosition::new(3.5, -0.25)
            )),
            (-1.75, 0.125)
        );
    }

    #[test]
    fn maps_winit_mouse_buttons() {
        assert_eq!(
            winit_mouse_button_to_ui_button(WinitMouseButton::Left),
            MouseButton::Left
        );
        assert_eq!(
            winit_mouse_button_to_ui_button(WinitMouseButton::Right),
            MouseButton::Right
        );
        assert_eq!(
            winit_mouse_button_to_ui_button(WinitMouseButton::Middle),
            MouseButton::Middle
        );
        assert_eq!(
            winit_mouse_button_to_ui_button(WinitMouseButton::Back),
            MouseButton::Back
        );
        assert_eq!(
            winit_mouse_button_to_ui_button(WinitMouseButton::Forward),
            MouseButton::Forward
        );
        assert_eq!(
            winit_mouse_button_to_ui_button(WinitMouseButton::Other(7)),
            MouseButton::Other(7)
        );
    }

    #[test]
    fn cursor_icon_priority_matches_shell_contract() {
        assert_eq!(
            winit_cursor_icon_for_ui_state(
                true,
                Some(CursorRequest::Grab),
                Some(SplitDirection::Horizontal),
                true
            ),
            winit::window::CursorIcon::Crosshair
        );
        assert_eq!(
            winit_cursor_icon_for_ui_state(
                false,
                Some(CursorRequest::Grab),
                Some(SplitDirection::Horizontal),
                true
            ),
            winit::window::CursorIcon::Grab
        );
        assert_eq!(
            winit_cursor_icon_for_ui_state(
                false,
                Some(CursorRequest::Default),
                Some(SplitDirection::Horizontal),
                true
            ),
            winit::window::CursorIcon::Default
        );
        assert_eq!(
            winit_cursor_icon_for_ui_state(false, None, Some(SplitDirection::Horizontal), true),
            winit::window::CursorIcon::ColResize
        );
        assert_eq!(
            winit_cursor_icon_for_ui_state(false, None, Some(SplitDirection::Vertical), true),
            winit::window::CursorIcon::RowResize
        );
        assert_eq!(
            winit_cursor_icon_for_ui_state(false, None, None, true),
            winit::window::CursorIcon::Text
        );
        assert_eq!(
            winit_cursor_icon_for_ui_state(false, None, None, false),
            winit::window::CursorIcon::Default
        );
    }

    #[test]
    fn widget_cursor_updates_only_for_pointer_route_events() {
        assert!(event_updates_widget_cursor(&UiEvent::MouseMove {
            position: Point::ZERO,
            modifiers: Modifiers::none(),
        }));
        assert!(event_updates_widget_cursor(&UiEvent::MouseDown {
            position: Point::ZERO,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        }));
        assert!(event_updates_widget_cursor(&UiEvent::MouseUp {
            position: Point::ZERO,
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        }));
        assert!(event_updates_widget_cursor(&UiEvent::MouseWheel {
            delta: 1.0,
            position: Point::ZERO,
            modifiers: Modifiers::none(),
        }));
        assert!(event_updates_widget_cursor(&UiEvent::FocusLost));

        assert!(!event_updates_widget_cursor(&UiEvent::KeyDown {
            key: KeyCode::A,
            modifiers: Modifiers::ctrl(),
        }));
        assert!(!event_updates_widget_cursor(&UiEvent::TextInput(
            "a".into()
        )));
        assert!(!event_updates_widget_cursor(&UiEvent::ImeCancel));
    }

    #[test]
    fn eyedropper_overlay_uses_theme_tokens_for_shell_chrome() {
        let theme = mondrian_ui_theme::ThemePreset::Dark.build();
        let mut encoder = RecordingEncoder::default();

        paint_eyedropper_overlay(
            &mut encoder,
            &theme,
            Point::new(100.0, 120.0),
            Color::from_hex(0x336699),
        );

        assert_eq!(encoder.rect_colors[0], theme.colors.eyedropper_overlay);
        assert_eq!(encoder.rect_colors[1], Color::from_hex(0x336699));
        assert_eq!(encoder.rect_colors[2], theme.colors.color_handle_inner);
    }

    #[test]
    fn shell_overlay_layers_keep_tooltips_above_eyedropper() {
        assert_eq!(shell_overlay_layers(false, false), Vec::new());
        assert_eq!(
            shell_overlay_layers(true, false),
            vec![ShellOverlayLayer::Eyedropper]
        );
        assert_eq!(
            shell_overlay_layers(false, true),
            vec![ShellOverlayLayer::Tooltip]
        );
        assert_eq!(
            shell_overlay_layers(true, true),
            vec![ShellOverlayLayer::Eyedropper, ShellOverlayLayer::Tooltip]
        );
    }
}
