//! Host-owned tool window. Extensions supply labels and local command references.
use crate::app::ui_actions::app_shell_close_modal_action;
use crate::app_ui::localization::Localizer;
use mondrian_editor_state::Action;
use mondrian_ui_core::{
    types::*,
    widget::{EventContext, PaintContext},
    EventResult, Widget,
};
use mondrian_ui_widgets::{Button, DialogSurface, Label};
use uuid::Uuid;

pub struct ToolDialog {
    id: WidgetId,
    pub(crate) ticket: Uuid,
    surface: DialogSurface,
    bounds: Rect,
    card: Rect,
    title: Label,
    owner: Label,
    buttons: Vec<Button>,
}

impl ToolDialog {
    pub(super) fn new(
        ticket: Uuid,
        title: String,
        owner: &str,
        rows: Vec<(String, Action, bool)>,
        localizer: &Localizer,
    ) -> Self {
        let mut buttons: Vec<_> = rows
            .into_iter()
            .map(|(label, action, enabled)| Button::new(label).on_click(action).enabled(enabled))
            .collect();
        buttons.push(
            Button::new(localizer.text("pending-close-cancel"))
                .minimal()
                .on_click(app_shell_close_modal_action()),
        );
        let theme = mondrian_ui_theme::current_theme();
        let row = theme.spacing.interact_height;
        let height = 36.0 + (row + 6.0) * (buttons.len() + 2) as f32;
        Self {
            id: WidgetId::new(),
            ticket,
            surface: DialogSurface::new(Size::new(280.0, height), Size::new(440.0, height))
                .with_content_padding(18.0),
            bounds: Rect::ZERO,
            card: Rect::ZERO,
            title: Label::new(title)
                .popover_foreground()
                .with_font_size(theme.typography.heading_h3.font_size),
            owner: Label::new(owner.to_owned())
                .muted()
                .with_font_size(theme.typography.metadata.font_size),
            buttons,
        }
    }
}

impl Widget for ToolDialog {
    fn id(&self) -> WidgetId {
        self.id
    }
    fn measure(&self, _: LayoutConstraint) -> Size {
        self.surface.preferred_size()
    }
    fn layout(&mut self, bounds: Rect) {
        self.bounds = bounds;
        self.card = self.surface.card_rect(bounds);
        let content = self.surface.content_rect(self.card);
        let height = content.height / (self.buttons.len() + 2) as f32;
        let rect = |i: usize| {
            Rect::new(
                content.x,
                content.y + height * i as f32,
                content.width,
                (height - 6.0).max(0.0),
            )
        };
        self.title.layout(rect(0));
        self.owner.layout(rect(1));
        for (i, button) in self.buttons.iter_mut().enumerate() {
            button.layout(rect(i + 2));
        }
    }
    fn event(&mut self, event: &UiEvent, ctx: &mut EventContext) -> EventResult {
        if matches!(event, UiEvent::KeyDown { key: KeyCode::Escape, .. }) {
            (ctx.dispatch)(app_shell_close_modal_action());
            return EventResult::Handled;
        }
        for button in &mut self.buttons {
            if button.event(event, ctx) == EventResult::Handled {
                return EventResult::Handled;
            }
        }
        EventResult::Ignored
    }
    fn paint(&self, ctx: &mut PaintContext) {
        self.surface.paint(self.bounds, self.card, ctx);
        self.title.paint(ctx);
        self.owner.paint(ctx);
        for button in &self.buttons {
            button.paint(ctx);
        }
    }
    fn hit_test(&self, point: Point) -> bool {
        self.bounds.contains(point)
    }
    fn child_count(&self) -> usize {
        self.buttons.len()
    }
    fn child(&self, i: usize) -> Option<&dyn Widget> {
        self.buttons.get(i).map(|b| b as &dyn Widget)
    }
    fn child_mut(&mut self, i: usize) -> Option<&mut dyn Widget> {
        self.buttons.get_mut(i).map(|b| b as &mut dyn Widget)
    }
}
