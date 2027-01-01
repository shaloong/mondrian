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
    embedded: bool,
    pub(super) center_header: bool,
    pub(super) surface: DialogSurface,
    bounds: Rect,
    header: FlexContainer,
    footer_top: f32,
    pub(super) list: ScrollView,
    pub(super) footer: FlexContainer,
}

pub(super) fn heading(title: String) -> FlexChild {
    let theme = mondrian_ui_theme::current_theme();
    FlexChild::fixed(Box::new(
        mondrian_ui_widgets::Label::new(title)
            .with_font_size(theme.typography.heading_h3.font_size)
            .popover_foreground()
            .with_padding(0.0, 0.0),
    ))
}

impl ReviewSurface {
    pub(super) fn new() -> Self {
        Self {
            id: WidgetId::new(),
            embedded: false,
            center_header: false,
            surface: DialogSurface::new(Size::new(340.0, 280.0), Size::new(720.0, 520.0))
                .with_content_padding(18.0),
            bounds: Rect::ZERO,
            header: FlexContainer::column(vec![]),
            footer_top: 0.0,
            list: ScrollView::new(None),
            footer: FlexContainer::column(vec![]),
        }
    }

    pub(super) fn embedded() -> Self {
        Self { embedded: true, ..Self::new() }
    }

    pub(super) fn replace_list(&mut self, items: Vec<FlexChild>) {
        self.list = ScrollView::new(Some(Box::new(FlexContainer::column(items).with_gap(6.0))));
        if self.bounds.width > 0.0 && self.bounds.height > 0.0 {
            self.layout(self.bounds);
        }
    }

    pub(super) fn set(&mut self, header: Vec<FlexChild>, items: Vec<FlexChild>, footer: FlexChild) {
        let align = if self.center_header {
            mondrian_ui_layout::AlignItems::Center
        } else {
            mondrian_ui_layout::AlignItems::Start
        };
        self.header = FlexContainer::column(header)
            .with_gap(mondrian_ui_theme::current_theme().spacing.md)
            .with_align_items(align);
        self.footer = FlexContainer::column(vec![footer]);
        self.replace_list(items);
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
        let r = if self.embedded {
            bounds
        } else {
            self.surface.content_rect(self.surface.card_rect(bounds))
        };
        let constraint = LayoutConstraint {
            min: Size::new(0.0, 0.0),
            max: Size::new(r.width, r.height),
        };
        let footer = self.footer.measure(constraint).height.min(r.height);
        let head = self.header.measure(constraint).height.min((r.height - footer).max(0.0));
        let middle = (r.height - head - footer).max(0.0);
        let gap = mondrian_ui_theme::current_theme().spacing.md.min(middle / 3.0);
        let offset = if self.center_header {
            middle * 0.5
        } else {
            0.0
        };
        self.header.layout(Rect::new(r.x, r.y + offset, r.width, head));
        self.list.layout(Rect::new(
            r.x,
            r.y + offset + head + gap,
            r.width,
            (middle - offset - gap * if self.embedded { 2.0 } else { 3.0 }).max(0.0),
        ));
        self.footer_top = r.y + r.height - footer;
        self.footer.layout(Rect::new(r.x, self.footer_top, r.width, footer));
    }
    fn event(&mut self, event: &UiEvent, ctx: &mut EventContext) -> EventResult {
        if !self.embedded && matches!(event, UiEvent::KeyDown { key: KeyCode::Escape, .. }) {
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
        if !self.embedded {
            let card = self.surface.card_rect(self.bounds);
            self.surface.paint(self.bounds, card, ctx);
            self.surface.paint_action_divider(card, self.footer_top, ctx);
        }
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
