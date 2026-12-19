//! UI-thread snapshot of validated declarative extensions. No execution on load.
mod dialog;
mod language;
mod manifest;
mod storage;
#[cfg(test)]
mod tests;

use super::{
    action_availability::{app_state_action_enabled, has_timeline_selection},
    commands::{default_commands, AppUiCommandDescriptor},
    localization::{AppUiLocale, Localizer},
};
use crate::app::AppState;
use anyhow::{ensure, Context, Result};
use fluent_bundle::FluentResource;
use mondrian_editor_state::{Action, AuthoringSessionId};
use mondrian_ui_widgets::MenuItem;
use serde::{Deserialize, Serialize};
use std::{cell::RefCell, collections::BTreeMap, ffi::OsString, rc::Rc, sync::Arc};
use uuid::Uuid;

pub(super) use dialog::ToolDialog;
pub use language::Tag;
pub(super) use manifest::Slot;
use manifest::{Command, Inventory, Labels, When};

const NAMESPACE: &str = "mondrian.extension.v1";
const LABEL_PREFIX: &str = "extension:";

type Builtins = BTreeMap<&'static str, AppUiCommandDescriptor>;

struct Snapshot {
    token: Uuid,
    inventory: Inventory,
    labels: Labels,
    builtins: Builtins,
    catalogs: language::Catalogs,
}

impl Snapshot {
    fn compile(inventory: Inventory) -> Result<Self> {
        let builtins = default_commands().into_iter().map(|c| (c.id, c)).collect();
        let labels = inventory.validate(&builtins)?;
        let mut catalogs = language::Catalogs::new();
        for item in &inventory.packages {
            for language in &item.package.languages {
                let catalog = language.compile()?;
                if item.enabled {
                    ensure!(
                        catalogs.insert(language.locale, catalog).is_none(),
                        "conflicting language pack"
                    );
                }
            }
        }
        Ok(Self {
            token: Uuid::new_v4(),
            inventory,
            labels,
            catalogs,
            builtins,
        })
    }

    fn label(&self, locale: AppUiLocale, key: &str, default: &str) -> String {
        self.labels
            .get(locale.language_tag())
            .and_then(|messages| messages.get(key))
            .cloned()
            .unwrap_or_else(|| default.to_owned())
    }
}

// The native event loop owns one immutable catalog across its views. Formatting
// and drawing take no locks and never touch storage. Workers receive no registry.
thread_local! { static ACTIVE: RefCell<Option<Rc<Snapshot>>> = const { RefCell::new(None) }; }

fn current() -> Option<Rc<Snapshot>> {
    ACTIVE.with(|slot| slot.borrow().clone())
}

fn activate(next: Snapshot) -> Result<()> {
    if let Some(old) = current() {
        // Existing widgets retain Fluent bundles. Never mix language generations.
        ensure!(
            old.catalogs.len() == next.catalogs.len()
                && old.catalogs.iter().all(|(tag, a)| next
                    .catalogs
                    .get(tag)
                    .is_some_and(|b| a.source == b.source && a.name == b.name)),
            "UI language resources changed. Restart Mondrian to apply the new inventory"
        );
    }
    ACTIVE.with(|slot| slot.replace(Some(Rc::new(next))));
    Ok(())
}

pub(super) fn reload() -> Result<()> {
    activate(Snapshot::compile(storage::load(&storage::path()?)?)?)
}

/// Manage one local workbench inventory without starting a window or plugin worker.
pub fn manage(args: &[OsString]) -> Result<String> {
    storage::manage(&storage::path()?, args)
}

pub(super) fn languages() -> Vec<(Tag, String)> {
    current()
        .map(|s| s.catalogs.iter().map(|(tag, c)| (*tag, c.name.clone())).collect())
        .unwrap_or_default()
}

pub(super) fn resource(tag: Tag) -> Option<Arc<FluentResource>> {
    current()?.catalogs.get(&tag).map(|c| c.resource.clone())
}

