//! Dock 分割器控件
//!
//! 水平/垂直方向可拖拽调整比例的分割容器。

use mondrian_ui_core::types::*;
use mondrian_ui_core::widget::{
    AccessibilityNode, AccessibilityRole, AccessibilityState, AccessibilityValue, EventContext,
    PaintContext,
};
use mondrian_ui_core::{EventResult, UiEvent, Widget};
use mondrian_ui_theme::{Theme, ThemePreset};
use std::cell::Cell;

use crate::paint::{horizontal_stroke_rect, vertical_stroke_rect};

/// DockSplitter —— 可拖拽调整比例的双子节点分割容器
///
/// 视觉分割线为 1px，但拖拽热区为 `grab_zone`（默认 6px），
/// 鼠标接近分割线即可拖拽，无需精确命中 1px 线条。
pub struct DockSplitter {
    id: WidgetId,
    direction: SplitDirection,
    /// 第一个子节点占的比例 [0.1, 0.9]
    ratio: f32,
    preferred_second: Option<(f32, f32)>,
    children: Vec<Box<dyn Widget>>,
    bounds: Rect,
    /// 拖拽热区（大于视觉线条，让用户容易抓住）
    grab_rect: Rect,
    /// 把手是否正在被拖拽
    dragging: bool,
    /// 热区是否被 hover
    handle_hovered: bool,
    /// 视觉分割线宽度（子布局间距，保持 1px）
    handle_size: f32,
    /// 交互热区宽度（鼠标检测范围，默认 8px）
    grab_zone: f32,
    visual: Cell<DockSplitterVisualTokens>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct DockSplitterVisualTokens {
    handle_size: f32,
    grab_zone: f32,
    min_grab_zone: f32,
    base_alpha: f32,
    hover_lane_alpha: f32,
    drag_lane_alpha: f32,
    base_width: f32,
    hover_width: f32,
    drag_width: f32,
}

impl DockSplitterVisualTokens {
    fn from_theme(theme: &Theme) -> Self {
        let spacing = &theme.spacing;
        Self {
            handle_size: spacing.border_standard,
            grab_zone: spacing.sm,
            min_grab_zone: spacing.border_emphasis,
            base_alpha: 0.62,
            hover_lane_alpha: 0.08,
            drag_lane_alpha: 0.14,
            base_width: spacing.border_standard,
            hover_width: spacing.border_emphasis,
            drag_width: spacing.border_emphasis + spacing.border_standard,
        }
    }
}

impl Default for DockSplitterVisualTokens {
    fn default() -> Self {
        Self::from_theme(&ThemePreset::Dark.build())
    }
}

/// Serializable-enough splitter layout snapshot used while rebuilding docks.
///
/// It intentionally stores only splitter chrome state, not child widget data.
#[derive(Debug, Clone, PartialEq)]
pub struct DockSplitterLayout {
    direction: SplitDirection,
    ratio: f32,
    children: Vec<DockSplitterLayout>,
}

impl DockSplitter {
    pub fn new(
        direction: SplitDirection,
        ratio: f32,
        child_a: Box<dyn Widget>,
        child_b: Box<dyn Widget>,
    ) -> Self {
        let visual = DockSplitterVisualTokens::default();
        Self {
            id: WidgetId::new(),
            direction,
            ratio: ratio.clamp(0.1, 0.9),
            preferred_second: None,
            children: vec![child_a, child_b],
            bounds: Rect::ZERO,
            grab_rect: Rect::ZERO,
            dragging: false,
            handle_hovered: false,
            handle_size: visual.handle_size,
            grab_zone: visual.grab_zone,
            visual: Cell::new(visual),
        }
    }

    pub fn is_handle_hovered(&self) -> bool {
        self.handle_hovered
    }

    /// Current first-child ratio, clamped to the splitter's usable range.
    pub fn ratio(&self) -> f32 {
        self.ratio
    }

