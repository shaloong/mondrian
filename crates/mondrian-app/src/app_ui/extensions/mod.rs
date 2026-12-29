//! UI-thread snapshot of validated declarative extensions. No execution on load.

fn worker_launcher() -> mondrian_extension_runtime::WorkerLauncher {
    #[cfg(windows)]
    return mondrian_extension_runtime::WorkerLauncher::with_handle_guard(
        mondrian_core::native_child_launch::private_handles,
    );
    #[cfg(not(windows))]
    mondrian_extension_runtime::WorkerLauncher::default()
}

mod access;
mod activity;
mod admission;
pub(super) use admission::clipboard_busy;
mod artifact;
mod broker;
mod bundle;
mod cli;
#[cfg(test)]
use std::ffi::OsString;
mod clip_actions;
pub(super) use clip_actions::ClipActions;
mod compute;
pub(super) use compute::Job;
pub(super) use review::ReviewSurface;
mod dialog;
mod dock;
mod draft;
pub(super) use dock::{DockViews, InactivePanelControl};
mod fault;
mod language;
mod layout;
mod manager;
pub(super) use manager::Manager;
pub(super) mod macro_recording;
mod manifest;
mod monitor;
mod network;
#[cfg(windows)]
mod official_web_windows;
mod provider;
pub(super) use monitor::Monitor;
mod plan;
mod preview;
mod query;
mod range;
mod review;
mod runtime_images;
mod save;
mod script_editor;
pub(super) use script_editor::{Outcome as ScriptEditorOutcome, ScriptEditor};
pub(super) mod shortcuts;
pub(super) use preview::Preview;
pub(super) use save::{CopyPublication, Publication};
mod storage;
#[cfg(test)]
mod tests;
pub(super) mod web;

use super::{
    commands::{default_commands, AppUiCommandDescriptor},
    localization::{AppUiLocale, Localizer},
};
use crate::app::AppState;
use anyhow::{ensure, Context, Result};
use fluent_bundle::FluentResource;
use mondrian_editor_state::{Action, AuthoringSessionId};
use mondrian_ui_widgets::MenuItem;
use serde::{Deserialize, Serialize};
use std::{cell::RefCell, collections::BTreeMap, rc::Rc, sync::Arc};
use uuid::Uuid;

use access::{AccessError, Plans};
pub(super) use dialog::ToolDialog;
pub use language::Tag;
pub(super) use manifest::Slot;
use manifest::{Inventory, Labels};
use plan::available;

const NAMESPACE: &str = "mondrian.extension.v1";
const LABEL_PREFIX: &str = "extension:";

type Builtins = BTreeMap<&'static str, AppUiCommandDescriptor>;

struct Snapshot {
    project_scope: Option<AuthoringSessionId>,
    token: Uuid,
    source: storage::Source,
    publication_path: Option<std::path::PathBuf>,
    inventory: Inventory,
    faults: BTreeMap<String, fault::Report>,
    bundled: manifest::Installed,
    labels: Labels,
    plans: Plans,
    catalogs: Arc<language::Catalogs>,
}

impl Snapshot {
    fn applies_to(&self, state: &AppState) -> bool {
        self.project_scope.is_none() || self.project_scope == state.authoring_session_id()
    }

    fn compile(inventory: Inventory) -> Result<Self> {
        let builtins = default_commands().into_iter().map(|c| (c.id, c)).collect();
        let bundled = clip_actions::bundled()?;
        let (labels, plans) = inventory.validate(&builtins, &bundled)?;
        let mut catalogs = language::Catalogs::new();
        let mut panels = std::collections::BTreeSet::from([Uuid::nil()]);
        for item in &inventory.packages {
            for window in item.package.windows.iter().filter(|w| w.dock) {
                ensure!(
                    panels.insert(dock::panel_id(&item.package.id, &window.id)),
                    "duplicate panel identity"
                );
            }
            for language in &item.package.languages {
                let catalog = language.compile()?;
                if item.enabled && item.allow_language {
                    ensure!(
                        catalogs.insert(language.locale, catalog).is_none(),
                        "conflicting language pack"
                    );
                }
            }
        }
        Ok(Self {
            token: Uuid::new_v4(),
            project_scope: inventory.project_scope()?,
            source: storage::Source::Missing,
            publication_path: None,
            inventory,
            faults: BTreeMap::new(),
            bundled,
            labels,
            catalogs: Arc::new(catalogs),
            plans,
        })
    }

