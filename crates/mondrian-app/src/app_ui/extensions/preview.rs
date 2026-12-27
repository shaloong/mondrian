//! An approval refers only to this host-owned draft. No parameter payload
//! arrives through the confirm button and no step runs before approval.
use super::{
    broker::{self, EditAuthority, Setting},
    query::field_label,
    review::ReviewSurface,
    Action, AppState, AppUiLocale, Uuid, NAMESPACE,
};
use crate::app::ui_actions::app_shell_close_modal_action;
use crate::app_ui::action_availability::app_state_action_enabled;
use anyhow::{ensure, Context, Result};
use mondrian_ui_widgets::{Button, FlexChild, FlexContainer, Label, MultilineTextInput};

pub struct Preview {
    pub(in crate::app_ui) view: ReviewSurface,
    ticket: Uuid,
    call: EditAuthority,
    steps: Option<Vec<Action>>,
    recorded: Option<super::macro_recording::RecordedEdit>,
}

fn value(s: Setting) -> String {
    match s {
        Setting::Position([x, y]) | Setting::Anchor([x, y]) => format!("{x}, {y} px"),
        Setting::Scale([x, y]) => format!("{x} × {y}"),
        Setting::RotationDegrees(v) => format!("{v}°"),
        Setting::Opacity(v) => v.to_string(),
    }
}

fn confirm_action(ticket: Uuid) -> Action {
    Action::Custom {
        namespace: NAMESPACE.into(),
        name: "confirm-edit".into(),
        payload: serde_json::json!(ticket),
    }
}

#[derive(Default)]
pub(super) struct Details {
    pub title: Option<String>,
    pub output: String,
}

impl Preview {
    pub(super) fn prepare(
        request: broker::Request,
        proposals: Vec<broker::Proposal>,
        mut steps: Vec<Action>,
        state: &AppState,
        dialog: Option<Uuid>,
        locale: AppUiLocale,
        details: Details,
    ) -> Result<Self> {
        let recorded = request.recorded_edit(details.title.is_some());
        let (call, action, review) = request.review(state, dialog, proposals, details.title)?;
        steps.push(action);
        let l = super::review::labels(locale)?;
        let label = |s| FlexChild::fixed(Box::new(Label::new(s).wrapped()));
        let mut items = Vec::new();
        if !details.output.is_empty() {
            let title = l.text("extension-script-output");
            items.push(label(title.clone()));
            items.push(FlexChild::fixed(Box::new(
                MultilineTextInput::new(title)
                    .with_text(details.output)
                    .min_lines(2)
                    .read_only(true),
            )));
        }
        if let Some(text) = &review.title {
            items.push(label(l.text("extension-title-replacement")));
            items.push(label(format!("{text:?}")));
            if review.rows.iter().any(|row| row.original.is_some()) {
                items.push(label(l.text("extension-title-originals")));
            }
        }
        for row in review.rows {
            items.push(FlexChild::fixed(Box::new(
                Label::new(row.location).muted().wrapped(),
            )));
            if let Some(original) = row.original {
                items.push(label(format!("{original:?}")));
            }
            for (before, after) in row.changes {
                let field = field_label(&l, after.field());
                items.push(label(format!(
                    "{field}   {}  →  {}",
                    value(before),
                    value(after)
                )));
            }
        }
        Ok(Self::review(call, steps, items, &l, recorded))
    }

    fn review(
        mut call: EditAuthority,
        steps: Vec<Action>,
        items: Vec<FlexChild>,
        l: &super::Localizer,
        recorded: Option<super::macro_recording::RecordedEdit>,
    ) -> Self {
        let ticket = Uuid::new_v4();
        call.set_dialog(ticket);
        let label = |s| FlexChild::fixed(Box::new(Label::new(s)));
        let header = vec![
            super::review::heading(l.text("extension-preview")),
            label(call.title(l)),
        ];
        let footer = FlexChild::fixed(Box::new(
            FlexContainer::row(vec![
                FlexChild::fixed(Box::new(
                    Button::new(l.text("pending-close-cancel"))
                        .secondary()
                        .on_click(app_shell_close_modal_action()),
                )),
                FlexChild::fixed(Box::new(
                    Button::new(l.text("extension-preview-apply"))
                        .primary()
                        .on_click(confirm_action(ticket)),
                )),
            ])
            .with_justify_content(mondrian_ui_layout::JustifyContent::End)
            .with_gap(8.0),
        ));
        let mut view = ReviewSurface::new();
        view.set(header, items, footer);
        Self { view, ticket, call, steps: Some(steps), recorded }
    }

    pub(in crate::app_ui) fn confirm(
        &mut self,
        action: &Action,
        state: &AppState,
    ) -> Result<Vec<Action>> {
        ensure!(
            matches!(action,Action::Custom{namespace,name,payload} if namespace==NAMESPACE && name=="confirm-edit" && *payload==serde_json::json!(self.ticket)),
            "not the active edit preview"
        );
        self.call.confirm_context(state, self.ticket)?;
        let steps = self.steps.as_ref().context("already confirmed")?;
        ensure!(
            steps.iter().all(|step| app_state_action_enabled(step, state)),
            "preview no longer applicable"
        );
        self.steps.take().context("already confirmed")
    }

    pub(in crate::app_ui) fn take_recorded_edit(
        &mut self,
    ) -> Option<super::macro_recording::RecordedEdit> {
        self.recorded.take()
    }

    #[cfg(test)]
    pub(in crate::app_ui) fn approval(&self) -> Action {
        confirm_action(self.ticket)
    }
}