    /// Give the second pane extra space on small screens at the preset ratio.
    /// The preference never takes more than half the split or changes saved ratios.
    pub fn with_preferred_second_extent(mut self, extent: f32) -> Self {
        self.preferred_second = Some((self.ratio, extent.max(0.0)));
        self
    }

    fn layout_ratio(&self) -> f32 {
        let Some((preset, preferred)) = self.preferred_second else {
            return self.ratio;
        };
        if self.ratio != preset {
            return self.ratio;
        }
        let extent = match self.direction {
            SplitDirection::Horizontal => self.bounds.width,
            SplitDirection::Vertical => self.bounds.height,
        };
        let usable = (extent - self.handle_size).max(1.0);
        self.ratio.min((1.0 - preferred / usable).max(0.5))
    }

    /// Split direction used by this splitter.
    pub fn direction(&self) -> SplitDirection {
        self.direction
    }

    /// 设置交互热区宽度（默认 6.0）
    pub fn with_grab_zone(mut self, width: f32) -> Self {
        self.grab_zone = width.max(self.visual.get().min_grab_zone);
        self
    }

    /// Capture this splitter and all nested splitter ratios.
    pub fn layout_snapshot(&self) -> DockSplitterLayout {
        DockSplitterLayout {
            direction: self.direction,
            ratio: self.ratio,
            children: self
                .children
                .iter()
                .filter_map(|child| {
                    child
                        .as_ref()
                        .as_any()
                        .and_then(|any| any.downcast_ref::<DockSplitter>())
                        .map(DockSplitter::layout_snapshot)
                })
                .collect(),
        }
    }

    /// Restore splitter ratios from a previous snapshot.
    ///
    /// Direction mismatches are ignored at that node, but compatible nested
    /// splitter snapshots are still applied by child order.
    pub fn restore_layout(&mut self, snapshot: &DockSplitterLayout) {
        if self.direction == snapshot.direction {
            self.ratio = snapshot.ratio.clamp(0.1, 0.9);
        }

        let mut snapshot_index = 0usize;
        for child in &mut self.children {
            let Some(splitter) =
                child.as_mut().as_any_mut().and_then(|any| any.downcast_mut::<DockSplitter>())
            else {
                continue;
            };
            if let Some(child_snapshot) = snapshot.children.get(snapshot_index) {
                splitter.restore_layout(child_snapshot);
            }
            snapshot_index += 1;
        }
    }

    /// 收集自身及所有嵌套 DockSplitter 的热区位置和方向
    pub fn collect_grab_zones(&self) -> Vec<(Rect, SplitDirection)> {
        let mut zones = vec![(self.grab_rect, self.direction)];
        for child in &self.children {
            if let Some(splitter) =
                child.as_ref().as_any().and_then(|a| a.downcast_ref::<DockSplitter>())
            {
                zones.extend(splitter.collect_grab_zones());
            }
        }
        zones
    }

    fn compute_grab_rect(&self) -> Rect {
        let ratio = self.layout_ratio();
        let cx = self.bounds.x + self.bounds.width * ratio;
        let cy = self.bounds.y + self.bounds.height * ratio;
        let hw = self.grab_zone * 0.5;
        match self.direction {
            SplitDirection::Horizontal => {
                Rect::new(cx - hw, self.bounds.y, self.grab_zone, self.bounds.height)
            }
            SplitDirection::Vertical => {
                Rect::new(self.bounds.x, cy - hw, self.bounds.width, self.grab_zone)
            }
        }
    }

