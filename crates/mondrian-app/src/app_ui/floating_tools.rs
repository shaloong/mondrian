//! A movable tool group inside the editor surface. The shell owns the mount;
//! the existing dock tab bar, content factories and browser supervisor own
//! selection, widget lifetimes and browser processes respectively.
use super::{extensions::DockViews, localization::Localizer, workspace_layout::FloatingToolLayout};
use crate::app::ui_actions::APP_SHELL_NAMESPACE;
use mondrian_editor_state::{state::PanelKind, Action};
use mondrian_ui_core::{
    EventContext, EventResult, LayoutConstraint, MouseButton, PaintContext, Point, Rect, Size,
    UiEvent, Widget, WidgetId,
};
use mondrian_ui_widgets::{dock_panel::DockPanel, dock_tab_bar::TabInfo, Button};
use uuid::Uuid;

pub(super) const FLOAT: &str = "float_extension_tool";
pub(super) const DOCK: &str = "dock_active_tool";
pub(super) const CLOSE: &str = "close_active_tool";

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FloatToolRequest {
    pub panel: Uuid,
    pub separate: bool,
}

pub(super) fn float_action(panel: Uuid, separate: bool) -> Action {
    Action::Custom {
        namespace: APP_SHELL_NAMESPACE.into(),
        name: FLOAT.into(),
        payload: serde_json::json!(FloatToolRequest { panel, separate }),
    }
}

const BAR: f32 = 32.;
const EDGE: f32 = 14.;

struct Drag {
    start: Point,
    original: Rect,
    resize: bool,
}

pub(super) struct FloatingTools {
    id: WidgetId,
    group_id: Uuid,
    panel: DockPanel,
    dock: Button,
    close: Button,
    viewport: Rect,
    bounds: Rect,
    offset: [f32; 2],
    size: [f32; 2],
    drag: Option<Drag>,
}

impl FloatingTools {
    pub(super) fn new(
        layout: FloatingToolLayout,
        views: &DockViews,
        l: &Localizer,
    ) -> Option<Self> {
        let owner = PanelKind::Extension(*layout.tabs.first()?);
        let tabs = layout
            .tabs
            .into_iter()
            .map(|id| TabInfo {
                label: views.title(id).to_owned(),
                active: id == layout.active,
                panel_kind: Some(PanelKind::Extension(id)),
            })
            .collect();
        let locale = l.locale();
        let views = views.clone();
        let panel = DockPanel::new(owner, tabs, move |kind, _| {
            let PanelKind::Extension(id) = kind else {
                unreachable!("tool group contains only extension windows")
            };
            views.widget(id, locale)
        });
        let id = WidgetId::new();
        let control = |key, name: &str| {
            Button::new(l.text(key)).on_click(Action::Custom {
                namespace: APP_SHELL_NAMESPACE.into(),
                name: name.into(),
                payload: id.0.to_string().into(),
            })
        };
        Some(Self {
            id,
            group_id: layout.group_id,
            panel,
            dock: control("extension-dock-tool", DOCK),
            close: control("extension-close-tool", CLOSE),
            viewport: Rect::ZERO,
            bounds: Rect::ZERO,
            offset: layout.offset,
            size: layout.size,
            drag: None,
        })
    }

    pub(super) fn snapshot(&self) -> FloatingToolLayout {
        let PanelKind::Extension(active) = self.active() else {
            unreachable!("extension group")
        };
        let tabs = self
            .panel
            .tab_kinds()
            .into_iter()
            .filter_map(|kind| match kind {
                PanelKind::Extension(id) => Some(id),
                _ => None,
            })
            .collect();
        FloatingToolLayout {
            group_id: self.group_id,
            tabs,
            active,
            offset: self.offset,
            size: self.size,
        }
    }

    pub(super) fn group_id(&self) -> Uuid {
        self.group_id
    }

    pub(super) fn contains_panel(&self, panel: PanelKind) -> bool {
        self.panel.tab_kinds().contains(&panel)
    }

    pub(super) fn active(&self) -> PanelKind {
        self.panel.active_panel_kind()
    }

    pub(super) fn activate(&mut self, kind: PanelKind) -> bool {
        let Some(index) = self.panel.tab_kinds().iter().position(|tab| *tab == kind) else {
            return false;
        };
        self.panel.set_active_index(index);
        true
    }

    fn handle(&self) -> Rect {
        let b = self.bounds;
        Rect::new(b.x + b.width - EDGE, b.y + b.height - EDGE, EDGE, EDGE)
    }

    fn grip(&self) -> Rect {
        let b = self.bounds;
        Rect::new(b.x, b.y, (b.width - self.controls_width()).max(0.), BAR)
    }

    fn controls_width(&self) -> f32 {
        self.dock.measure(LayoutConstraint::LOOSE).width
            + self.close.measure(LayoutConstraint::LOOSE).width
    }
}

impl Widget for FloatingTools {
    fn id(&self) -> WidgetId {
        self.id
    }
    fn has_transient_interaction(&self) -> bool {
        self.drag.is_some()
    }

