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
    Queue,
    Format,
    Color,
    Delivery,
    Job(JobId),
    Diagnostics(JobId),
    Mixer(SequenceId, AudioChannelStripOwner),
}

impl DetailPage {
    fn dismiss(self) -> Action {
        match self {
            Self::Overview | Self::Queue => app_shell_close_modal_action(),
            Self::Job(_) => Self::Queue.action(),
            Self::Diagnostics(id) => Self::Job(id).action(),
            _ => Self::Overview.action(),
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
    ready_for_output: bool,
    secondary: Option<Button>,
    done: Button,
}

impl DetailDialog {
    fn surface(page: DetailPage, model: &ExportPanelModel) -> DialogSurface {
        let spacing = &current_theme().spacing;
        let rows = match page {
            DetailPage::Job(id) => {
                if model
                    .jobs
                    .iter()
                    .any(|job| job.id == id && (job.can_retry || job.broadcast_qc.is_some()))
                {
                    8.0
                } else {
                    6.5
                }
            }
            DetailPage::Diagnostics(id) => {
                let lines = model
                    .jobs
                    .iter()
                    .find(|job| job.id == id)
                    .and_then(|job| job.color_diagnostics.as_deref())
                    .map_or(0, |text| text.lines().count());
                7.0 + lines.saturating_sub(3) as f32
            }
            DetailPage::Queue => (4.25 + model.jobs.len() as f32).min(14.0),
            DetailPage::Overview => {
                8.0 + u8::from(model.preset_customized) as f32
                    + u8::from(model.can_replace_output || model.form_error()) as f32
            }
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
        Some(
            match page {
                DetailPage::Overview => export_form(model, localizer),
                DetailPage::Queue if model.jobs.is_empty() => return None,
                DetailPage::Queue => export_queue(model, localizer),
                DetailPage::Format | DetailPage::Color => export_settings(model, localizer, page),
                DetailPage::Delivery => export_delivery_settings(model, localizer),
                DetailPage::Job(id) | DetailPage::Diagnostics(id) => {
                    let job = model.jobs.iter().find(|job| job.id == id)?;
                    let technical = matches!(page, DetailPage::Diagnostics(_));
                    if technical && job.color_diagnostics.is_none() {
                        return None;
                    }
                    export_job_details(job, technical, localizer)
                }
                DetailPage::Mixer(..) => return None,
            }
            .on_dialog_surface(),
        )
    }

    pub(in crate::app_ui) fn new(
        page: DetailPage,
        model: &ExportPanelModel,
        localizer: &Localizer,
    ) -> Option<Self> {
        let content = Self::content(page, model, localizer)?;
        let theme = current_theme();
        let spacing = &theme.spacing;
        let title = Label::new(localizer.text(match page {
            DetailPage::Overview => "panel-export",
            DetailPage::Queue => "export-queue-title",
            DetailPage::Job(_) => "export-job-details",
            DetailPage::Diagnostics(_) => "export-technical",
            _ => "export-settings-title",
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
        let tabs = matches!(
            page,
            DetailPage::Format | DetailPage::Color | DetailPage::Delivery
        )
        .then(|| {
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
            ready_for_output: model.ready_for_output(),
            secondary: Self::secondary(page, model, localizer),
            done: match page {
                DetailPage::Overview => export_submit(model, localizer),
                DetailPage::Queue => Button::new(localizer.text("export-new-job"))
                    .secondary()
                    .on_click(DetailPage::Overview.action()),
                _ => Button::new(localizer.text("details-done")).primary().on_click(page.dismiss()),
            },
        })
    }

    fn queue_label(model: &ExportPanelModel, localizer: &Localizer) -> String {
        if let Some(job) =
            model.jobs.iter().find(|job| matches!(job.state, JobStatus::Running { .. }))
        {
            localizer.format_text(
                "export-queue-progress",
                "percent",
                &job.progress_percent.to_string(),
            )
        } else {
            localizer.format_text(
                "export-queue-heading",
                "count",
                &model.queue_count.to_string(),
            )
        }
    }

    fn secondary(
        page: DetailPage,
        model: &ExportPanelModel,
        localizer: &Localizer,
    ) -> Option<Button> {
        let (label, action) = match page {
            DetailPage::Overview if !model.jobs.is_empty() => (
                Self::queue_label(model, localizer),
                DetailPage::Queue.action(),
            ),
            DetailPage::Queue if model.can_clear_terminal_history => (
                localizer.text("export-clear-finished"),
                export_clear_terminal_history_action(),
            ),
            DetailPage::Job(id)
                if model.jobs.iter().any(|job| job.id == id && job.color_diagnostics.is_some()) =>
            {
                (
                    localizer.text("export-technical"),
                    DetailPage::Diagnostics(id).action(),
                )
            }
            _ => return None,
        };
        Some(Button::new(label).minimal().on_click(action))
    }

    fn navigate(
        &mut self,
        page: DetailPage,
        model: &ExportPanelModel,
        localizer: &Localizer,
    ) -> bool {
        let Some(dialog) = Self::new(page, model, localizer) else {
            return false;
        };
        *self = dialog;
        true
    }

    pub(in crate::app_ui) fn refresh_queue(
        &mut self,
        previous: &[ExportJobModel],
        model: &ExportPanelModel,
        localizer: &Localizer,
    ) -> bool {
        let jobs = &model.jobs;
        match self.page {
            DetailPage::Overview => {
                // Keep the text editor, its IME session and open menus alive.
                if !jobs.is_empty()
                    && let Some(link) = self.secondary.as_mut()
                {
                    link.set_label(Self::queue_label(model, localizer));
                } else {
                    self.secondary = Self::secondary(self.page, model, localizer);
                }
                self.done.set_label(localizer.text(export_submit_label(model)));
                return true;
            }
            DetailPage::Queue if jobs.is_empty() => {
                return self.navigate(DetailPage::Overview, model, localizer);
            }
            DetailPage::Queue => {
                // Progress alone can't replace a pressed Cancel button or move
                // keyboard focus. Rebuild rows only for structural changes.
                if previous.len() == jobs.len()
                    && previous.iter().zip(jobs).all(|(a, b)| {
                        a.id == b.id
                            && a.state == b.state
                            && a.can_cancel == b.can_cancel
                            && a.can_retry == b.can_retry
                            && a.title == b.title
                    })
                {
                    JobProgress::sync(&mut self.body, jobs);
                    return true;
                }
            }
            DetailPage::Job(id) | DetailPage::Diagnostics(id) => {
                let current = jobs.iter().find(|job| job.id == id);
                if current.is_none() {
                    return false;
                }
                if previous.iter().find(|job| job.id == id) == current {
                    return true;
                }
            }
            _ => return true,
        }
        self.secondary = Self::secondary(self.page, model, localizer);
        self.rebuild_body(model, localizer)
    }

    fn rebuild_body(&mut self, model: &ExportPanelModel, localizer: &Localizer) -> bool {
        let Some(content) = Self::content(self.page, model, localizer) else {
            return false;
        };
        self.surface = Self::surface(self.page, model);
        self.body.replace_child(Box::new(content));
        true
    }

    pub(in crate::app_ui) fn refresh(
        &mut self,
        previous: &ExportPanelModel,
        model: &ExportPanelModel,
        localizer: &Localizer,
    ) -> bool {
        if matches!(self.page, DetailPage::Overview | DetailPage::Job(_))
            && model.jobs.iter().any(|job| !previous.jobs.iter().any(|old| old.id == job.id))
        {
            return self.navigate(DetailPage::Queue, model, localizer);
        }
        if previous.locale != model.locale {
            return self.navigate(self.page, model, localizer);
        }
        let unchanged = match self.page {
            DetailPage::Overview => {
                self.refresh_queue(&previous.jobs, model, localizer);
                self.ready_for_output = model.ready_for_output();
                previous.sequences == model.sequences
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
                    && (previous.status == model.status
                        || (!previous.form_error() && !model.form_error()))
            }
            DetailPage::Queue | DetailPage::Job(_) | DetailPage::Diagnostics(_) => {
                return self.refresh_queue(&previous.jobs, model, localizer);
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
        if !unchanged && !self.rebuild_body(model, localizer) {
            return false;
        }
        self.sync_output_button();
        true
    }

    // The destination is the only text editor on the overview. Observe its
    // local value without publishing a draft edit on every keystroke.
    fn output_field(widget: &dyn Widget) -> Option<&TextInput> {
        if let Some(input) = widget.as_any().and_then(|w| w.downcast_ref::<TextInput>()) {
            return Some(input);
        }
        (0..widget.child_count()).find_map(|i| Self::output_field(widget.child(i)?))
    }

    fn sync_output_button(&mut self) {
        if self.page == DetailPage::Overview
            && let Some(input) = Self::output_field(&self.body)
        {
            self.done.set_enabled(self.ready_for_output && !input.text().trim().is_empty());
        }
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
        if let Some(button) = self.secondary.as_mut() {
            let spare = (area.width - w - spacing.sm).max(0.0);
            let width = button.measure(LayoutConstraint::LOOSE).width.min(spare);
            button.layout(Rect::new(area.x, bottom, width, h));
        }
        self.body.layout(Rect::new(
            area.x,
            y,
            area.width,
            (bottom - spacing.md - spacing.sm - y).max(0.0),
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
    fn after_child_event(&mut self, event: &UiEvent, _: &mut EventContext) -> EventResult {
        if !matches!(
            event,
            UiEvent::MouseMove { .. } | UiEvent::MouseWheel { .. }
        ) {
            self.sync_output_button();
        }
        EventResult::Ignored
    }
    fn paint(&self, ctx: &mut PaintContext) {
        self.surface.paint(self.bounds, self.card, ctx);
        if let Some(actions) = self.done.accessibility_bounds() {
            self.surface.paint_action_divider(self.card, actions.y, ctx);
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
        3 + usize::from(self.secondary.is_some()) + usize::from(self.tabs.is_some())
    }
    fn child(&self, index: usize) -> Option<&dyn Widget> {
        match index {
            0 => Some(&self.header),
            1 if self.tabs.is_some() => self.tabs.as_ref().map(|tabs| tabs as &dyn Widget),
            1 if self.secondary.is_some() => {
                self.secondary.as_ref().map(|button| button as &dyn Widget)
            }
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
            1 if self.secondary.is_some() => {
                self.secondary.as_mut().map(|button| button as &mut dyn Widget)
            }
            i if i + 2 == count => Some(&mut self.body),
            i if i + 1 == count => Some(&mut self.done),
            _ => None,
        }
    }
}

// A single determinate indicator for work in progress. Pending and terminal
// jobs have no bar and never present a misleading percentage.
pub(super) struct JobProgress {
    id: WidgetId,
    job: JobId,
    percent: u8,
    label: Label,
    track: Rect,
}

impl JobProgress {
    pub(super) fn new(job: &ExportJobModel) -> Self {
        Self {
            id: WidgetId::new(),
            job: job.id,
            percent: job.progress_percent,
            label: Label::new(format!("{}%", job.progress_percent))
                .with_font_size(current_theme().typography.small.font_size)
                .with_padding(0.0, 0.0),
            track: Rect::ZERO,
        }
    }

    fn sync(root: &mut dyn Widget, jobs: &[ExportJobModel]) {
        if let Some(bar) = root.as_any_mut().and_then(|w| w.downcast_mut::<Self>()) {
            if let Some(job) = jobs.iter().find(|job| job.id == bar.job)
                && job.progress_percent != bar.percent
            {
                bar.percent = job.progress_percent;
                bar.label.set_text(format!("{}%", bar.percent));
            }
            return;
        }
        for index in 0..root.child_count() {
            if let Some(child) = root.child_mut(index) {
                Self::sync(child, jobs);
            }
        }
    }
}

impl Widget for JobProgress {
    fn id(&self) -> WidgetId {
        self.id
    }

    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn measure(&self, constraint: LayoutConstraint) -> Size {
        self.label.measure(constraint)
    }

    fn layout(&mut self, bounds: Rect) {
        let spacing = &current_theme().spacing;
        let width = self.label.measure(LayoutConstraint::LOOSE).width.min(bounds.width);
        self.label.layout(Rect::new(
            bounds.x + bounds.width - width,
            bounds.y,
            width,
            bounds.height,
        ));
        let height = spacing.xs.min(bounds.height);
        self.track = Rect::new(
            bounds.x,
            bounds.y + (bounds.height - height) * 0.5,
            (bounds.width - width - spacing.md).max(0.0),
            height,
        );
    }

    fn event(&mut self, _: &UiEvent, _: &mut EventContext) -> EventResult {
        EventResult::Ignored
    }

    fn paint(&self, ctx: &mut PaintContext) {
        let radius = self.track.height * 0.5;
        ctx.encoder.draw_rect(self.track, ctx.theme.colors.border, radius);
        if self.percent > 0 {
            let width = self.track.width * f32::from(self.percent) / 100.0;
            ctx.encoder.draw_rect(
                Rect { width, ..self.track },
                ctx.theme.colors.primary,
                radius.min(width * 0.5),
            );
        }
        self.label.paint(ctx);
    }

    fn hit_test(&self, _: Point) -> bool {
        false
    }
    fn child_count(&self) -> usize {
        1
    }
    fn child(&self, index: usize) -> Option<&dyn Widget> {
        (index == 0).then_some(&self.label)
    }
    fn child_mut(&mut self, index: usize) -> Option<&mut dyn Widget> {
        (index == 0).then_some(&mut self.label)
    }
}