    fn handle_pointer_event(&mut self, event: &UiEvent, ctx: &mut EventContext) -> EventResult {
        match event {
            UiEvent::MouseDown { position, button: MouseButton::Left, .. } => {
                if self.grab_rect.contains(*position) {
                    self.dragging = true;
                    self.handle_hovered = true;
                    ctx.request_pointer_capture(self.id);
                    ctx.request_repaint();
                    return EventResult::Handled;
                }
            }
            UiEvent::MouseMove { position, .. } => {
                if self.dragging {
                    let old_ratio = self.layout_ratio();
                    self.preferred_second = None;
                    match self.direction {
                        SplitDirection::Horizontal => {
                            let rel = (position.x - self.bounds.x - self.handle_size * 0.5)
                                / (self.bounds.width - self.handle_size);
                            self.ratio = rel.clamp(0.1, 0.9);
                        }
                        SplitDirection::Vertical => {
                            let rel = (position.y - self.bounds.y - self.handle_size * 0.5)
                                / (self.bounds.height - self.handle_size);
                            self.ratio = rel.clamp(0.1, 0.9);
                        }
                    }
                    if (self.ratio - old_ratio).abs() > f32::EPSILON {
                        self.layout(self.bounds);
                        ctx.request_repaint();
                    } else {
                        self.ratio = old_ratio;
                    }
                    return EventResult::Handled;
                }
                let old_hovered = self.handle_hovered;
                self.handle_hovered = self.grab_rect.contains(*position);
                if self.handle_hovered != old_hovered {
                    ctx.request_repaint();
                }
                if self.handle_hovered {
                    return EventResult::Handled;
                }
            }
            UiEvent::MouseUp { button: MouseButton::Left, .. } => {
                if self.dragging {
                    self.dragging = false;
                    ctx.release_pointer_capture(self.id);
                    ctx.request_repaint();
                    return EventResult::Handled;
                }
            }
            UiEvent::FocusLost if self.dragging => {
                self.dragging = false;
                self.handle_hovered = false;
                ctx.release_pointer_capture(self.id);
                ctx.request_repaint();
                return EventResult::Handled;
            }
            _ => {}
        }
        EventResult::Ignored
    }
}

impl Widget for DockSplitter {
    fn id(&self) -> WidgetId {
        self.id
    }

    fn measure(&self, constraint: LayoutConstraint) -> Size {
        let child_a = self.children.first().map(|c| c.measure(constraint)).unwrap_or(Size::ZERO);
        let child_b = self.children.get(1).map(|c| c.measure(constraint)).unwrap_or(Size::ZERO);
        let preferred = match self.direction {
            SplitDirection::Horizontal => Size::new(
                child_a.width + child_b.width + self.handle_size,
                child_a.height.max(child_b.height),
            ),
            SplitDirection::Vertical => Size::new(
                child_a.width.max(child_b.width),
                child_a.height + child_b.height + self.handle_size,
            ),
        };
        constraint.constrain(preferred)
    }

    fn layout(&mut self, bounds: Rect) {
        self.bounds = bounds;
        self.grab_rect = self.compute_grab_rect();

        let (a_rect, b_rect) = match self.direction {
            SplitDirection::Horizontal => {
                let a_w = (bounds.width - self.handle_size) * self.layout_ratio();
                let b_x = bounds.x + a_w + self.handle_size;
                (
                    Rect::new(bounds.x, bounds.y, a_w, bounds.height),
                    Rect::new(
                        b_x,
                        bounds.y,
                        bounds.width - a_w - self.handle_size,
                        bounds.height,
                    ),
                )
            }
            SplitDirection::Vertical => {
                let a_h = (bounds.height - self.handle_size) * self.layout_ratio();
                let b_y = bounds.y + a_h + self.handle_size;
                (
                    Rect::new(bounds.x, bounds.y, bounds.width, a_h),
                    Rect::new(
                        bounds.x,
                        b_y,
                        bounds.width,
                        bounds.height - a_h - self.handle_size,
                    ),
                )
            }
        };

        if let Some(child) = self.children.get_mut(0) {
            child.layout(a_rect);
        }
        if let Some(child) = self.children.get_mut(1) {
            child.layout(b_rect);
        }
    }

