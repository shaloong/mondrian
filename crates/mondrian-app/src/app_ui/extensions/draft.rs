//! One reviewed editor run owns a private plan and permission scope. The
//! compiled plan and source cannot change while the run is alive.
use super::{
    manifest::{Package, ScriptTransform},
    plan::Plan,
    provider::{EditorLanguage, NativeBinding},
    AppState, Uuid,
};
use anyhow::{ensure, Result};
use std::{cell::Cell, rc::Rc};

pub(super) const TITLE: &str = "mondrian.script-editor#run";
pub(super) const GUEST: &str = "mondrian.script-editor";

pub(super) fn package(
    script: &ScriptTransform,
    language: Option<&EditorLanguage>,
    id: &str,
    title: &str,
) -> Result<Package> {
    ensure!(
        super::manifest::package_id(id),
        "invalid extension identity"
    );
    ensure!(
        script.input.is_selection(),
        "temporary scripts require selection input"
    );
    let step = if let Some(language) = language {
        language.validate()?;
        serde_json::json!({"runtime": {
            "api": script.api, "source": script.source, "reads": script.reads,
            "fields": script.fields, "provider": language.provider
        }})
    } else {
        serde_json::json!({"javascript":script})
    };
    Ok(serde_json::from_value(serde_json::json!({
        "api":1,"id":id,"revision":1,
        "commands":[{
            "id":"run","title":title,"multiple":true,"preview":true,"menus":["edit"],
            "when":"selection",
            "steps":[step]
        }]
    }))?)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    Reviewing,
    Approved,
    Started,
    Revoked,
}

pub(super) struct Run {
    pub(super) invocation: super::Invocation,
    pub(super) plan: Plan,
    pub(super) binding: Option<NativeBinding>,
    status: Cell<Status>,
}

impl Run {
    /// Capture the exact plan, selection and project context before displaying
    /// permissions. A later confirmation cannot authorize a new source or target.
    pub(super) fn review(
        script: &ScriptTransform,
        language: Option<&EditorLanguage>,
        state: &AppState,
    ) -> Result<Rc<Self>> {
        let package = package(script, language, GUEST, "Script")?;
        let builtins = super::default_commands().into_iter().map(|c| (c.id, c)).collect();
        let plan = Plan::compile(&package, &package.commands[0], &builtins)?;
        let snapshot = super::current().ok_or_else(|| anyhow::anyhow!("inactive workbench"))?;
        // Bind the provider publication as part of the single-use review;
        // the worker recreates the same binding from disk before launch.
        let binding = language
            .map(|choice| {
                snapshot
                    .draft_binding(choice)
                    .ok_or_else(|| anyhow::anyhow!("script runtime unavailable"))
            })
            .transpose()?;
        let id = Uuid::new_v4();
        let invocation = super::Invocation {
            token: snapshot.token,
            session: state.authoring_session_id(),
            sequence: state.active_sequence_id(),
            revision: state.project_author_generation(),
            target: plan.target(state),
            menu_selection: None,
            key: TITLE.into(),
            dialog: Some(id),
        };
        ensure!(invocation.target.is_some(), "select editable video clips");
        let run = Rc::new(Self {
            invocation,
            plan,
            binding,
            status: Cell::new(Status::Reviewing),
        });
        run.check_context(state)?;
        Ok(run)
    }

    fn check_context(&self, state: &AppState) -> Result<()> {
        let snapshot = super::current().ok_or_else(|| anyhow::anyhow!("inactive workbench"))?;
        self.invocation.check_context(state, self.invocation.dialog, &snapshot, || {
            self.plan.target(state)
        })?;
        let path = snapshot
            .publication_path
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("missing workbench inventory"))?;
        super::storage::check_epoch(path, snapshot.source)
    }

    pub(super) fn selection_count(&self) -> usize {
        self.invocation.target.as_ref().map_or(0, super::broker::ClipTarget::len)
    }

    pub(super) fn live(&self) -> bool {
        matches!(self.status.get(), Status::Approved | Status::Started)
    }

    pub(super) fn revoke(&self) {
        self.status.set(Status::Revoked);
    }

    pub(super) fn approve(&self, state: &AppState) -> Result<()> {
        ensure!(
            self.status.get() == Status::Reviewing,
            "script review expired"
        );
        // A failed confirmation cannot become valid again after another
        // selection, publication or project transition.
        self.status.set(Status::Revoked);
        self.check_context(state)?;
        self.status.set(Status::Approved);
        Ok(())
    }

    pub(super) fn task(self: &Rc<Self>, state: &AppState) -> Result<Box<super::compute::Task>> {
        ensure!(
            self.status.get() == Status::Approved,
            "script run already consumed"
        );
        self.status.set(Status::Started);
        let request = super::broker::Request::begin_draft(self.clone(), state)?;
        Ok(Box::new(super::compute::Task::new(
            request,
            self.plan.program.clone(),
            Vec::new(),
            self.invocation.dialog,
        )))
    }
}
