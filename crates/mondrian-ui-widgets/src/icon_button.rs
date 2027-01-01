//! Compact icon-only button controls.

use mondrian_editor_state::Action;
use mondrian_ui_core::types::*;
use mondrian_ui_core::widget::{
    AccessibilityNode, AccessibilityRole, AccessibilityState, EventContext, PaintContext,
};
use mondrian_ui_core::{EventResult, UiEvent, Widget};
use mondrian_ui_theme::{Theme, ThemePreset};
use std::cell::Cell;

use crate::button::ButtonState;
use crate::paint::{color_with_alpha, paint_focus_ring};
use crate::vector_icon::VectorIcon;

/// A compact button that paints vector icon geometry instead of text.
pub struct IconButton {
    id: WidgetId,
    inspection_identity: crate::control_inspection::ControlInspectionIdentity,
    keyboard_activation: crate::control_inspection::KeyboardActivationState,
    icon: VectorIcon,
    tooltip: Option<String>,
    bounds: Rect,
    state: ButtonState,
    enabled: bool,
    on_click: Option<Action>,
    focused: bool,
    focus_visible: bool,
    visual: Cell<IconButtonVisualTokens>,
    preferred_size: Option<f32>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct IconButtonVisualTokens {
    size: f32,
    icon_inset: f32,
    radius: f32,
    icon_alpha: f32,
}

impl IconButtonVisualTokens {
    fn from_theme(theme: &Theme) -> Self {
        let spacing = &theme.spacing;
        Self {
            size: spacing.interact_height,
            icon_inset: spacing.sm - spacing.border_standard,
            radius: spacing.radius_md,
            icon_alpha: 0.92,
        }
    }
}

impl Default for IconButtonVisualTokens {
    fn default() -> Self {
        Self::from_theme(&ThemePreset::Dark.build())
    }
}

impl IconButton {
    /// Create an enabled button from parsed SVG-backed vector geometry.
    pub fn new(icon: VectorIcon) -> Self {
        Self {
            id: WidgetId::new(),
            inspection_identity: crate::control_inspection::ControlInspectionIdentity::default(),
            keyboard_activation: crate::control_inspection::KeyboardActivationState::default(),
            icon,
            tooltip: None,
            bounds: Rect::ZERO,
            state: ButtonState::Normal,
            enabled: true,
            on_click: None,
            focused: false,
            focus_visible: false,
            visual: Cell::new(IconButtonVisualTokens::default()),
            preferred_size: None,
        }
    }

    /// Create an enabled button from parsed SVG-backed vector geometry.
    pub fn from_vector_icon(icon: VectorIcon) -> Self {
        Self::new(icon)
    }

    /// Set the action dispatched when the button is activated.
    pub fn on_click(mut self, action: impl Into<Option<Action>>) -> Self {
        self.on_click = action.into();
        self
    }

    /// Set a hover tooltip for icon-only buttons.
    pub fn with_tooltip(mut self, tooltip: impl Into<String>) -> Self {
        self.tooltip = Some(tooltip.into());
        self
    }

    /// Prefer a compact square control size.
    pub fn with_size(mut self, size: f32) -> Self {
        self.preferred_size = Some(size.max(1.0));
        self
    }

    /// Update the retained presentation without rebuilding the interactive owner.
    pub fn set_icon_and_tooltip(&mut self, icon: VectorIcon, tooltip: String) -> bool {
        let changed = self.icon != icon || self.tooltip.as_deref() != Some(tooltip.as_str());
        if changed {
            self.icon = icon;
            self.tooltip = Some(tooltip);
        }
        changed
    }

    /// Stable inspection key used by product presentation updates.
    pub fn control_inspection_key(&self) -> Option<&str> {
        self.inspection_identity.key()
    }

    /// Set whether the button accepts input and participates in focus.
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        if !enabled {
            self.keyboard_activation.cancel();
            self.state = ButtonState::Normal;
            self.focused = false;
            self.focus_visible = false;
        }
        self
    }

    /// Disable the button.
    pub fn disabled(self) -> Self {
        self.enabled(false)
    }

    /// Whether the button is enabled.
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Current interaction state.
    pub fn state(&self) -> ButtonState {
        self.state
    }