    // Rebuild all projections from one effective permission set. Preserve
    // disk identity, never the invocation token of a previous activation.
    fn reproject(&self, inventory: Inventory) -> Result<Self> {
        let mut next = Self::compile(inventory)?;
        next.source = self.source;
        next.publication_path = self.publication_path.clone();
        next.faults = self.faults.clone();
        Ok(next)
    }

    fn label(&self, locale: AppUiLocale, key: &str, default: &str) -> String {
        self.labels
            .get(locale.language_tag())
            .and_then(|messages| messages.get(key))
            .cloned()
            .unwrap_or_else(|| default.to_owned())
    }
}

// Widgets retain their Fluent bundles for the UI lifetime. Pin just the
// language resources, never an old set of commands or grants.
struct Active {
    recent: activity::Recent,
    monitor: monitor::Subscription,
    snapshot: Rc<Snapshot>,
    languages: Arc<language::Catalogs>,
}
thread_local! { static ACTIVE: RefCell<Option<Active>> = const { RefCell::new(None) }; }

// Rebuild only at the session boundary. An invocation can reach admission
// before the next projection, so also check the scope at point of use.
pub(super) fn end_expired_access(state: &AppState) -> bool {
    let Some(active) = current().filter(|s| !s.applies_to(state)) else {
        return false;
    };
    let mut inventory = active.inventory.clone();
    inventory.end_project_access();
    match active.reproject(inventory) {
        Ok(next) => {
            activate(next);
        }
        Err(error) => {
            tracing::error!(%error, "could not retire project access, suspending extensions");
            let mut bundled = Snapshot::compile(Inventory::default())
                .expect("built-in extension inventory must be valid");
            bundled.source = active.source;
            bundled.faults = active.faults.clone();
            activate(bundled);
        }
    }
    true
}

fn current() -> Option<Rc<Snapshot>> {
    ACTIVE.with_borrow(|slot| slot.as_ref().map(|a| a.snapshot.clone()))
}

#[derive(PartialEq, Eq, Debug)]
enum LanguageUpdate {
    Current,
    RestartRequired,
}

fn activate(snapshot: impl Into<Rc<Snapshot>>) -> LanguageUpdate {
    let snapshot = snapshot.into();
    let languages = ACTIVE
        .with_borrow(|slot| slot.as_ref().map(|a| a.languages.clone()))
        .unwrap_or_else(|| snapshot.catalogs.clone());
    let same = languages.len() == snapshot.catalogs.len()
        && languages.iter().all(|(tag, a)| {
            snapshot
                .catalogs
                .get(tag)
                .is_some_and(|b| a.source == b.source && a.name == b.name)
        });
    ACTIVE.with_borrow_mut(|slot| {
        let mut recent = activity::Recent::new();
        let monitor = slot
            .take()
            .map(|a| {
                // The manager rotates tokens when reopening the same inventory.
                // Never attribute old activity to a changed or unreadable inventory.
                if matches!(snapshot.source, storage::Source::File(_))
                    && a.snapshot.source == snapshot.source
                    && a.snapshot.publication_path == snapshot.publication_path
                {
                    recent = a.recent;
                }
                a.monitor
            })
            .unwrap_or_default();
        monitor.activated(&snapshot);
        *slot = Some(Active { snapshot, languages, monitor, recent });
    });
    if same {
        LanguageUpdate::Current
    } else {
        LanguageUpdate::RestartRequired
    }
}

