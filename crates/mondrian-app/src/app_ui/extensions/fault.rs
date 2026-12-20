//! Session-only execution faults. A failed command can retire its own live
//! revision. No failure can persist grants, retry a command or edit a project.
use super::{activate, current, LanguageUpdate, Snapshot, Uuid};
use anyhow::{ensure, Context, Result};
use mondrian_extension_runtime::Failure;
use serde::Serialize;
use std::rc::Rc;

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Code {
    WorkerRejected,
    WorkerExited,
    Deadline,
    InvalidReply,
}

#[derive(Clone, Serialize)]
pub(super) struct Report {
    api: u32,
    request: Uuid,
    command: String,
    revision: u32,
    code: Code,
}

impl Report {
    pub fn summary(&self) -> String {
        format!(
            "{} v{} · {:?} · {}",
            self.command, self.revision, self.code, self.request
        )
    }
}

impl Code {
    pub fn classify(error: &Failure) -> Option<Self> {
        Some(match error {
            Failure::Rejected => Self::WorkerRejected,
            Failure::Exited => Self::WorkerExited,
            Failure::Deadline => Self::Deadline,
            Failure::BadReply => Self::InvalidReply,
            Failure::InvalidInput | Failure::Cancelled | Failure::Io(_) => return None,
        })
    }
}

pub(super) fn suspend(call: &super::Invocation, request: Uuid, code: Code) -> Result<Report> {
    let active = current().context("inactive workbench")?;
    ensure!(active.token == call.token, "expired runtime failure");
    let (owner, _) = call.key.split_once('#').context("invalid command")?;
    let item = active
        .inventory
        .find(owner)
        .filter(|i| i.enabled)
        .context("inactive extension")?;
    let report = Report {
        api: 1,
        request,
        command: call.key.clone(),
        revision: item.package.revision,
        code,
    };
    let mut inventory = active.inventory.clone();
    inventory.suspend(owner)?;
    let mut next = Snapshot::compile(inventory)?;
    next.source = active.source;
    next.faults = active.faults.clone();
    next.faults.insert(owner.to_owned(), report.clone());
    activate(next);
    Ok(report)
}

// Opening the manager or installing an unrelated package must not retry a
// failed revision. Only explicit reload, disable/re-enable or replacement
// clears that session fault. The manager always reviews the stored inventory.
pub(super) fn apply_configured(configured: Rc<Snapshot>) -> Result<LanguageUpdate> {
    let faults = current().map(|s| s.faults.clone()).unwrap_or_default();
    Ok(activate(
        project(&configured, faults)?.map(Rc::new).unwrap_or(configured),
    ))
}

// Keep the configured snapshot intact for consent and durable publication.
// The monitor can project session faults before handing ownership to the UI.
pub(super) fn project(
    configured: &Snapshot,
    mut faults: std::collections::BTreeMap<String, Report>,
) -> Result<Option<Snapshot>> {
    faults.retain(|id, report| {
        configured
            .inventory
            .find(id)
            .is_some_and(|i| i.enabled && i.package.revision == report.revision)
    });
    if faults.is_empty() {
        return Ok(None);
    }
    let mut inventory = configured.inventory.clone();
    for id in faults.keys() {
        inventory.suspend(id)?;
    }
    let mut next = Snapshot::compile(inventory)?;
    next.source = configured.source;
    next.faults = faults;
    Ok(Some(next))
}