    fn measure(&self, constraint: LayoutConstraint) -> Size {
        constraint.constrain(Size::new(self.size[0], self.size[1]))
    }
    fn layout(&mut self, viewport: Rect) {
        self.viewport = viewport;
        // Keep the preferred size while the editor is temporarily smaller.
        let width = self.size[0].max(260.).min(viewport.width);
        let height = self.size[1].max(180.).min(viewport.height);
        let x = viewport.x + self.offset[0].clamp(0., viewport.width - width);
        let y = viewport.y + self.offset[1].clamp(0., viewport.height - height);
        self.bounds = Rect::new(x, y, width, height);
        let controls = self.controls_width().min(width);
        let close = self.close.measure(LayoutConstraint::LOOSE).width.min(controls * 0.6);
        self.close.layout(Rect::new(x + width - close, y, close, BAR));
        self.dock.layout(Rect::new(x + width - controls, y, controls - close, BAR));
        self.panel.layout(Rect::new(
            x + 1.,
            y + BAR,
            (width - 2.).max(0.),
            (height - BAR - EDGE).max(0.),
        ));
    }

    fn event(&mut self, event: &UiEvent, ctx: &mut EventContext) -> EventResult {
        match event {
            UiEvent::MouseDown { position, button: MouseButton::Left, .. }
                if self.grip().contains(*position) || self.handle().contains(*position) =>
            {
                self.drag = Some(Drag {
                    start: *position,
                    original: self.bounds,
                    resize: self.handle().contains(*position),
                });
                ctx.request_pointer_capture(self.id);
            }
            UiEvent::MouseMove { position, .. } => {
                let Some(drag) = &self.drag else {
                    return if self.hit_test(*position) {
                        EventResult::Handled
                    } else {
                        EventResult::Ignored
                    };
                };
                let v = self.viewport;
                let b = drag.original;
                let (dx, dy) = (position.x - drag.start.x, position.y - drag.start.y);
                if drag.resize {
                    self.offset = [b.x - v.x, b.y - v.y];
                    self.size = [
                        (b.width + dx).max(260.).min(v.x + v.width - b.x),
                        (b.height + dy).max(180.).min(v.y + v.height - b.y),
                    ];
                } else {
                    self.offset = [
                        (b.x - v.x + dx).clamp(0., (v.width - b.width).max(0.)),
                        (b.y - v.y + dy).clamp(0., (v.height - b.height).max(0.)),
                    ];
                }
                self.layout(v);
            }
            UiEvent::MouseUp { button: MouseButton::Left, .. } | UiEvent::FocusLost
                if self.drag.is_some() =>
            {
                self.drag = None;
                ctx.release_pointer_capture(self.id);
            }
            // The shell's fallback dispatch visits the dock. Opaque areas
            // of this group must not click or scroll a panel underneath.
            UiEvent::MouseDown { position, .. }
            | UiEvent::MouseUp { position, .. }
            | UiEvent::MouseWheel { position, .. }
                if self.hit_test(*position) =>
            {
                return EventResult::Handled
            }
            _ => return EventResult::Ignored,
        }
        ctx.request_repaint();
        EventResult::Handled
    }

    fn paint(&self, ctx: &mut PaintContext) {
        let b = self.bounds;
        let colors = &ctx.theme.colors;
        ctx.push_clip(b);
        ctx.encoder.draw_rect(b, colors.border, 3.);
        ctx.encoder.draw_rect(
            Rect::new(
                b.x + 1.,
                b.y + 1.,
                (b.width - 2.).max(0.),
                (b.height - 2.).max(0.),
            ),
            colors.popover,
            2.,
        );
        let grip = self.grip().center();
        for y in [grip.y - 2., grip.y + 2.] {
            ctx.encoder.draw_line(
                Point::new(grip.x - 16., y),
                Point::new(grip.x + 16., y),
                1.,
                colors.muted_foreground,
            );
        }
        let (x, y) = (b.x + b.width - 3., b.y + b.height - 3.);
        for d in [5., 9.] {
            ctx.encoder.draw_line(
                Point::new(x - d, y),
                Point::new(x, y - d),
                1.,
                colors.muted_foreground,
            );
        }
        self.panel.paint(ctx);
        self.dock.paint(ctx);
        self.close.paint(ctx);
        ctx.pop_clip();
    }
    fn hit_test(&self, point: Point) -> bool {
        self.bounds.contains(point)
    }
    fn child_hit_test_clip(&self) -> Option<Rect> {
        Some(self.bounds)
    }
    fn child_count(&self) -> usize {
        3
    }
    fn child(&self, index: usize) -> Option<&dyn Widget> {
        match index {
            0 => Some(&self.panel),
            1 => Some(&self.dock),
            2 => Some(&self.close),
            _ => None,
        }
    }
    fn child_mut(&mut self, index: usize) -> Option<&mut dyn Widget> {
        match index {
            0 => Some(&mut self.panel),
            1 => Some(&mut self.dock),
            2 => Some(&mut self.close),
            _ => None,
        }
    }
}