fn read_inventory(path: &std::path::Path) -> Result<(Rc<Snapshot>, Option<storage::Recovery>)> {
    match storage::inspect(path, current().as_deref()) {
        Ok((snapshot, recovery)) => Ok((Rc::new(snapshot), recovery)),
        Err(e) => {
            // Invalidating outstanding requests also applies to unreadable files.
            let mut empty = Snapshot::compile(Inventory::default())?;
            empty.source = storage::Source::Unreadable;
            activate(empty);
            Err(e)
        }
    }
}

pub(super) fn reload() -> Result<()> {
    let path = storage::path()?;
    runtime_images::recover_instances_background(path.clone());
    let (next, recovery) = read_inventory(&path)?;
    let activation = activate(next);
    if let Some(issue) = recovery {
        return Err(issue.reason.context("invalid inventory; open Manage Extensions to recover"));
    }
    ensure!(
        activation == LanguageUpdate::Current,
        "commands updated; restart Mondrian to apply UI language changes"
    );
    Ok(())
}

pub use cli::run_cli;

pub(super) fn languages() -> Vec<(Tag, String)> {
    ACTIVE.with_borrow(|slot| {
        slot.as_ref()
            .map(|s| s.languages.iter().map(|(tag, c)| (*tag, c.name.clone())).collect())
            .unwrap_or_default()
    })
}

pub(super) fn resource(tag: Tag) -> Option<Arc<FluentResource>> {
    ACTIVE.with_borrow(|slot| Some(slot.as_ref()?.languages.get(&tag)?.resource.clone()))
}

pub(super) fn menu_label(locale: AppUiLocale, id: &str) -> Option<String> {
    contribution_label(locale, id.strip_prefix(LABEL_PREFIX)?)
}