    fn event(&mut self, event: &UiEvent, ctx: &mut EventContext) -> EventResult {
        let handle_result = self.handle_pointer_event(event, ctx);
        if handle_result == EventResult::Handled {
            return EventResult::Handled;
        }

        // Block movement events in the grab zone to prevent accidental child
        // interactions during a drag.
        if self.grab_rect.contains(match event {
            UiEvent::MouseDown { position, .. }
            | UiEvent::MouseUp { position, .. }
            | UiEvent::MouseMove { position, .. }
            | UiEvent::MouseWheel { position, .. }
            | UiEvent::DragEnter { position, .. }
            | UiEvent::DragOver { position, .. }
            | UiEvent::Drop { position, .. } => *position,
            _ => Point::new(-1.0, -1.0),
        }) {
            return EventResult::Handled;
        }

        // Forward to children
        for child in &mut self.children {
            if child.event(event, ctx) == EventResult::Handled {
                return EventResult::Handled;
            }
        }
        EventResult::Ignored
    }

    fn before_child_event(&mut self, event: &UiEvent, ctx: &mut EventContext) -> EventResult {
        self.handle_pointer_event(event, ctx)
    }

    fn paint(&self, ctx: &mut PaintContext) {
        self.visual.set(DockSplitterVisualTokens::from_theme(ctx.theme));
        let visual = self.visual.get();
        let tokens = &ctx.theme.colors;

        let base_color = crate::paint::color_with_alpha(tokens.border, visual.base_alpha);
        let active_color = if self.dragging {
            tokens.primary
        } else if self.handle_hovered {
            tokens.accent
        } else {
            tokens.border
        };
        let lane_color = if self.dragging {
            crate::paint::color_with_alpha(tokens.primary, visual.drag_lane_alpha)
        } else if self.handle_hovered {
            crate::paint::color_with_alpha(tokens.accent, visual.hover_lane_alpha)
        } else {
            mondrian_core::Color::TRANSPARENT
        };
        let base_width = visual.base_width;
        let active_width = if self.dragging {
            visual.drag_width
        } else if self.handle_hovered {
            visual.hover_width
        } else {
            0.0
        };

        // Paint children first so the splitter handle always remains visible
        // above tab bars and panel backgrounds.
        for child in &self.children {
            child.paint(ctx);
        }

        // Draw a subtle interaction lane first, then a crisp separator and an
        // emphasized active stroke. This keeps the chrome quiet at rest while
        // still making drag affordances obvious in a dense editing layout.
        let (hx, hy) = (self.grab_rect.center().x, self.grab_rect.center().y);
        match self.direction {
            SplitDirection::Horizontal => {
                if lane_color.a > 0.0 {
                    ctx.encoder.draw_rect(
                        vertical_stroke_rect(hx, self.bounds.y, self.bounds.height, self.grab_zone),
                        lane_color,
                        self.grab_zone * 0.5,
                    );
                }
                ctx.encoder.draw_rect(
                    vertical_stroke_rect(hx, self.bounds.y, self.bounds.height, base_width),
                    base_color,
                    0.0,
                );
                if active_width > 0.0 {
                    ctx.encoder.draw_rect(
                        vertical_stroke_rect(hx, self.bounds.y, self.bounds.height, active_width),
                        active_color,
                        active_width * 0.5,
                    );
                }
            }
            SplitDirection::Vertical => {
                if lane_color.a > 0.0 {
                    ctx.encoder.draw_rect(
                        horizontal_stroke_rect(
                            hy,
                            self.bounds.x,
                            self.bounds.width,
                            self.grab_zone,
                        ),
                        lane_color,
                        self.grab_zone * 0.5,
                    );
                }
                ctx.encoder.draw_rect(
                    horizontal_stroke_rect(hy, self.bounds.x, self.bounds.width, base_width),
                    base_color,
                    0.0,
                );
                if active_width > 0.0 {
                    ctx.encoder.draw_rect(
                        horizontal_stroke_rect(hy, self.bounds.x, self.bounds.width, active_width),
                        active_color,
                        active_width * 0.5,
                    );
                }
            }
        }
    }

    fn touch_drag(&self, _position: Point) -> mondrian_ui_core::widget::TouchDrag {
        mondrian_ui_core::widget::TouchDrag::Direct
    }

