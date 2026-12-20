//! An approval refers only to this host-owned draft. No parameter payload
//! arrives through the confirm button and no step runs before approval.
use super::{
    broker::{self, Setting},
    query::field_label,
    review::ReviewSurface,
    Action, AppState, AppUiLocale, Invocation, Uuid, NAMESPACE,
};
use crate::app::ui_actions::app_shell_close_modal_action;
use crate::app_ui::action_availability::app_state_action_enabled;
use anyhow::{ensure, Context, Result};
use mondrian_ui_widgets::{Button, FlexChild, FlexContainer, Label};

pub struct Preview {
    pub(in crate::app_ui) view: ReviewSurface,
    ticket: Uuid,
    call: Invocation,
    steps: Option<Vec<Action>>,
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

impl Preview {
    pub(super) fn prepare(
        request: broker::Request,
        proposals: Vec<broker::Proposal>,
        mut steps: Vec<Action>,
        state: &AppState,
        dialog: Option<Uuid>,
        locale: AppUiLocale,
    ) -> Result<Self> {
        let (call, rows) = request.inspect(state, &proposals)?;
        steps.push(request.finish(state, dialog, proposals)?);
        let l = super::review::labels(locale)?;
        let label = |s| FlexChild::fixed(Box::new(Label::new(s)));
        let mut items = Vec::new();
        for row in rows {
            items.push(FlexChild::fixed(Box::new(Label::new(row.location).muted())));
            for (before, after) in row.changes {
                let field = field_label(&l, after.field());
                items.push(label(format!(
                    "{field}   {}  →  {}",
                    value(before),
                    value(after)
                )));
            }
        }
        Ok(Self::review(call, steps, items, &l))
    }

    pub(super) fn title(
        call: &Invocation,
        state: &AppState,
        locale: AppUiLocale,
        text: String,
    ) -> Result<Self> {
        let (action, rows) = broker::title_replacement(call, state, &text)?;
        let l = super::review::labels(locale)?;
        let line = |s| FlexChild::fixed(Box::new(Label::new(s).wrapped()));
        let mut items = vec![
            line(l.text("extension-title-replacement")),
            line(format!("{text:?}")),
            line(l.text("extension-title-originals")),
        ];
        for (location, original) in rows {
            items.push(line(location));
            items.push(line(format!("{original:?}")));
        }
        Ok(Self::review(call.clone(), vec![action], items, &l))
    }

    fn review(
        mut call: Invocation,
        steps: Vec<Action>,
        items: Vec<FlexChild>,
        l: &super::Localizer,
    ) -> Self {
        let ticket = Uuid::new_v4();
        call.dialog = Some(ticket);
        let label = |s| FlexChild::fixed(Box::new(Label::new(s)));
        let header = vec![label(l.text("extension-preview")), label(call.key.clone())];
        let footer = FlexChild::fixed(Box::new(
            FlexContainer::row(vec![
                FlexChild::fixed(Box::new(
                    Button::new(l.text("pending-close-cancel"))
                        .on_click(app_shell_close_modal_action()),
                )),
                FlexChild::fixed(Box::new(
                    Button::new(l.text("extension-preview-apply")).on_click(confirm_action(ticket)),
                )),
            ])
            .with_gap(8.0),
        ));
        let mut view = ReviewSurface::new();
        view.set(header, items, footer);
        Self { view, ticket, call, steps: Some(steps) }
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
        self.call.check(state, Some(self.ticket))?;
        let steps = self.steps.as_ref().context("already confirmed")?;
        ensure!(
            steps.iter().all(|step| app_state_action_enabled(step, state)),
            "preview no longer applicable"
        );
        self.steps.take().context("already confirmed")
    }

    #[cfg(test)]
    pub(in crate::app_ui) fn approval(&self) -> Action {
        confirm_action(self.ticket)
    }
}