pub(super) fn contribution_label(locale: AppUiLocale, key: &str) -> Option<String> {
    let (owner, local) = key.split_once('#')?;
    let snapshot = current()?;
    let p = &snapshot.active_package(owner)?.package;
    let title = p
        .commands
        .iter()
        .find(|c| c.id == local)
        .map(|c| &c.title)
        .or_else(|| p.windows.iter().find(|w| w.id == local).map(|w| &w.title))?;
    Some(snapshot.label(locale, key, title))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Invocation {
    token: Uuid,
    session: Option<AuthoringSessionId>,
    sequence: Option<mondrian_core::SequenceId>,
    revision: u64,
    target: Option<broker::ClipTarget>,
    #[serde(skip_serializing_if = "Option::is_none")]
    menu_selection: Option<String>,
    key: String,
    dialog: Option<Uuid>,
}

impl Snapshot {
    fn action(&self, state: &AppState, key: String, dialog: Option<Uuid>) -> Action {
        self.named_action("invoke", state, key, dialog, None)
    }

    fn named_action(
        &self,
        name: &str,
        state: &AppState,
        key: String,
        dialog: Option<Uuid>,
        menu_selection: Option<&str>,
    ) -> Action {
        Action::Custom {
            namespace: NAMESPACE.into(),
            name: name.into(),
            payload: serde_json::json!(Invocation {
                token: self.token,
                session: state.authoring_session_id(),
                sequence: state.active_sequence_id(),
                revision: state.project_author_generation(),
                target: plan::target(self, &key, state),
                menu_selection: menu_selection.map(str::to_owned),
                key,
                dialog
            }),
        }
    }
}

// Structural commands also accept audio and linked clips. A fixed-size
// freshness check avoids copying an unbounded selection into every row.
// It never grants access or replaces the broker's exact shot targets.
fn selection_stamp(state: &AppState) -> String {
    let mut hash = blake3::Hasher::new();
    for clip in state.selected_clips() {
        hash.update(clip.clip_id.0.as_bytes());
    }
    hash.finalize().to_string()
}

pub(super) fn append(items: &mut Vec<MenuItem>, slot: Slot, state: &AppState, locale: AppUiLocale) {
    let Some(snapshot) = current() else { return };
    let menu_selection = (slot == Slot::TimelineClip).then(|| selection_stamp(state));
    let mut float_label = None;
    let mut separate_label = None;
    for owner in snapshot.inventory.packages.iter().filter(|i| i.enabled) {
        let p = &owner.package;
        let mut rows = Vec::new();
        let mut add = |id: &str, title: &str, window: bool| {
            let key = format!("{}#{id}", p.id);
            let enabled = window || available(&snapshot, &key, state);
            let item = MenuItem::new(
                snapshot.label(locale, &key, title),
                snapshot.named_action(
                    "invoke",
                    state,
                    key.clone(),
                    None,
                    menu_selection.as_deref(),
                ),
            )
            .with_message_id(format!("{LABEL_PREFIX}{key}"));
            rows.push(if enabled { item } else { item.disabled() });
        };
        for c in p.commands.iter().filter(|c| c.menus.contains(&slot)) {
            add(&c.id, &c.title, false);
        }
        for w in p
            .windows
            .iter()
            .filter(|w| snapshot.window_available(p, w) && w.menus.contains(&slot))
        {
            add(&w.id, &w.title, true);
        }
        for w in p
            .windows
            .iter()
            .filter(|w| snapshot.window_available(p, w) && w.dock && w.menus.contains(&slot))
        {
            let key = format!("{}#{}", p.id, w.id);
            let prefix = float_label.get_or_insert_with(|| {
                Localizer::new(locale).expect("valid UI catalogs").text("extension-float-tool")
            });
            let separate = separate_label.get_or_insert_with(|| {
                Localizer::new(locale)
                    .expect("valid UI catalogs")
                    .text("extension-float-separate")
            });
            let panel_title = snapshot.label(locale, &key, &w.title);
            for (request, label) in [
                ("float", prefix.as_str()),
                ("float-separate", separate.as_str()),
            ] {
                let message = format!("{request}/{LABEL_PREFIX}{key}");
                rows.push(
                    MenuItem::new(
                        format!("{label} · {panel_title}"),
                        snapshot.named_action(
                            request,
                            state,
                            key.clone(),
                            None,
                            menu_selection.as_deref(),
                        ),
                    )
                    .with_message_id(message),
                );
            }
        }
        if !rows.is_empty() {
            items.push(MenuItem::submenu(p.id.clone(), rows));
        }
    }
}

pub(super) fn script_editor_item() -> MenuItem {
    MenuItem::new("Script Editor", ScriptEditor::open_action())
        .with_message_id("extension-script-editor")
}

pub(super) fn macro_recording_item() -> MenuItem {
    MenuItem::new("Record Transform Macro", macro_recording::toggle_action())
        .checked(false)
        .with_message_id("extension-macro-record")
}

pub(super) fn manager_item() -> MenuItem {
    MenuItem::new(
        "Manage Extensions",
        Action::Custom {
            namespace: NAMESPACE.into(),
            name: "manager".into(),
            payload: serde_json::Value::Null,
        },
    )
    .with_message_id("extension-manager")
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
    CopySettings(Box<save::CopyRequest>),
    SaveJson(Box<save::SaveRequest>),
    Open(Box<ToolDialog>),
    Preview(Box<Preview>),
    Compute(Box<compute::Task>),
    Run(RunActions),
}

pub(super) struct RunActions {
    pub actions: Vec<Action>,
    pub recorded: Option<macro_recording::RecordedEdit>,
}

impl RunActions {
    fn plain(actions: Vec<Action>) -> Self {
        Self { actions, recorded: None }
    }
}

pub(super) fn resolve(
    action: &Action,
    state: &AppState,
    locale: AppUiLocale,
    dialog: Option<Uuid>,
) -> Result<Option<Request>> {
    resolve_with_input(action, state, locale, dialog, None)
}

// Captured together from the current native controls. Text never crosses
// the browser or Wasm boundary. Ticks follow only the numeric steps.
#[derive(Default)]
struct PanelInput {
    title: Option<String>,
    ticks: Vec<u16>,
}

fn resolve_with_input(
    action: &Action,
    state: &AppState,
    locale: AppUiLocale,
    dialog: Option<Uuid>,
    input: Option<PanelInput>,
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
    ensure!(
        matches!(name.as_str(), "invoke" | "float" | "float-separate"),
        "unknown extension request"
    );
    let call: Invocation = serde_json::from_value(payload.clone())?;
    let snapshot = call.check(state, dialog)?;
    let (owner, id) = call.key.split_once('#').context("invalid contribution")?;
    let p = &snapshot.active_package(owner).ok_or(AccessError::Inactive)?.package;
    if matches!(name.as_str(), "float" | "float-separate") {
        ensure!(
            dialog.is_none()
                && p.windows
                    .iter()
                    .any(|w| snapshot.window_available(p, w) && w.dock && w.id == id),
            "not a dockable window"
        );
        return Ok(Some(Request::Run(RunActions::plain(vec![
            super::floating_tools::float_action(
                dock::panel_id(owner, id),
                name == "float-separate",
            ),
        ]))));
    }
    if let Some(plan) = snapshot.plans.resolve(&call.key)? {
        return Ok(Some(plan.resolve(state, &call, dialog, locale, input)?));
    }
    ensure!(dialog.is_none(), "nested extension dialog");
    let w = p
        .windows
        .iter()
        .find(|w| snapshot.window_available(p, w) && w.id == id)
        .context("unknown contribution")?;
    if w.dock {
        return Ok(Some(Request::Run(RunActions::plain(vec![
            Action::FocusPanel(mondrian_editor_state::state::PanelKind::Extension(
                dock::panel_id(owner, id),
            )),
        ]))));
    }
    let ticket = Uuid::new_v4();
    let title = snapshot.label(locale, &call.key, &w.title);
    let buttons = dock::buttons(&snapshot, p, w, state, locale, Some(ticket));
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

impl Invocation {
    // Cheap polling guard. Selection and individual grants still require
    // full validation at every handoff, never a snapshot cached by the job.
    fn same_context(&self, state: &AppState, snapshot: &Snapshot) -> bool {
        !state.project_lifecycle_blocks_actions()
            && snapshot.applies_to(state)
            && self.token == snapshot.token
            && self.session == state.authoring_session_id()
            && self.sequence == state.active_sequence_id()
            && self.revision == state.project_author_generation()
    }

    fn check_context(
        &self,
        state: &AppState,
        dialog: Option<Uuid>,
        snapshot: &Snapshot,
        target: impl FnOnce() -> Option<broker::ClipTarget>,
    ) -> Result<()> {
        ensure!(
            self.same_context(state, snapshot)
                && self.dialog == dialog
                && self
                    .menu_selection
                    .as_deref()
                    .is_none_or(|expected| selection_stamp(state) == expected)
                && self.target == target(),
            AccessError::Stale
        );
        Ok(())
    }

    fn check(&self, state: &AppState, dialog: Option<Uuid>) -> Result<Rc<Snapshot>> {
        let snapshot = current().ok_or(AccessError::Inactive)?;
        self.check_context(state, dialog, &snapshot, || {
            plan::target(&snapshot, &self.key, state)
        })?;
        let (owner, _) = self.key.split_once('#').ok_or(AccessError::Stale)?;
        if owner != clip_actions::DEFAULT {
            let path = snapshot.publication_path.as_deref().ok_or(AccessError::Stale)?;
            storage::check_source(path, snapshot.source).map_err(|_| AccessError::Stale)?;
        }
        Ok(snapshot)
    }
}
