//! Live export settings. The shell owns navigation and focus. All edits still
//! go through the export draft actions, including single-use replacement.
use super::*;
use crate::app::ui_actions::{app_shell_close_modal_action, APP_SHELL_NAMESPACE};
use mondrian_timeline::AudioChannelStripOwner;
use mondrian_ui_core::types::*;
use mondrian_ui_core::widget::{EventContext, PaintContext};
use mondrian_ui_core::{EventResult, UiEvent};
use mondrian_ui_widgets::DialogSurface;

pub(in crate::app_ui) const OPEN_DETAILS: &str = "panel.details";

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(in crate::app_ui) enum DetailPage {
    Overview,
    Format,
    Color,
    Delivery,
    Job(JobId),
    Mixer(SequenceId, AudioChannelStripOwner),
}

impl DetailPage {
    fn dismiss(self) -> Action {
        if self == Self::Overview {
            app_shell_close_modal_action()
        } else {
            Self::Overview.action()
        }
    }

    pub(in crate::app_ui) fn action(self) -> Action {
        Action::Custom {
            namespace: APP_SHELL_NAMESPACE.to_owned(),
            name: OPEN_DETAILS.to_owned(),
            payload: serde_json::json!(self),
        }
    }
}

pub(super) fn form() -> PropertyPanel {
    let spacing = &current_theme().spacing;
    PropertyPanel::with_options(
        "",
        PropertyPanelOptions {
            margin: spacing.lg,
            label_width: spacing.inspector_field_height * 5.0,
            control_gap: spacing.md,
            row_height: spacing.inspector_transform_row_height,
            section_gap: spacing.md,
        },
    )
    .with_embedded_panel_chrome()
}

/// Modal surface for inspecting a job or editing a live export draft.
pub struct DetailDialog {
    id: WidgetId,
    page: DetailPage,
    surface: DialogSurface,
    bounds: Rect,
    card: Rect,
    header: FlexContainer,
    tabs: Option<FlexContainer>,
    body: ScrollView,
    done: Button,
}

impl DetailDialog {
    fn surface(page: DetailPage, model: &ExportPanelModel) -> DialogSurface {
        let spacing = &current_theme().spacing;
        let rows = match page {
            DetailPage::Job(_) => 11.0,
            DetailPage::Overview if model.jobs.is_empty() => 12.0,
            DetailPage::Overview => 16.0,
            _ => 18.0,
        };
        DialogSurface::new(
            Size::ZERO,
            Size::new(
                spacing.inspector_panel_width * 2.0,
                spacing.inspector_transform_row_height * rows,
            ),
        )
        .with_content_padding(spacing.inspector_content_margin)
    }

    fn content(
        page: DetailPage,
        model: &ExportPanelModel,
        localizer: &Localizer,
    ) -> Option<PropertyPanel> {
        Some(match page {
            DetailPage::Overview => export_form(model, localizer),
            DetailPage::Format | DetailPage::Color => export_settings(model, localizer, page),
            DetailPage::Delivery => export_delivery_settings(model, localizer),
            DetailPage::Job(id) => export_job_details(model.jobs.iter().find(|job| job.id == id)?),
            DetailPage::Mixer(..) => return None,
        })
    }

    pub(in crate::app_ui) fn new(
        page: DetailPage,
        model: &ExportPanelModel,
        localizer: &Localizer,
    ) -> Option<Self> {
        let content = Self::content(page, model, localizer)?;
        let theme = current_theme();
        let spacing = &theme.spacing;
        let job = matches!(page, DetailPage::Job(_));
        let overview = page == DetailPage::Overview;
        let title = Label::new(localizer.text(if overview {
            "panel-export"
        } else if job {
            "export-job-details"
        } else {
            "export-settings-title"
        }))
        .with_padding(0.0, 0.0)
        .with_font_size(theme.typography.large.font_size)
        .popover_foreground();
        let close_label = localizer.text("details-close");
        let close: Box<dyn Widget> = match AppIcon::Close.icon_button() {
            Ok(icon) => Box::new(icon.with_tooltip(close_label).on_click(page.dismiss())),
            Err(_) => Box::new(Button::new(close_label).minimal().on_click(page.dismiss())),
        };
        let header = FlexContainer::row(vec![
            FlexChild::flex(Box::new(title), 1.0),
            FlexChild::fixed(close),
        ])
        .with_align_items(AlignItems::Center);
        let tabs = (!job && !overview).then(|| {
            let buttons = [
                (DetailPage::Format, "export-av"),
                (DetailPage::Color, "export-color-output"),
                (DetailPage::Delivery, "export-delivery"),
            ]
            .into_iter()
            .map(|(target, key)| {
                FlexChild::flex(
                    Box::new(
                        Button::new(localizer.text(key))
                            .minimal()
                            .active(page == target)
                            .on_click(target.action()),
                    ),
                    1.0,
                )
            })
            .collect();
            FlexContainer::row(buttons)
                .with_gap(spacing.xs)
                .with_align_items(AlignItems::Stretch)
        });
        Some(Self {
            id: WidgetId::new(),
            page,
            surface: Self::surface(page, model),
            bounds: Rect::ZERO,
            card: Rect::ZERO,
            header,
            tabs,
            body: ScrollView::new(Some(Box::new(content))),
            done: if overview {
                export_submit(model, localizer)
            } else {
                Button::new(localizer.text("details-done")).primary().on_click(page.dismiss())
            },
        })
    }