    fn hit_test(&self, point: Point) -> bool {
        self.bounds.contains(point)
    }

    fn children(&self) -> &[Box<dyn Widget>] {
        &self.children
    }

    fn children_mut(&mut self) -> &mut [Box<dyn Widget>] {
        &mut self.children
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }

    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn accessibility(&self) -> Option<AccessibilityNode> {
        let name = match self.direction {
            SplitDirection::Horizontal => "Horizontal splitter",
            SplitDirection::Vertical => "Vertical splitter",
        };
        Some(
            AccessibilityNode::new(self.id, AccessibilityRole::Splitter)
                .with_name(name)
                .with_state(AccessibilityState {
                    pressed: Some(self.dragging),
                    ..AccessibilityState::default()
                })
                .with_value(AccessibilityValue::Number {
                    value: f64::from(self.layout_ratio()),
                    min: f64::from(0.1_f32),
                    max: f64::from(0.9_f32),
                }),
        )
    }

    fn accessibility_bounds(&self) -> Option<Rect> {
        Some(self.grab_rect)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::{make_event_ctx, DummyFocus, DummyShortcut, DummyTooltip};
    use mondrian_ui_core::widget::{DrawCommandEncoder, PointerCaptureRequest};

    struct EmptyWidget {
        id: WidgetId,
        bounds: Rect,
    }

    impl EmptyWidget {
        fn new() -> Self {
            Self { id: WidgetId::new(), bounds: Rect::ZERO }
        }
    }

    impl Widget for EmptyWidget {
        fn id(&self) -> WidgetId {
            self.id
        }

        fn measure(&self, constraint: LayoutConstraint) -> Size {
            constraint.constrain(Size::new(10.0, 10.0))
        }

        fn layout(&mut self, bounds: Rect) {
            self.bounds = bounds;
        }

        fn event(&mut self, _event: &UiEvent, _ctx: &mut EventContext) -> EventResult {
            EventResult::Ignored
        }

        fn paint(&self, _ctx: &mut PaintContext) {}

        fn hit_test(&self, point: Point) -> bool {
            self.bounds.contains(point)
        }
    }

    #[derive(Default)]
    struct RecordingEncoder {
        rects: Vec<Rect>,
        colors: Vec<mondrian_core::Color>,
        radii: Vec<f32>,
    }

    impl DrawCommandEncoder for RecordingEncoder {
        fn push_clip(&mut self, _bounds: Rect) {}

        fn pop_clip(&mut self) {}

        fn draw_rect(&mut self, bounds: Rect, color: mondrian_core::Color, corner_radius: f32) {
            self.rects.push(bounds);
            self.colors.push(color);
            self.radii.push(corner_radius);
        }

        fn draw_line(
            &mut self,
            start: Point,
            end: Point,
            width: f32,
            _color: mondrian_core::Color,
        ) {
            let _ = (start, end, width);
        }

        fn draw_text(
            &mut self,
            _text: &str,
            _font_size: f32,
            _position: Point,
            _color: mondrian_core::Color,
        ) {
        }

        fn push_translate(&mut self, _offset: glam::Vec2) {}

        fn pop_transform(&mut self) {}
    }

    fn splitter(direction: SplitDirection) -> DockSplitter {
        let mut splitter = DockSplitter::new(
            direction,
            0.5,
            Box::new(EmptyWidget::new()),
            Box::new(EmptyWidget::new()),
        );
        splitter.layout(Rect::new(0.0, 0.0, 200.0, 100.0));
        splitter
    }

    fn event_ctx<'a>(
        focus: &'a mut DummyFocus,
        shortcut: &'a mut DummyShortcut,
        tooltip: &'a mut DummyTooltip,
    ) -> EventContext<'a> {
        make_event_ctx(focus, shortcut, tooltip, &|_| {})
    }

