//! The UI owns one last dispatch per package and mediated permission.
//! Receipts hold no grants or content. Completing an older receipt cannot
//! overwrite a newer dispatch, even after a package is removed and reinstalled.
use super::{manifest::Permission, AppState, Invocation, Localizer, Snapshot, Uuid, ACTIVE};
use anyhow::{ensure, Context, Result};
use std::{cell::Cell, collections::BTreeMap, rc::Rc};

pub(super) type Recent = BTreeMap<String, BTreeMap<Permission, Entry>>;

pub(super) struct Entry {
    command: String,
    scope: &'static str,
    outcome: Rc<Cell<Outcome>>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Outcome {
    Pending,
    Completed,
    Failed,
    Cancelled,
    Unconfirmed,
}

#[must_use]
pub(super) struct Receipt(Rc<Cell<Outcome>>);

impl Receipt {
    pub(super) fn draft() -> Self {
        Self(Rc::new(Cell::new(Outcome::Pending)))
    }

    pub fn finish(&self, outcome: Outcome) {
        if self.0.get() == Outcome::Pending {
            self.0.set(outcome);
        }
    }
}

impl Drop for Receipt {
    fn drop(&mut self) {
        self.finish(Outcome::Unconfirmed);
    }
}

impl Invocation {
    // Called immediately before dispatch, after preparing the external
    // operation. Only the UI thread reads the current policy and selection.
    pub(super) fn admit_service(
        &self,
        state: &AppState,
        dialog: Option<Uuid>,
        permission: Permission,
    ) -> Result<Receipt> {
        let snapshot = self.check(state, dialog)?;
        ensure!(self.target.is_some(), "missing service target");
        let (id, command) = self.key.split_once('#').context("invalid command")?;
        let plan = snapshot.plans.resolve(&self.key)?.context("unknown command")?;
        let owner = snapshot.active_package(id).context("inactive extension")?;
        ensure!(
            plan.permissions.contains(&permission) && owner.has(permission),
            "service not authorized for command"
        );
        let scope = if owner.project_access(permission) {
            "extension-use-project"
        } else if owner.temporary(permission) {
            "extension-use-load"
        } else {
            "extension-use-saved"
        };
        let outcome = Rc::new(Cell::new(Outcome::Pending));
        ACTIVE.with_borrow_mut(|slot| {
            let active = slot
                .as_mut()
                .filter(|a| a.snapshot.token == snapshot.token)
                .context("inactive extension")?;
            active.recent.entry(id.to_owned()).or_default().insert(
                permission,
                Entry {
                    command: command.to_owned(),
                    scope,
                    outcome: outcome.clone(),
                },
            );
            Ok(Receipt(outcome))
        })
    }
}

pub(super) fn summary(
    snapshot: &Snapshot,
    id: &str,
    permission: Permission,
    labels: &Localizer,
) -> Option<String> {
    ACTIVE.with_borrow(|slot| {
        let active = slot.as_ref().filter(|a| a.snapshot.token == snapshot.token)?;
        let entry = active.recent.get(id)?.get(&permission)?;
        let result = match entry.outcome.get() {
            Outcome::Pending => "extension-use-pending",
            Outcome::Completed => "extension-use-completed",
            Outcome::Cancelled => "extension-use-cancelled",
            Outcome::Failed => "extension-use-failed",
            Outcome::Unconfirmed => "extension-use-unknown",
        };
        Some(format!(
            "{} · {} · {} · {}",
            labels.text("extension-last-use"),
            entry.command,
            labels.text(entry.scope),
            labels.text(result)
        ))
    })
}
