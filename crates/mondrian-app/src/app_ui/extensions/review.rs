//! Shared host-owned surface for reviewing packages and proposed edits.
//! The footer stays accessible while only the item list scrolls.
use crate::app::ui_actions::app_shell_close_modal_action;
use mondrian_ui_core::{
    types::*,
    widget::{EventContext, PaintContext},
    EventResult, Widget,
};
use mondrian_ui_widgets::{DialogSurface, FlexChild, FlexContainer, ScrollView};

pub struct ReviewSurface {
    id: WidgetId,
    pub(super) surface: DialogSurface,
    bounds: Rect,
    header: FlexContainer,
    pub(super) list: ScrollView,
    pub(super) footer: FlexContainer,
}

impl ReviewSurface {
    pub(super) fn new() -> Self {
        Self {
            id: WidgetId::new(),
            surface: DialogSurface::new(Size::new(340.0, 280.0), Size::new(720.0, 520.0))
                .with_content_padding(18.0),
            bounds: Rect::ZERO,
            header: FlexContainer::column(vec![]),
            list: ScrollView::new(None),
            footer: FlexContainer::column(vec![]),
        }
    }

    pub(super) fn set(&mut self, header: Vec<FlexChild>, items: Vec<FlexChild>, footer: FlexChild) {
        self.header = FlexContainer::column(header).with_gap(10.0);
        self.list = ScrollView::new(Some(Box::new(FlexContainer::column(items).with_gap(8.0))));
        self.footer = FlexContainer::column(vec![footer]);
        if self.bounds.width > 0.0 && self.bounds.height > 0.0 {
            self.layout(self.bounds);
        }
    }
}

impl Widget for ReviewSurface {
    fn id(&self) -> WidgetId {
        self.id
    }
    fn measure(&self, _: LayoutConstraint) -> Size {
        self.surface.preferred_size()
    }
    fn layout(&mut self, bounds: Rect) {
        self.bounds = bounds;
        // ScrollView can request the entire available height. Reserve the
        // controls first so review and cancellation stay inside the card.
        let r = self.surface.content_rect(self.surface.card_rect(bounds));
        let constraint = LayoutConstraint {
            min: Size::new(0.0, 0.0),
            max: Size::new(r.width, r.height),
        };
        let footer = self.footer.measure(constraint).height.min(r.height);
        let head = self.header.measure(constraint).height.min((r.height - footer).max(0.0));
        let middle = (r.height - head - footer).max(0.0);
        let gap = 10.0f32.min(middle * 0.5);
        self.header.layout(Rect::new(r.x, r.y, r.width, head));
        self.list.layout(Rect::new(
            r.x,
            r.y + head + gap,
            r.width,
            middle - gap * 2.0,
        ));
        self.footer.layout(Rect::new(r.x, r.y + r.height - footer, r.width, footer));
    }
    fn event(&mut self, event: &UiEvent, ctx: &mut EventContext) -> EventResult {
        if matches!(event, UiEvent::KeyDown { key: KeyCode::Escape, .. }) {
            (ctx.dispatch)(app_shell_close_modal_action());
            return EventResult::Handled;
        }
        for i in (0..self.child_count()).rev() {
            if let Some(child) = self.child_mut(i)
                && child.event(event, ctx) == EventResult::Handled
            {
                return EventResult::Handled;
            }
        }
        EventResult::Ignored
    }
    fn paint(&self, ctx: &mut PaintContext) {
        self.surface.paint(self.bounds, self.surface.card_rect(self.bounds), ctx);
        self.header.paint(ctx);
        self.list.paint(ctx);
        self.footer.paint(ctx);
    }
    fn hit_test(&self, p: Point) -> bool {
        self.bounds.contains(p)
    }
    fn child_count(&self) -> usize {
        3
    }
    fn child(&self, i: usize) -> Option<&dyn Widget> {
        match i {
            0 => Some(&self.header),
            1 => Some(&self.list),
            2 => Some(&self.footer),
            _ => None,
        }
    }
    fn child_mut(&mut self, i: usize) -> Option<&mut dyn Widget> {
        match i {
            0 => Some(&mut self.header),
            1 => Some(&mut self.list),
            2 => Some(&mut self.footer),
            _ => None,
        }
    }
}

// A package must not be able to relabel permission grants, cancel/confirm
// actions, or the names of fields the user is authorizing.
pub(super) fn labels(
    locale: super::AppUiLocale,
) -> Result<super::Localizer, crate::app_ui::localization::LocalizationError> {
    use super::AppUiLocale;
    super::Localizer::new(match locale {
        AppUiLocale::Pack(_) => AppUiLocale::EnUs,
        builtin => builtin,
    })
}