    #[test]
    fn default_grab_zone_is_six_pixels() {
        let splitter = splitter(SplitDirection::Horizontal);
        let visual = DockSplitterVisualTokens::default();

        assert_eq!(splitter.handle_size, visual.handle_size);
        assert_eq!(splitter.grab_rect.width, visual.grab_zone);
    }

    #[test]
    fn grab_zone_builder_clamps_to_token_minimum() {
        let mut splitter = DockSplitter::new(
            SplitDirection::Horizontal,
            0.5,
            Box::new(EmptyWidget::new()),
            Box::new(EmptyWidget::new()),
        )
        .with_grab_zone(0.25);

        splitter.layout(Rect::new(0.0, 0.0, 200.0, 100.0));

        assert_eq!(
            splitter.grab_rect.width,
            DockSplitterVisualTokens::default().min_grab_zone
        );
    }

    #[test]
    fn preferred_second_extent_is_reversible_and_yields_to_user_layouts() {
        let mut split = DockSplitter::new(
            SplitDirection::Vertical,
            0.66,
            Box::new(EmptyWidget::new()),
            Box::new(EmptyWidget::new()),
        )
        .with_preferred_second_extent(240.0);
        let preset = split.layout_snapshot();
        let small = Rect::new(0.0, 0.0, 960.0, 540.0);
        split.layout(small);
        assert!((split.grab_rect.center().y - 300.0).abs() < 1.0);
        assert_eq!(split.layout_snapshot().ratio, preset.ratio);
        split.layout(Rect::new(0.0, 0.0, 1600.0, 1000.0));
        assert_eq!(split.layout_ratio(), preset.ratio);
        split.restore_layout(&DockSplitterLayout { ratio: 0.75, ..preset });
        split.layout(small);
        assert_eq!(split.layout_ratio(), 0.75);
        assert_eq!(split.grab_rect.center().y, 405.0);
    }

    #[test]
    fn dock_splitter_accessibility_exposes_ratio_and_drag_state() {
        let mut splitter = splitter(SplitDirection::Horizontal);
        splitter.dragging = true;

        let node = splitter.accessibility().expect("splitter should expose accessibility");

        assert_eq!(node.role, AccessibilityRole::Splitter);
        assert_eq!(node.name.as_deref(), Some("Horizontal splitter"));
        assert_eq!(node.state.pressed, Some(true));
        assert_eq!(
            node.value,
            Some(AccessibilityValue::Number {
                value: 0.5,
                min: f64::from(0.1_f32),
                max: f64::from(0.9_f32)
            })
        );
    }

    #[test]
    fn before_child_event_captures_in_grab_zone() {
        let mut splitter = splitter(SplitDirection::Horizontal);
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut ctx = event_ctx(&mut focus, &mut shortcut, &mut tooltip);

        let result = splitter.before_child_event(
            &UiEvent::MouseDown {
                position: splitter.grab_rect.center(),
                button: MouseButton::Left,
                modifiers: Modifiers::none(),
            },
            &mut ctx,
        );

        assert_eq!(result, EventResult::Handled);
        assert!(splitter.dragging);
        assert!(ctx.requests.pointer_capture.is_some());
    }