    fn activate(&self, ctx: &mut EventContext) {
        // The action can remove this button before it receives a leave event.
        if self.tooltip.is_some() {
            ctx.tooltip.hide();
        }
        if let Some(action) = &self.on_click {
            (ctx.dispatch)(action.clone());
        }
    }

    fn clear_visual_state(&mut self) -> bool {
        let keyboard_canceled = self.keyboard_activation.cancel();
        let changed = self.state != ButtonState::Normal
            || self.focused
            || self.focus_visible
            || keyboard_canceled;
        self.state = ButtonState::Normal;
        self.focused = false;
        self.focus_visible = false;
        changed
    }
}

impl Widget for IconButton {
    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn id(&self) -> WidgetId {
        self.id
    }

    fn measure(&self, constraint: LayoutConstraint) -> Size {
        let visual = self.visual.get();
        let size = self.preferred_size.unwrap_or(visual.size);
        constraint.constrain(Size::new(size, size))
    }

    fn layout(&mut self, bounds: Rect) {
        self.bounds = bounds;
    }

    fn event(&mut self, event: &UiEvent, ctx: &mut EventContext) -> EventResult {
        if !self.enabled {
            if self.clear_visual_state() {
                ctx.request_repaint();
            }
            return EventResult::Ignored;
        }

        match event {
            UiEvent::MouseDown { position, button: MouseButton::Left, .. }
                if self.bounds.contains(*position) =>
            {
                self.keyboard_activation.cancel();
                self.state = ButtonState::Pressed;
                self.focus_visible = false;
                ctx.request_repaint();
                EventResult::Handled
            }
            UiEvent::MouseUp { position, button: MouseButton::Left, .. } => {
                if self.state == ButtonState::Pressed && !self.keyboard_activation.is_armed() {
                    if self.bounds.contains(*position) {
                        self.activate(ctx);
                    }
                    self.state = ButtonState::Normal;
                    ctx.request_repaint();
                    return EventResult::Handled;
                }
                EventResult::Ignored
            }
            UiEvent::MouseMove { position, .. } if self.state != ButtonState::Pressed => {
                let was_hovered = self.state == ButtonState::Hovered;
                let now_hovered = self.bounds.contains(*position);
                self.state = if now_hovered {
                    ButtonState::Hovered
                } else {
                    ButtonState::Normal
                };
                if now_hovered {
                    if let Some(tooltip) = &self.tooltip {
                        ctx.tooltip.show(
                            tooltip.clone(),
                            Point::new(self.bounds.x, self.bounds.y + self.bounds.height),
                        );
                    }
                } else if was_hovered && self.tooltip.is_some() {
                    ctx.tooltip.hide();
                }
                if was_hovered != (self.state == ButtonState::Hovered) {
                    ctx.request_repaint();
                    EventResult::Handled
                } else {
                    EventResult::Ignored
                }
            }
            UiEvent::FocusGained { source } => {
                self.focused = true;
                self.focus_visible = source.is_focus_visible();
                if *source == FocusSource::Programmatic {
                    self.state = ButtonState::Normal;
                    ctx.request_repaint();
                    return EventResult::Handled;
                }
                self.state = ButtonState::Hovered;
                if let Some(tooltip) = &self.tooltip {
                    ctx.tooltip.show(
                        tooltip.clone(),
                        Point::new(self.bounds.x, self.bounds.y + self.bounds.height),
                    );
                }
                ctx.request_repaint();
                EventResult::Handled
            }
            UiEvent::FocusLost => {
                let changed = self.clear_visual_state();
                if self.tooltip.is_some() {
                    ctx.tooltip.hide();
                }
                if changed {
                    ctx.request_repaint();
                }
                EventResult::Handled
            }
            UiEvent::KeyDown {
                key: key @ (KeyCode::Enter | KeyCode::Space),
                modifiers,
            } if *modifiers == Modifiers::none() => {
                self.keyboard_activation.arm(*key);
                self.state = ButtonState::Pressed;
                ctx.request_repaint();
                EventResult::Handled
            }
            UiEvent::KeyUp { key: key @ (KeyCode::Enter | KeyCode::Space), .. } => {
                if self.keyboard_activation.release(*key) {
                    self.activate(ctx);
                    self.state = ButtonState::Hovered;
                    ctx.request_repaint();
                    return EventResult::Handled;
                }
                EventResult::Ignored
            }
            _ => EventResult::Ignored,
        }
    }