    pub(in crate::app_ui) fn refresh(
        &mut self,
        previous: &ExportPanelModel,
        model: &ExportPanelModel,
        localizer: &Localizer,
    ) -> bool {
        // Playback and queue notifications also refresh the dock snapshot.
        // Don't discard the focused text editor or an open menu for those.
        if previous.locale != model.locale {
            let Some(fresh) = Self::new(self.page, model, localizer) else {
                return false;
            };
            *self = fresh;
            return true;
        }
        let unchanged = match self.page {
            DetailPage::Overview => previous == model,
            DetailPage::Job(id) => {
                previous.jobs.iter().find(|job| job.id == id)
                    == model.jobs.iter().find(|job| job.id == id)
            }
            DetailPage::Delivery => {
                previous.preset == model.preset
                    && previous.dynamic_hdr == model.dynamic_hdr
                    && previous.ancillary == model.ancillary
                    && previous.ancillary_error == model.ancillary_error
                    && previous.regulatory_pse == model.regulatory_pse
            }
            DetailPage::Format | DetailPage::Color => previous.preset == model.preset,
            DetailPage::Mixer(..) => return false,
        };
        if unchanged {
            return true;
        }
        if self.page == DetailPage::Overview {
            if previous.jobs.is_empty() != model.jobs.is_empty() {
                self.surface = Self::surface(self.page, model);
            }
            // Queue ticks must not destroy a path draft, selection or open preset menu.
            if previous.sequences == model.sequences
                && previous.selected_sequence_id == model.selected_sequence_id
                && previous.range == model.range
                && previous.presets == model.presets
                && previous.selected_preset_idx == model.selected_preset_idx
                && previous.preset == model.preset
                && previous.preset_customized == model.preset_customized
                && previous.output_path == model.output_path
                && previous.output_policy == model.output_policy
                && previous.can_replace_output == model.can_replace_output
                && previous.ancillary_error == model.ancillary_error
                && previous.delivery_error == model.delivery_error
                && previous.status == model.status
                && let Some(panel) = self
                    .body
                    .child_mut(0)
                    .and_then(Widget::as_any_mut)
                    .and_then(|widget| widget.downcast_mut::<PropertyPanel>())
            {
                if !previous.jobs.is_empty() {
                    panel.pop_section();
                }
                if !model.jobs.is_empty() {
                    panel.push_section(export_queue(model, localizer));
                }
                return true;
            }
        }
        let Some(content) = Self::content(self.page, model, localizer) else {
            return false;
        };
        if self.page == DetailPage::Overview {
            self.done = export_submit(model, localizer);
        }
        self.body.replace_child(Box::new(content));
        true
    }
}

impl Widget for DetailDialog {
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
        let h = spacing.inspector_field_height.min(area.height / 4.0);
        self.header.layout(Rect::new(area.x, area.y, area.width, h));
        let mut y = area.y + h + spacing.md;
        if let Some(tabs) = &mut self.tabs {
            tabs.layout(Rect::new(area.x, y, area.width, h));
            y += h + spacing.md;
        }
        let bottom = area.y + area.height - h;
        let w = self.done.measure(LayoutConstraint::LOOSE).width.max(h * 3.0).min(area.width);
        self.done.layout(Rect::new(area.x + area.width - w, bottom, w, h));
        self.body.layout(Rect::new(
            area.x,
            y,
            area.width,
            (bottom - spacing.md - y).max(0.0),
        ));
    }
    fn event(&mut self, event: &UiEvent, ctx: &mut EventContext) -> EventResult {
        if let UiEvent::KeyDown { key: KeyCode::Escape, modifiers } = event
            && *modifiers == Modifiers::none()
        {
            (ctx.dispatch)(self.page.dismiss());
            return EventResult::Handled;
        }
        if matches!(
            event,
            UiEvent::MouseDown { .. }
                | UiEvent::MouseUp { .. }
                | UiEvent::MouseMove { .. }
                | UiEvent::MouseWheel { .. }
        ) {
            for i in 0..self.child_count() {
                if let Some(child) = self.child_mut(i)
                    && child.event(event, ctx) == EventResult::Handled
                {
                    return EventResult::Handled;
                }
            }
        }
        EventResult::Ignored
    }
    fn paint(&self, ctx: &mut PaintContext) {
        self.surface.paint(self.bounds, self.card, ctx);
        let spacing = &ctx.theme.spacing;
        let bottom = self.card.y + self.card.height
            - spacing.inspector_content_margin
            - spacing.inspector_field_height
            - spacing.md * 0.5;
        if bottom > self.card.y {
            ctx.encoder.draw_line(
                Point::new(self.card.x, bottom),
                Point::new(self.card.x + self.card.width, bottom),
                spacing.border_standard,
                ctx.theme.colors.border,
            );
        }
        for i in 0..self.child_count() {
            if let Some(child) = self.child(i) {
                child.paint(ctx);
            }
        }
    }
    fn hit_test(&self, point: Point) -> bool {
        self.bounds.contains(point)
    }
    fn child_count(&self) -> usize {
        3 + usize::from(self.tabs.is_some())
    }
    fn child(&self, index: usize) -> Option<&dyn Widget> {
        match index {
            0 => Some(&self.header),
            1 if self.tabs.is_some() => self.tabs.as_ref().map(|tabs| tabs as &dyn Widget),
            i if i + 2 == self.child_count() => Some(&self.body),
            i if i + 1 == self.child_count() => Some(&self.done),
            _ => None,
        }
    }
    fn child_mut(&mut self, index: usize) -> Option<&mut dyn Widget> {
        let count = self.child_count();
        match index {
            0 => Some(&mut self.header),
            1 if self.tabs.is_some() => self.tabs.as_mut().map(|tabs| tabs as &mut dyn Widget),
            i if i + 2 == count => Some(&mut self.body),
            i if i + 1 == count => Some(&mut self.done),
            _ => None,
        }
    }
}