    #[test]
    fn drag_move_requests_repaint_after_cursor_move_redraw_is_not_global() {
        let mut splitter = splitter(SplitDirection::Horizontal);
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut ctx = event_ctx(&mut focus, &mut shortcut, &mut tooltip);

        assert_eq!(
            splitter.before_child_event(
                &UiEvent::MouseDown {
                    position: splitter.grab_rect.center(),
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            ),
            EventResult::Handled
        );
        ctx.requests.repaint = false;

        assert_eq!(
            splitter.before_child_event(
                &UiEvent::MouseMove {
                    position: Point::new(splitter.grab_rect.center().x + 24.0, 40.0),
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            ),
            EventResult::Handled
        );

        assert!(ctx.requests.repaint);
    }

    #[test]
    fn focus_lost_during_drag_releases_pointer_capture() {
        let mut splitter = splitter(SplitDirection::Horizontal);
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut ctx = event_ctx(&mut focus, &mut shortcut, &mut tooltip);

        assert_eq!(
            splitter.before_child_event(
                &UiEvent::MouseDown {
                    position: splitter.grab_rect.center(),
                    button: MouseButton::Left,
                    modifiers: Modifiers::none(),
                },
                &mut ctx,
            ),
            EventResult::Handled
        );
        ctx.requests.pointer_capture = None;

        assert_eq!(
            splitter.before_child_event(&UiEvent::FocusLost, &mut ctx),
            EventResult::Handled
        );

        assert!(!splitter.dragging);
        assert!(!splitter.handle_hovered);
        assert_eq!(
            ctx.requests.pointer_capture,
            Some(PointerCaptureRequest::Release(splitter.id()))
        );
    }

    #[test]
    fn idle_focus_lost_does_not_release_pointer_capture() {
        let mut splitter = splitter(SplitDirection::Horizontal);
        let mut focus = DummyFocus;
        let mut shortcut = DummyShortcut;
        let mut tooltip = DummyTooltip;
        let mut ctx = event_ctx(&mut focus, &mut shortcut, &mut tooltip);

        assert_eq!(
            splitter.before_child_event(&UiEvent::FocusLost, &mut ctx),
            EventResult::Ignored
        );

        assert_eq!(ctx.requests.pointer_capture, None);
        assert!(!splitter.dragging);
    }

    #[test]
    fn handle_geometry_grows_on_hover_and_drag() {
        let mut splitter = splitter(SplitDirection::Vertical);
        let theme = mondrian_ui_theme::ThemePreset::Dark.build();
        let visual = DockSplitterVisualTokens::from_theme(&theme);

        let mut encoder = RecordingEncoder::default();
        {
            let mut ctx = PaintContext {
                pixels_per_point: 1.0,
                encoder: &mut encoder,
                theme: &theme,
                clip_rect: Rect::new(0.0, 0.0, 200.0, 100.0),
            };
            splitter.paint(&mut ctx);
        }
        assert_eq!(
            encoder.rects.last().map(|r| r.height),
            Some(visual.base_width)
        );

        splitter.handle_hovered = true;
        let mut encoder = RecordingEncoder::default();
        {
            let mut ctx = PaintContext {
                pixels_per_point: 1.0,
                encoder: &mut encoder,
                theme: &theme,
                clip_rect: Rect::new(0.0, 0.0, 200.0, 100.0),
            };
            splitter.paint(&mut ctx);
        }
        assert_eq!(
            encoder.rects.last().map(|r| r.height),
            Some(visual.hover_width)
        );

        splitter.dragging = true;
        let mut encoder = RecordingEncoder::default();
        {
            let mut ctx = PaintContext {
                pixels_per_point: 1.0,
                encoder: &mut encoder,
                theme: &theme,
                clip_rect: Rect::new(0.0, 0.0, 200.0, 100.0),
            };
            splitter.paint(&mut ctx);
        }
        assert_eq!(
            encoder.rects.last().map(|r| r.height),
            Some(visual.drag_width)
        );
    }

    #[test]
    fn handle_visuals_follow_theme_tokens() {
        let mut splitter = splitter(SplitDirection::Horizontal);
        splitter.handle_hovered = true;
        let mut theme = mondrian_ui_theme::ThemePreset::Dark.build();
        theme.spacing.border_standard = 2.0;
        theme.spacing.border_emphasis = 4.0;
        let visual = DockSplitterVisualTokens::from_theme(&theme);
        let mut encoder = RecordingEncoder::default();

        let mut ctx = PaintContext {
            pixels_per_point: 1.0,
            encoder: &mut encoder,
            theme: &theme,
            clip_rect: Rect::new(0.0, 0.0, 200.0, 100.0),
        };
        splitter.paint(&mut ctx);

        assert_eq!(encoder.rects.len(), 3);
        assert_eq!(encoder.rects[0].width, splitter.grab_zone);
        assert_eq!(encoder.radii[0], splitter.grab_zone * 0.5);
        assert_eq!(
            encoder.colors[0],
            crate::paint::color_with_alpha(theme.colors.accent, visual.hover_lane_alpha)
        );
        assert_eq!(encoder.rects[1].width, visual.base_width);
        assert_eq!(encoder.radii[1], 0.0);
        assert_eq!(
            encoder.colors[1],
            crate::paint::color_with_alpha(theme.colors.border, visual.base_alpha)
        );
        assert_eq!(encoder.rects[2].width, visual.hover_width);
        assert_eq!(encoder.radii[2], visual.hover_width * 0.5);
    }

    #[test]
    fn handle_rects_span_full_splitter_bounds() {
        let theme = mondrian_ui_theme::ThemePreset::Dark.build();

        let horizontal = splitter(SplitDirection::Horizontal);
        let mut encoder = RecordingEncoder::default();
        {
            let mut ctx = PaintContext {
                pixels_per_point: 1.0,
                encoder: &mut encoder,
                theme: &theme,
                clip_rect: Rect::new(0.0, 0.0, 200.0, 100.0),
            };
            horizontal.paint(&mut ctx);
        }
        let rect = encoder.rects.last().copied().expect("splitter should draw handle");
        assert_eq!(rect.y, 0.0);
        assert_eq!(rect.height, 100.0);

        let vertical = splitter(SplitDirection::Vertical);
        let mut encoder = RecordingEncoder::default();
        {
            let mut ctx = PaintContext {
                pixels_per_point: 1.0,
                encoder: &mut encoder,
                theme: &theme,
                clip_rect: Rect::new(0.0, 0.0, 200.0, 100.0),
            };
            vertical.paint(&mut ctx);
        }
        let rect = encoder.rects.last().copied().expect("splitter should draw handle");
        assert_eq!(rect.x, 0.0);
        assert_eq!(rect.width, 200.0);
    }

    #[test]
    fn layout_snapshot_restores_nested_splitter_ratios() {
        let left = DockSplitter::new(
            SplitDirection::Vertical,
            0.6,
            Box::new(EmptyWidget::new()),
            Box::new(EmptyWidget::new()),
        );
        let right = DockSplitter::new(
            SplitDirection::Vertical,
            0.65,
            Box::new(EmptyWidget::new()),
            Box::new(EmptyWidget::new()),
        );
        let mut splitter = DockSplitter::new(
            SplitDirection::Horizontal,
            0.28,
            Box::new(left),
            Box::new(right),
        );
        let snapshot = DockSplitterLayout {
            direction: SplitDirection::Horizontal,
            ratio: 0.42,
            children: vec![
                DockSplitterLayout {
                    direction: SplitDirection::Vertical,
                    ratio: 0.33,
                    children: Vec::new(),
                },
                DockSplitterLayout {
                    direction: SplitDirection::Vertical,
                    ratio: 0.77,
                    children: Vec::new(),
                },
            ],
        };

        splitter.restore_layout(&snapshot);
        let restored = splitter.layout_snapshot();

        assert!((restored.ratio - 0.42).abs() < f32::EPSILON);
        assert!((restored.children[0].ratio - 0.33).abs() < f32::EPSILON);
        assert!((restored.children[1].ratio - 0.77).abs() < f32::EPSILON);
    }

    #[test]
    fn restore_layout_ignores_mismatched_root_direction() {
        let mut splitter = DockSplitter::new(
            SplitDirection::Horizontal,
            0.28,
            Box::new(EmptyWidget::new()),
            Box::new(EmptyWidget::new()),
        );
        let snapshot = DockSplitterLayout {
            direction: SplitDirection::Vertical,
            ratio: 0.8,
            children: Vec::new(),
        };

        splitter.restore_layout(&snapshot);

        assert!((splitter.ratio() - 0.28).abs() < f32::EPSILON);
    }
}