    fn paint(&self, ctx: &mut PaintContext) {
        self.visual.set(IconButtonVisualTokens::from_theme(ctx.theme));
        let visual = self.visual.get();
        let tokens = &ctx.theme.colors;
        let (bg, icon_color) = crate::paint::tool_colors(
            tokens,
            self.enabled,
            self.state == ButtonState::Hovered,
            self.state == ButtonState::Pressed,
        );

        ctx.encoder.draw_rect(self.bounds, bg, visual.radius);
        if self.focus_visible {
            paint_focus_ring(ctx, self.bounds, visual.radius);
        }
        let icon_color = color_with_alpha(icon_color, visual.icon_alpha);
        let icon_inset = if self.preferred_size.is_some() {
            let inner = self.bounds.width.min(self.bounds.height);
            let standard_icon_size = (visual.size - 2.0 * visual.icon_inset).max(1.0);
            ((inner - standard_icon_size) * 0.5).max(0.0)
        } else {
            visual.icon_inset
        };
        self.icon.paint(ctx, self.bounds.inset(icon_inset, icon_inset), icon_color);
    }

    fn hit_test(&self, point: Point) -> bool {
        self.bounds.contains(point)
    }

    fn can_focus(&self) -> bool {
        self.enabled
    }

    fn set_control_inspection_key(&mut self, key: Option<String>) -> bool {
        self.inspection_identity.set_key(key);
        true
    }

    fn control_inspection_state(&self) -> Option<mondrian_ui_core::ControlInspectionState> {
        let mut state = self.inspection_identity.inspect(
            self.id,
            AccessibilityRole::Button,
            self.focused,
            self.focus_visible,
            self.enabled
                && (self.state != ButtonState::Pressed || self.keyboard_activation.is_armed()),
        )?;
        state.keyboard_activation = self.keyboard_activation.inspection_lease(self.focused);
        Some(state)
    }

    fn restore_control_inspection_state(
        &mut self,
        state: &mondrian_ui_core::ControlInspectionState,
    ) -> bool {
        let Some((id, focused, focus_visible)) = self
            .inspection_identity
            .restore_with_keyboard_activation(state, AccessibilityRole::Button, self.enabled, true)
        else {
            return false;
        };
        self.id = id;
        self.focused = focused;
        self.focus_visible = focus_visible;
        self.keyboard_activation.restore(state.keyboard_activation);
        if self.keyboard_activation.is_armed() {
            self.state = ButtonState::Pressed;
        }
        true
    }

    fn cancel_keyboard_activation(&mut self) -> bool {
        if !self.keyboard_activation.cancel() {
            return false;
        }
        self.state = ButtonState::Normal;
        true
    }

    fn accessibility(&self) -> Option<AccessibilityNode> {
        Some(
            AccessibilityNode::new(self.id, AccessibilityRole::Button)
                .with_name(self.tooltip.clone().unwrap_or_default())
                .with_state(AccessibilityState {
                    focusable: self.enabled,
                    focused: self.focused,
                    disabled: !self.enabled,
                    pressed: Some(self.state == ButtonState::Pressed),
                    ..AccessibilityState::default()
                }),
        )
    }

