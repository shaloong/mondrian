//! Large editor for a single Layer channel. Edits use the inspector's author targets.
use super::*;
use crate::app::ui_actions::{app_shell_close_modal_action, APP_SHELL_NAMESPACE};
use mondrian_ui_core::types::*;
use mondrian_ui_core::widget::{EventContext, PaintContext};
use mondrian_ui_core::{EventResult, UiEvent};
use mondrian_ui_widgets::DialogSurface;

pub(in crate::app_ui) const OPEN_LAYER_CURVES: &str = "inspector.layer_curves";

pub(super) fn open_action() -> Action {
    Action::Custom {
        namespace: APP_SHELL_NAMESPACE.into(),
        name: OPEN_LAYER_CURVES.into(),
        payload: serde_json::Value::Null,
    }
}

/// Live, resizable layer curve surface owned by the editor shell.
pub struct LayerCurves {
    id: WidgetId,
    surface: DialogSurface,
    bounds: Rect,
    card: Rect,
    header: FlexContainer,
    editor: CurveEditor,
}

impl LayerCurves {
    pub(in crate::app_ui) fn new(
        model: &InspectorPanelModel,
        localizer: &Localizer,
    ) -> Option<Self> {
        let curve = model.layer_curve.clone()?;
        let theme = current_theme();
        let spacing = &theme.spacing;
        let title = Label::new(localizer.text("inspector-animation-editor"))
            .with_font_size(theme.typography.large.font_size)
            .with_padding(0.0, 0.0)
            .popover_foreground();
        let close = AppIcon::Close
            .icon_button()
            .expect("bundled close icon")
            .with_tooltip(localizer.text("details-close"))
            .on_click(app_shell_close_modal_action());
        let selector = property_panels::layer_channel_selector(model, localizer);
        let header = FlexContainer::row(vec![
            FlexChild::flex(Box::new(title), 1.5),
            FlexChild::flex(Box::new(selector), 1.0),
            FlexChild::fixed(Box::new(close)),
        ])
        .with_gap(spacing.md)
        .with_align_items(AlignItems::Center);
        Some(Self {
            id: WidgetId::new(),
            surface: DialogSurface::new(
                Size::ZERO,
                Size::new(
                    spacing.inspector_panel_width * 2.5,
                    spacing.inspector_transform_row_height * 13.0,
                ),
            )
            .with_content_padding(spacing.inspector_content_margin),
            bounds: Rect::ZERO,
            card: Rect::ZERO,
            header,
            editor: property_panels::layer_editor(model, localizer, curve),
        })
    }

    pub(in crate::app_ui) fn refresh(
        &mut self,
        model: &InspectorPanelModel,
        localizer: &Localizer,
    ) -> bool {
        let Some(mut next) = Self::new(model, localizer) else {
            return false;
        };
        if let Some(view) = self.editor.view_state() {
            next.editor.restore_view_state(&view);
        }
        next.id = self.id;
        next.layout(self.bounds);
        *self = next;
        true
    }
}

impl Widget for LayerCurves {
    fn id(&self) -> WidgetId {
        self.id
    }
    fn measure(&self, constraint: LayoutConstraint) -> Size {
        constraint.constrain(self.surface.preferred_size())
    }
    fn layout(&mut self, bounds: Rect) {
        self.bounds = bounds;
        let spacing = &current_theme().spacing;
        self.card = self.surface.card_rect(bounds.inset(spacing.sm, spacing.sm));
        let area = self.surface.content_rect(self.card);
        let h = spacing.inspector_field_height.min(area.height * 0.25);
        self.header.layout(Rect::new(area.x, area.y, area.width, h));
        let inset = (h + spacing.md).min(area.height);
        self.editor.layout(Rect::new(
            area.x,
            area.y + inset,
            area.width,
            area.height - inset,
        ));
    }
    fn event(&mut self, event: &UiEvent, ctx: &mut EventContext) -> EventResult {
        if let UiEvent::KeyDown { key: KeyCode::Escape, modifiers } = event
            && *modifiers == Modifiers::none()
        {
            (ctx.dispatch)(app_shell_close_modal_action());
            return EventResult::Handled;
        }
        EventResult::Ignored
    }
    fn paint(&self, ctx: &mut PaintContext) {
        self.surface.paint(self.bounds, self.card, ctx);
        self.editor.paint(ctx);
        self.header.paint(ctx);
    }
    fn hit_test(&self, point: Point) -> bool {
        self.bounds.contains(point)
    }
    fn child_count(&self) -> usize {
        2
    }
    fn child(&self, index: usize) -> Option<&dyn Widget> {
        match index {
            0 => Some(&self.header),
            1 => Some(&self.editor),
            _ => None,
        }
    }
    fn child_mut(&mut self, index: usize) -> Option<&mut dyn Widget> {
        match index {
            0 => Some(&mut self.header),
            1 => Some(&mut self.editor),
            _ => None,
        }
    }
}