pub(super) fn menu_label(locale: AppUiLocale, id: &str) -> Option<String> {
    let key = id.strip_prefix(LABEL_PREFIX)?;
    let (owner, local) = key.split_once('#')?;
    let snapshot = current()?;
    let p = &snapshot
        .inventory
        .packages
        .iter()
        .find(|i| i.enabled && i.package.id == owner)?
        .package;
    let title = p
        .commands
        .iter()
        .find(|c| c.id == local)
        .map(|c| &c.title)
        .or_else(|| p.windows.iter().find(|w| w.id == local).map(|w| &w.title))?;
    Some(snapshot.label(locale, key, title))
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Invocation {
    token: Uuid,
    session: Option<AuthoringSessionId>,
    sequence: Option<mondrian_core::SequenceId>,
    revision: u64,
    key: String,
    dialog: Option<Uuid>,
}

impl Snapshot {
    fn action(&self, state: &AppState, key: String, dialog: Option<Uuid>) -> Action {
        Action::Custom {
            namespace: NAMESPACE.into(),
            name: "invoke".into(),
            payload: serde_json::json!(Invocation {
                token: self.token,
                session: state.authoring_session_id(),
                sequence: state.active_sequence_id(),
                revision: state.project_author_generation(),
                key,
                dialog
            }),
        }
    }
}

fn steps(snapshot: &Snapshot, command: &Command, state: &AppState) -> Option<Vec<Action>> {
    match command.when {
        When::Sequence if state.active_sequence_id().is_none() => return None,
        When::Selection if !has_timeline_selection(state) => return None,
        _ => {}
    }
    command
        .steps
        .iter()
        .map(|step| {
            let action = match step {
                manifest::Step::Builtin(id) => snapshot.builtins.get(id.as_str())?.action(),
                manifest::Step::Seek { offset_frames } => {
                    let seq = state.active_sequence()?;
                    let target =
                        state.current_frame().checked_add(i64::from(*offset_frames))?.max(0);
                    Action::Seek(mondrian_core::FramePosition::new(target, seq.time_base()))
                }
            };
            app_state_action_enabled(&action, state).then_some(action)
        })
        .collect()
}

pub(super) fn append(items: &mut Vec<MenuItem>, slot: Slot, state: &AppState, locale: AppUiLocale) {
    let Some(snapshot) = current() else { return };
    for owner in snapshot.inventory.packages.iter().filter(|i| i.enabled) {
        let p = &owner.package;
        let mut rows = Vec::new();
        let mut add = |id: &str, title: &str, enabled: bool| {
            let key = format!("{}#{id}", p.id);
            let item = MenuItem::new(
                snapshot.label(locale, &key, title),
                snapshot.action(state, key.clone(), None),
            )
            .with_message_id(format!("{LABEL_PREFIX}{key}"));
            rows.push(if enabled { item } else { item.disabled() });
        };
        for c in p.commands.iter().filter(|c| c.menus.contains(&slot)) {
            add(&c.id, &c.title, steps(&snapshot, c, state).is_some());
        }
        for w in p.windows.iter().filter(|w| w.menus.contains(&slot)) {
            add(&w.id, &w.title, true);
        }
        if !rows.is_empty() {
            items.push(MenuItem::submenu(p.id.clone(), rows));
        }
    }
}

pub(super) fn reload_item() -> Option<MenuItem> {
    current()?;
    Some(
        MenuItem::new(
            "Reload Extensions",
            Action::Custom {
                namespace: NAMESPACE.into(),
                name: "reload".into(),
                payload: serde_json::Value::Null,
            },
        )
        .with_message_id("menu-reload-extensions"),
    )
}

pub(super) enum Request {
    Reload,
    Open(Box<ToolDialog>),
    Run(Vec<Action>),
}

pub(super) fn resolve(
    action: &Action,
    state: &AppState,
    locale: AppUiLocale,
    dialog: Option<Uuid>,
) -> Result<Option<Request>> {
    let Action::Custom { namespace, name, payload } = action else {
        return Ok(None);
    };
    if namespace != NAMESPACE {
        return Ok(None);
    }
    ensure!(
        !state.project_lifecycle_blocks_actions(),
        "project transition in progress"
    );
    if name == "reload" && payload.is_null() && dialog.is_none() {
        return Ok(Some(Request::Reload));
    }
    ensure!(name == "invoke", "unknown extension request");
    let call: Invocation = serde_json::from_value(payload.clone())?;
    let snapshot = current().context("inactive workbench")?;
    ensure!(
        call.token == snapshot.token
            && call.session == state.authoring_session_id()
            && call.sequence == state.active_sequence_id()
            && call.revision == state.project_author_generation()
            && call.dialog == dialog,
        "stale extension request"
    );
    let (owner, id) = call.key.split_once('#').context("invalid contribution")?;
    let p = &snapshot
        .inventory
        .packages
        .iter()
        .find(|i| i.enabled && i.package.id == owner)
        .context("inactive package")?
        .package;
    if let Some(c) = p.commands.iter().find(|c| c.id == id) {
        return Ok(Some(Request::Run(
            steps(&snapshot, c, state).context("command no longer available")?,
        )));
    }
    ensure!(dialog.is_none(), "nested extension dialog");
    let w = p.windows.iter().find(|w| w.id == id).context("unknown contribution")?;
    let ticket = Uuid::new_v4();
    let title = snapshot.label(locale, &call.key, &w.title);
    let buttons = w
        .buttons
        .iter()
        .map(|key| {
            let command =
                p.commands.iter().find(|c| &c.id == key).expect("validated local reference");
            let full = format!("{owner}#{key}");
            (
                snapshot.label(locale, &full, &command.title),
                snapshot.action(state, full, Some(ticket)),
                steps(&snapshot, command, state).is_some(),
            )
        })
        .collect();
    Ok(Some(Request::Open(Box::new(ToolDialog::new(
        ticket,
        title,
        owner,
        buttons,
        &Localizer::new(locale)?,
    )))))
}

pub(super) fn is_request(action: &Action) -> bool {
    matches!(action,Action::Custom{namespace,..} if namespace==NAMESPACE)
}