    fn accessibility_bounds(&self) -> Option<Rect> {
        Some(self.bounds)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::{make_event_ctx, DummyFocus, DummyShortcut, DummyTooltip};
    use mondrian_core::Color;
    use mondrian_ui_core::tooltip::{TooltipManager, TooltipState};
    use mondrian_ui_core::widget::DrawCommandEncoder;
    use mondrian_ui_theme::ThemePreset;
    use std::cell::RefCell;

    #[derive(Default)]
    struct PaintRecorder {
        rects: Vec<Rect>,
        rect_radii: Vec<f32>,
        lines: usize,
        triangles: usize,
        triangle_bounds: Vec<Rect>,
        triangle_tints: Vec<Color>,
        raster_images: usize,
        raster_bounds: Vec<Rect>,
        raster_tints: Vec<Color>,
        texts: Vec<String>,
    }

    #[derive(Default)]
    struct TooltipRecorder {
        current: Option<TooltipState>,
        hide_count: usize,
    }

    impl TooltipManager for TooltipRecorder {
        fn show(&mut self, text: String, position: Point) {
            self.current = Some(TooltipState { text, position, visible: true });
        }

        fn hide(&mut self) {
            self.current = None;
            self.hide_count += 1;
        }

        fn current(&self) -> Option<&TooltipState> {
            self.current.as_ref()
        }

        fn update(&mut self, _delta_ms: u64) {}
    }

    impl DrawCommandEncoder for PaintRecorder {
        fn push_clip(&mut self, _bounds: Rect) {}
        fn pop_clip(&mut self) {}
        fn draw_rect(&mut self, bounds: Rect, _color: Color, corner_radius: f32) {
            self.rects.push(bounds);
            self.rect_radii.push(corner_radius);
        }
        fn draw_line(&mut self, _start: Point, _end: Point, _width: f32, _color: Color) {
            self.lines += 1;
        }
        fn draw_triangles(&mut self, vertices: &[Point], color: Color) {
            self.triangles += vertices.len();
            self.triangle_bounds.push(bounds_for_points(vertices));
            self.triangle_tints.push(color);
        }
        fn draw_raster_image(
            &mut self,
            _key: &str,
            bounds: Rect,
            _width: u32,
            _height: u32,
            _color_space: mondrian_ui_core::RasterImageColorSpace,
            _rgba: std::sync::Arc<[u8]>,
            tint: Color,
        ) {
            self.raster_images += 1;
            self.raster_bounds.push(bounds);
            self.raster_tints.push(tint);
        }
        fn draw_text(&mut self, text: &str, _font_size: f32, _position: Point, _color: Color) {
            self.texts.push(text.to_owned());
        }
        fn push_translate(&mut self, _offset: glam::Vec2) {}
        fn pop_transform(&mut self) {}
    }

    fn paint_ctx<'a>(encoder: &'a mut PaintRecorder) -> PaintContext<'a> {
        let theme: &'static mondrian_ui_theme::Theme =
            Box::leak(Box::new(ThemePreset::Dark.build()));
        PaintContext {
            pixels_per_point: 1.0,
            encoder,
            theme,
            clip_rect: Rect::new(0.0, 0.0, 1920.0, 1080.0),
        }
    }

    fn test_icon() -> VectorIcon {
        VectorIcon::from_svg_str(
            r#"<svg viewBox="0 0 24 24"><path d="M6 12L18 12" fill="none" stroke="black"/></svg>"#,
        )
        .expect("svg icon")
    }

    fn bounds_for_points(points: &[Point]) -> Rect {
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for point in points {
            min_x = min_x.min(point.x);
            min_y = min_y.min(point.y);
            max_x = max_x.max(point.x);
            max_y = max_y.max(point.y);
        }
        Rect::new(min_x, min_y, max_x - min_x, max_y - min_y)
    }

    #[test]
    fn icon_button_dispatches_action_on_click() {
        let mut button = IconButton::new(test_icon()).on_click(Action::Play);
        button.layout(Rect::new(0.0, 0.0, 28.0, 28.0));
        let actions = RefCell::new(Vec::<Action>::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &dispatch);

        assert_eq!(
            button.event(
                &UiEvent::MouseDown {
                    position: Point::new(12.0, 12.0),
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            ),
            EventResult::Handled
        );
        assert!(ctx.requests.repaint);
        ctx.requests.repaint = false;
        assert_eq!(
            button.event(
                &UiEvent::MouseUp {
                    position: Point::new(12.0, 12.0),
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            ),
            EventResult::Handled
        );

        assert!(ctx.requests.repaint);
        assert_eq!(actions.borrow().as_slice(), &[Action::Play]);
    }

    #[test]
    fn icon_button_keyboard_activation_ignores_modified_key_down() {
        let mut button = IconButton::new(test_icon()).on_click(Action::Play);
        let actions = RefCell::new(Vec::<Action>::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &dispatch);

        for (key, modifiers) in [
            (KeyCode::Enter, Modifiers::ctrl()),
            (KeyCode::Space, Modifiers::shift()),
        ] {
            assert_eq!(
                button.event(&UiEvent::KeyDown { key, modifiers }, &mut ctx),
                EventResult::Ignored
            );
            assert_eq!(
                button.event(&UiEvent::KeyUp { key, modifiers }, &mut ctx),
                EventResult::Ignored
            );
            assert_eq!(button.state(), ButtonState::Normal);
        }
        assert!(actions.borrow().is_empty());
    }

    #[test]
    fn icon_button_key_up_activates_even_when_modifiers_changed() {
        let mut button = IconButton::new(test_icon()).on_click(Action::Play);
        let actions = RefCell::new(Vec::<Action>::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &dispatch);

        assert_eq!(
            button.event(
                &UiEvent::KeyDown { key: KeyCode::Space, modifiers: Modifiers::none() },
                &mut ctx,
            ),
            EventResult::Handled
        );
        assert_eq!(
            button.event(
                &UiEvent::KeyUp { key: KeyCode::Space, modifiers: Modifiers::shift() },
                &mut ctx,
            ),
            EventResult::Handled
        );

        assert_eq!(button.state(), ButtonState::Hovered);
        assert!(ctx.requests.repaint);
        assert_eq!(actions.borrow().as_slice(), &[Action::Play]);
    }

    #[test]
    fn disabled_icon_button_ignores_input_and_focus() {
        let mut button = IconButton::new(test_icon()).on_click(Action::Play).disabled();
        button.layout(Rect::new(0.0, 0.0, 28.0, 28.0));
        let actions = RefCell::new(Vec::<Action>::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &dispatch);

        assert_eq!(
            button.event(&UiEvent::focus_gained_keyboard(), &mut ctx),
            EventResult::Ignored
        );
        assert_eq!(
            button.event(
                &UiEvent::MouseDown {
                    position: Point::new(12.0, 12.0),
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            ),
            EventResult::Ignored
        );
        assert!(actions.borrow().is_empty());
        assert!(!button.can_focus());
    }

    #[test]
    fn disabled_icon_button_clears_stale_visual_state_and_repaints() {
        let mut button = IconButton::new(test_icon()).on_click(Action::Play);
        button.layout(Rect::new(0.0, 0.0, 28.0, 28.0));
        button.state = ButtonState::Pressed;
        button.focused = true;
        button.focus_visible = true;
        button.enabled = false;
        let actions = RefCell::new(Vec::<Action>::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &dispatch);

        assert_eq!(
            button.event(
                &UiEvent::MouseMove {
                    position: Point::new(12.0, 12.0),
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            ),
            EventResult::Ignored
        );

        assert_eq!(button.state(), ButtonState::Normal);
        assert!(!button.focused);
        assert!(!button.focus_visible);
        assert!(actions.borrow().is_empty());
        assert!(ctx.requests.repaint);
    }

    #[test]
    fn icon_button_focus_state_changes_request_repaint() {
        let mut button = IconButton::new(test_icon()).with_tooltip("Remove effect");
        button.layout(Rect::new(10.0, 20.0, 28.0, 28.0));
        let dispatch = |_| {};
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = TooltipRecorder::default();
        let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &dispatch);

        assert_eq!(
            button.event(&UiEvent::focus_gained_keyboard(), &mut ctx),
            EventResult::Handled
        );
        assert_eq!(button.state(), ButtonState::Hovered);
        assert!(button.focused);
        assert!(button.focus_visible);
        let node = button.accessibility().unwrap();
        assert_eq!(node.name.as_deref(), Some("Remove effect"));
        assert!(node.state.focused);
        assert!(ctx.tooltip.current().is_some());
        assert!(ctx.requests.repaint);

        ctx.requests.repaint = false;
        assert_eq!(
            button.event(&UiEvent::FocusLost, &mut ctx),
            EventResult::Handled
        );
        assert_eq!(button.state(), ButtonState::Normal);
        assert!(!button.focused);
        assert!(!button.focus_visible);
        assert!(ctx.tooltip.current().is_none());
        assert!(ctx.requests.repaint);
    }

    #[test]
    fn programmatic_focus_is_silent_and_has_no_ring_or_hover_fill() {
        let mut button = IconButton::new(test_icon()).with_tooltip("Close");
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = TooltipRecorder::default();
        let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &|_| {});
        button.event(
            &UiEvent::FocusGained { source: FocusSource::Programmatic },
            &mut ctx,
        );
        assert!(button.focused);
        assert!(!button.focus_visible);
        assert_eq!(button.state(), ButtonState::Normal);
        assert!(ctx.tooltip.current().is_none());
    }

    #[test]
    fn icon_button_pointer_focus_is_accessible_without_focus_ring() {
        let mut button = IconButton::new(test_icon()).with_tooltip("Remove effect");
        button.layout(Rect::new(10.0, 20.0, 28.0, 28.0));
        let dispatch = |_| {};
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = TooltipRecorder::default();
        let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &dispatch);

        assert_eq!(
            button.event(&UiEvent::focus_gained_pointer(), &mut ctx),
            EventResult::Handled
        );

        assert_eq!(button.state(), ButtonState::Hovered);
        assert!(button.focused);
        assert!(!button.focus_visible);
        let node = button.accessibility().unwrap();
        assert_eq!(node.name.as_deref(), Some("Remove effect"));
        assert!(node.state.focused);
        assert!(ctx.tooltip.current().is_some());
    }

    #[test]
    fn icon_button_paints_vector_icon_without_text() {
        let mut button = IconButton::new(test_icon());
        button.layout(Rect::new(0.0, 0.0, 28.0, 28.0));
        let mut recorder = PaintRecorder::default();
        let mut ctx = paint_ctx(&mut recorder);

        button.paint(&mut ctx);

        assert_eq!(recorder.lines, 0);
        assert!(recorder.triangles > 0 || recorder.raster_images > 0);
        assert!(recorder.texts.is_empty());
    }

    #[test]
    fn icon_button_visual_metrics_follow_theme_tokens() {
        let mut button = IconButton::new(test_icon());
        let mut theme = ThemePreset::Dark.build();
        theme.spacing.interact_height = 34.0;
        theme.spacing.sm = 8.0;
        theme.spacing.border_standard = 2.0;
        theme.spacing.radius_md = 9.0;
        let visual = IconButtonVisualTokens::from_theme(&theme);
        button.layout(Rect::new(10.0, 20.0, visual.size, visual.size));
        let mut recorder = PaintRecorder::default();
        let mut ctx = PaintContext {
            pixels_per_point: 1.0,
            encoder: &mut recorder,
            theme: &theme,
            clip_rect: Rect::new(0.0, 0.0, 240.0, 120.0),
        };

        button.paint(&mut ctx);

        assert_eq!(
            button.measure(LayoutConstraint::LOOSE),
            Size::new(visual.size, visual.size)
        );
        assert_eq!(
            recorder.rects[0],
            Rect::new(10.0, 20.0, visual.size, visual.size)
        );
        assert_eq!(recorder.rect_radii[0], visual.radius);
        let expected_icon = Rect::new(
            10.0 + visual.icon_inset,
            20.0 + visual.icon_inset,
            visual.size - visual.icon_inset * 2.0,
            visual.size - visual.icon_inset * 2.0,
        );
        let painted_icon = recorder
            .triangle_bounds
            .first()
            .copied()
            .or_else(|| recorder.raster_bounds.first().copied())
            .expect("icon should paint vector geometry or a raster fallback");
        assert!(expected_icon.contains(Point::new(painted_icon.x, painted_icon.y)));
        assert!(expected_icon.contains(Point::new(
            painted_icon.x + painted_icon.width,
            painted_icon.y + painted_icon.height
        )));
        let tint = recorder
            .triangle_tints
            .first()
            .copied()
            .or_else(|| recorder.raster_tints.first().copied())
            .expect("icon should have a tint");
        assert_eq!(tint.a, visual.icon_alpha);
    }

    #[test]
    fn icon_button_shows_and_hides_hover_tooltip() {
        let mut button = IconButton::new(test_icon()).with_tooltip("Remove effect");
        button.layout(Rect::new(10.0, 20.0, 28.0, 28.0));
        let dispatch = |_| {};
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = TooltipRecorder::default();
        let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &dispatch);

        assert_eq!(
            button.event(
                &UiEvent::MouseMove {
                    position: Point::new(18.0, 28.0),
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            ),
            EventResult::Handled
        );

        let current = ctx.tooltip.current().expect("tooltip requested");
        assert_eq!(current.text, "Remove effect");
        assert_eq!(current.position, Point::new(10.0, 48.0));
        assert!(ctx.requests.repaint);

        ctx.requests.repaint = false;
        assert_eq!(
            button.event(
                &UiEvent::MouseMove {
                    position: Point::new(100.0, 28.0),
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            ),
            EventResult::Handled
        );
        assert!(ctx.tooltip.current().is_none());
        assert!(ctx.requests.repaint);
    }

    #[test]
    fn activating_an_icon_retires_its_tooltip_without_another_pointer_move() {
        let mut button = IconButton::new(test_icon()).with_tooltip("Close").on_click(Action::Play);
        button.layout(Rect::new(10.0, 20.0, 28.0, 28.0));
        let dispatch = |_| {};
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = TooltipRecorder::default();
        let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &dispatch);
        let position = Point::new(18.0, 28.0);
        let modifiers = Modifiers::none();
        button.event(&UiEvent::MouseMove { position, modifiers }, &mut ctx);
        assert!(ctx.tooltip.current().is_some());
        for event in [
            UiEvent::MouseDown { position, button: MouseButton::Left, modifiers },
            UiEvent::MouseUp { position, button: MouseButton::Left, modifiers },
        ] {
            assert_eq!(button.event(&event, &mut ctx), EventResult::Handled);
        }
        assert!(ctx.tooltip.current().is_none());
    }

    #[test]
    fn disabled_icon_button_does_not_request_tooltip() {
        let mut button = IconButton::new(test_icon()).with_tooltip("Remove effect").disabled();
        button.layout(Rect::new(10.0, 20.0, 28.0, 28.0));
        let dispatch = |_| {};
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = TooltipRecorder::default();
        let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &dispatch);

        assert_eq!(
            button.event(
                &UiEvent::MouseMove {
                    position: Point::new(18.0, 28.0),
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            ),
            EventResult::Ignored
        );

        assert!(ctx.tooltip.current().is_none());
    }

    #[test]
    fn icon_button_release_intent_survives_fresh_callback_and_requires_matching_key() {
        let mut original = IconButton::new(test_icon()).on_click(Action::Play);
        original.set_control_inspection_key(Some("exact-author-button".to_owned()));
        let actions = RefCell::new(Vec::<Action>::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &dispatch);
        original.event(&UiEvent::focus_gained_keyboard(), &mut ctx);
        original.event(
            &UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
            &mut ctx,
        );
        assert_eq!(
            original.event(
                &UiEvent::KeyUp { key: KeyCode::Space, modifiers: Modifiers::none() },
                &mut ctx
            ),
            EventResult::Ignored,
            "another activation key must neither run nor consume the armed Enter intent"
        );
        assert!(actions.borrow().is_empty());
        let inspected = original.control_inspection_state().expect("focused exact owner");
        let mut replacement = IconButton::new(test_icon()).on_click(Action::Copy);
        replacement.set_control_inspection_key(Some("exact-author-button".to_owned()));
        assert!(replacement.restore_control_inspection_state(&inspected));
        assert_eq!(
            replacement.event(
                &UiEvent::KeyUp { key: KeyCode::Space, modifiers: Modifiers::none() },
                &mut ctx
            ),
            EventResult::Ignored
        );
        assert!(actions.borrow().is_empty());
        assert_eq!(
            replacement.event(
                &UiEvent::KeyUp { key: KeyCode::Enter, modifiers: Modifiers::shift() },
                &mut ctx
            ),
            EventResult::Handled,
            "matching release completes even when modifiers changed after press"
        );
        assert_eq!(
            actions.borrow().as_slice(),
            &[Action::Copy],
            "only the replacement's current callback executes"
        );
        assert_eq!(
            replacement.event(
                &UiEvent::KeyUp { key: KeyCode::Enter, modifiers: Modifiers::none() },
                &mut ctx
            ),
            EventResult::Ignored
        );
        assert_eq!(
            actions.borrow().as_slice(),
            &[Action::Copy],
            "release consumes the intent once"
        );
    }

    #[test]
    fn icon_button_pointer_release_cannot_consume_keyboard_intent_and_pointer_press_cancels_it() {
        let mut button = IconButton::new(test_icon()).on_click(Action::Play);
        button.layout(Rect::new(0.0, 0.0, 28.0, 28.0));
        let actions = RefCell::new(Vec::<Action>::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &dispatch);
        button.event(&UiEvent::focus_gained_keyboard(), &mut ctx);
        button.event(
            &UiEvent::KeyDown { key: KeyCode::Enter, modifiers: Modifiers::none() },
            &mut ctx,
        );
        let up = UiEvent::MouseUp {
            position: Point::new(12.0, 12.0),
            button: MouseButton::Left,
            modifiers: Modifiers::none(),
        };
        assert_eq!(
            button.event(&up, &mut ctx),
            EventResult::Ignored,
            "an unrelated pointer release is not the keyboard's owned release"
        );
        assert!(actions.borrow().is_empty());
        button.event(
            &UiEvent::KeyUp { key: KeyCode::Enter, modifiers: Modifiers::none() },
            &mut ctx,
        );
        assert_eq!(actions.borrow().as_slice(), &[Action::Play]);
        actions.borrow_mut().clear();
        button.event(
            &UiEvent::KeyDown { key: KeyCode::Space, modifiers: Modifiers::none() },
            &mut ctx,
        );
        button.event(
            &UiEvent::MouseDown {
                position: Point::new(12.0, 12.0),
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        );
        assert_eq!(
            button.event(
                &UiEvent::KeyUp { key: KeyCode::Space, modifiers: Modifiers::none() },
                &mut ctx
            ),
            EventResult::Ignored,
            "new pointer press cancels previous keyboard intent"
        );
        assert!(actions.borrow().is_empty());
        assert_eq!(button.event(&up, &mut ctx), EventResult::Handled);
        assert_eq!(
            actions.borrow().as_slice(),
            &[Action::Play],
            "ordinary pointer click remains one independent activation"
        );
    }

    #[test]
    fn icon_button_focus_loss_cancels_release_intent_before_same_owner_replacement() {
        let mut original = IconButton::new(test_icon()).on_click(Action::Play);
        original.set_control_inspection_key(Some("exact-author-button".to_owned()));
        let actions = RefCell::new(Vec::<Action>::new());
        let dispatch = |action| actions.borrow_mut().push(action);
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut ctx = make_event_ctx(&mut focus, &mut shortcut, &mut tooltip, &dispatch);
        original.event(&UiEvent::focus_gained_keyboard(), &mut ctx);
        original.event(
            &UiEvent::KeyDown { key: KeyCode::Space, modifiers: Modifiers::none() },
            &mut ctx,
        );
        original.event(&UiEvent::FocusLost, &mut ctx);
        let inspected = original
            .control_inspection_state()
            .expect("same inactive owner remains addressable");
        let mut replacement = IconButton::new(test_icon()).on_click(Action::Copy);
        replacement.set_control_inspection_key(Some("exact-author-button".to_owned()));
        assert!(replacement.restore_control_inspection_state(&inspected));
        replacement.event(&UiEvent::focus_gained_keyboard(), &mut ctx);
        assert_eq!(
            replacement.event(
                &UiEvent::KeyUp { key: KeyCode::Space, modifiers: Modifiers::none() },
                &mut ctx
            ),
            EventResult::Ignored
        );
        assert!(
            actions.borrow().is_empty(),
            "later focus restoration cannot reanimate a canceled command"
        );
        replacement.event(
            &UiEvent::KeyDown { key: KeyCode::Space, modifiers: Modifiers::none() },
            &mut ctx,
        );
        replacement.event(
            &UiEvent::KeyUp { key: KeyCode::Space, modifiers: Modifiers::none() },
            &mut ctx,
        );
        assert_eq!(
            actions.borrow().as_slice(),
            &[Action::Copy],
            "a fresh complete activation is still admitted"
        );
    }
}
