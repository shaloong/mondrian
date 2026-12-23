//! App-shell dialog for naming a workbench layout.

use mondrian_editor_state::Action;
use mondrian_ui_core::types::*;
use mondrian_ui_core::widget::{EventContext, PaintContext};
use mondrian_ui_core::{EventResult, UiEvent, Widget};
use mondrian_ui_widgets::label::LabelColor;
use mondrian_ui_widgets::{Button, DialogSurface, Label, TextInput};

use super::localization::Localizer;
use super::workspace_catalog::WorkspaceEditError;
use crate::app::ui_actions::{app_shell_close_modal_action, APP_SHELL_NAMESPACE};

pub(super) const NEW: &str = "workspace.new";
pub(super) const RENAME: &str = "workspace.rename";
pub(super) const DELETE: &str = "workspace.delete";
pub(super) const CONFIRM: &str = "workspace.confirm";

pub(super) fn workspace_action(name: &str) -> Action {
    Action::Custom {
        namespace: APP_SHELL_NAMESPACE.to_owned(),
        name: name.to_owned(),
        payload: serde_json::Value::Null,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WorkspaceNameMode {
    Create,
    Rename(uuid::Uuid),
}

pub struct WorkspaceNameDialog {
    id: WidgetId,
    mode: WorkspaceNameMode,
    surface: DialogSurface,
    bounds: Rect,
    card: Rect,
    title: Label,
    description: Label,
    input: TextInput,
    error: Label,
    cancel: Button,
    confirm: Button,
}

impl WorkspaceNameDialog {
    pub(super) fn new(mode: WorkspaceNameMode, initial: &str, localizer: &Localizer) -> Self {
        let (title, description) = match mode {
            WorkspaceNameMode::Create => ("workspace-new-title", "workspace-new-description"),
            WorkspaceNameMode::Rename(_) => {
                ("workspace-rename-title", "workspace-rename-description")
            }
        };
        Self {
            id: WidgetId::new(),
            mode,
            surface: DialogSurface::new(Size::new(320.0, 232.0), Size::new(480.0, 232.0))
                .with_content_padding(20.0),
            bounds: Rect::ZERO,
            card: Rect::ZERO,
            title: Label::new(localizer.text(title))
                .popover_foreground()
                .with_font_size(18.0)
                .with_padding(0.0, 0.0),
            description: Label::new(localizer.text(description))
                .muted()
                .with_padding(0.0, 0.0)
                .wrapped(),
            input: TextInput::new(localizer.text("workspace-name")).with_text(initial),
            error: Label::new("")
                .with_semantic_color(LabelColor::Destructive)
                .with_padding(0.0, 0.0)
                .wrapped(),
            cancel: Button::new(localizer.text("workspace-cancel"))
                .secondary()
                .on_click(app_shell_close_modal_action()),
            confirm: Button::new(localizer.text("workspace-save"))
                .primary()
                .on_click(workspace_action(CONFIRM)),
        }
    }

    pub(super) fn mode(&self) -> WorkspaceNameMode {
        self.mode
    }

    pub(super) fn name(&self) -> &str {
        self.input.text()
    }

    pub(super) fn set_error(&mut self, error: WorkspaceEditError, localizer: &Localizer) {
        self.error.set_text(localizer.text(match error {
            WorkspaceEditError::EmptyName => "workspace-error-empty",
            WorkspaceEditError::DuplicateName => "workspace-error-duplicate",
            WorkspaceEditError::Missing => "workspace-error-missing",
            WorkspaceEditError::InvalidLayout => "workspace-error-layout",
        }));
    }
}

impl Widget for WorkspaceNameDialog {
    fn id(&self) -> WidgetId {
        self.id
    }

    fn measure(&self, constraint: LayoutConstraint) -> Size {
        constraint.constrain(self.surface.preferred_size())
    }

    fn layout(&mut self, bounds: Rect) {
        self.bounds = bounds;
        self.card = self.surface.card_rect(bounds);
        let content = self.surface.content_rect(self.card);
        self.title.layout(Rect::new(content.x, content.y, content.width, 26.0));
        self.description
            .layout(Rect::new(content.x, content.y + 32.0, content.width, 40.0));
        self.input.layout(Rect::new(content.x, content.y + 72.0, content.width, 34.0));
        self.error.layout(Rect::new(content.x, content.y + 109.0, content.width, 34.0));
        let button_width = ((content.width - 8.0) * 0.5).clamp(0.0, 108.0);
        let button_y = content.y + content.height - 32.0;
        let right = content.x + content.width;
        self.cancel.layout(Rect::new(
            right - 2.0 * button_width - 8.0,
            button_y,
            button_width,
            32.0,
        ));
        self.confirm.layout(Rect::new(
            right - button_width,
            button_y,
            button_width,
            32.0,
        ));
    }

    fn event(&mut self, event: &UiEvent, ctx: &mut EventContext) -> EventResult {
        // Give the editing control first refusal of IME composition keys.
        if self.input.is_focused()
            && matches!(event, UiEvent::KeyDown { .. })
            && self.input.event(event, ctx) == EventResult::Handled
        {
            return EventResult::Handled;
        }
        match event {
            UiEvent::KeyDown { key: KeyCode::Escape, modifiers }
                if *modifiers == Modifiers::none() =>
            {
                (ctx.dispatch)(app_shell_close_modal_action());
                return EventResult::Handled;
            }
            UiEvent::KeyDown { key: KeyCode::Enter, modifiers }
                if *modifiers == Modifiers::none() =>
            {
                (ctx.dispatch)(workspace_action(CONFIRM));
                return EventResult::Handled;
            }
            UiEvent::MouseDown { position, .. }
                if self.surface.is_outside_card(self.card, *position) =>
            {
                return EventResult::Handled;
            }
            _ => {}
        }
        if matches!(
            event,
            UiEvent::MouseDown { .. } | UiEvent::MouseUp { .. } | UiEvent::MouseMove { .. }
        ) {
            for child in [
                &mut self.input as &mut dyn Widget,
                &mut self.cancel,
                &mut self.confirm,
            ] {
                if child.event(event, ctx) == EventResult::Handled {
                    return EventResult::Handled;
                }
            }
        }
        EventResult::Ignored
    }

    fn paint(&self, ctx: &mut PaintContext) {
        self.surface.paint(self.bounds, self.card, ctx);
        let content = self.surface.content_rect(self.card);
        self.surface
            .paint_action_divider(self.card, content.y + content.height - 32.0, ctx);
        for child in [
            &self.title as &dyn Widget,
            &self.description,
            &self.input,
            &self.error,
            &self.cancel,
            &self.confirm,
        ] {
            child.paint(ctx);
        }
    }

    fn hit_test(&self, point: Point) -> bool {
        self.bounds.contains(point)
    }
    fn child_count(&self) -> usize {
        6
    }

    fn child(&self, index: usize) -> Option<&dyn Widget> {
        match index {
            0 => Some(&self.title),
            1 => Some(&self.description),
            2 => Some(&self.input),
            3 => Some(&self.error),
            4 => Some(&self.cancel),
            5 => Some(&self.confirm),
            _ => None,
        }
    }
    fn child_mut(&mut self, index: usize) -> Option<&mut dyn Widget> {
        match index {
            0 => Some(&mut self.title),
            1 => Some(&mut self.description),
            2 => Some(&mut self.input),
            3 => Some(&mut self.error),
            4 => Some(&mut self.cancel),
            5 => Some(&mut self.confirm),
            _ => None,
        }
    }
}
