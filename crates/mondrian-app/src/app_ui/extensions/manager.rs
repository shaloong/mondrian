//! Modal-local review. Only the host can stage packages or approve a change.
//! The filesystem and the native picker are touched only on explicit requests.
use super::{
    activate,
    admission::{Modules, Pending},
    artifact::Artifact,
    manifest::{Installed, Permission},
    read_inventory,
    storage::{self, Change},
    Action, AppUiLocale, LanguageUpdate, Localizer, Snapshot, Uuid, NAMESPACE,
};
use crate::app::ui_actions::app_shell_close_modal_action;
use anyhow::{ensure, Context, Result};

#[path = "manager_access.rs"]
mod access;
use access::Temporary;
use mondrian_platform::{FileDialogOutcome, FileFilter, PlatformService};
use mondrian_ui_core::{tree::WidgetTreeView, types::WidgetId, Widget, WidgetTree};
use mondrian_ui_widgets::{Button, FlexChild, FlexContainer, Label, TextInput};
use serde::{Deserialize, Serialize};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};
use std::{
    path::{Path, PathBuf},
    rc::Rc,
};

#[derive(Serialize, Deserialize)]
enum Intent {
    Search(String),
    CopyFault(String),
    Pick,
    StageWorker(String),
    Permissions(String),
    Temporary(Temporary),
    Grant(Permission),
    Revoke(Option<Permission>),
    Enable(String, bool),
    Remove(String),
    Rollback(String),
    ClipActions(String),
    OfficialWeb(bool),
    OfficialWebInstall(String),
    OfficialWebDownload(String),
    OfficialWebSelect(String),
    OfficialWebRollback,
    OfficialWebRemove(String),
    Confirm,
    Cancel,
    Refresh,
    Recover,
}

fn request(token: Uuid, intent: Intent) -> Action {
    Action::Custom {
        namespace: NAMESPACE.into(),
        name: "manage".into(),
        payload: serde_json::json!((token, intent)),
    }
}

struct Review {
    id: String,
    next: Rc<Snapshot>,
    kind: ReviewKind,
}

enum ReviewKind {
    Package,
    Temporary(Temporary, Uuid),
    Grant(Permission),
    Revoke,
    ClipActions,
    OfficialWeb,
    OfficialWebSelect,
    OfficialWebRemove(String),
}

#[derive(Default)]
enum Page {
    #[default]
    Browse,
    Permissions(String),
    Reading(Pending<Artifact>),
    StagingArtifact(Pending<u64>, &'static str, Option<DownloadProgress>),
    Checking(Review, Pending<()>),
    Review(Review),
    Recovery(storage::Recovery),
}

struct DownloadProgress {
    loaded: Arc<AtomicU64>,
    total: u64,
    shown: u64,
    label: Option<WidgetId>,
}

impl DownloadProgress {
    fn percent(&self) -> u64 {
        self.loaded.load(Ordering::Relaxed).min(self.total) * 100 / self.total
    }

    fn text(&self) -> String {
        format!(
            "{}% · {:.1} / {:.1} MiB",
            self.shown,
            self.loaded.load(Ordering::Relaxed).min(self.total) as f64 / (1024. * 1024.),
            self.total as f64 / (1024. * 1024.)
        )
    }
}

impl Page {
    fn initial(recovery: Option<storage::Recovery>) -> Self {
        recovery.map(Self::Recovery).unwrap_or_default()
    }
}

/// One native extension manager dialog, including its pending consent.
pub struct Manager {
    pub(in crate::app_ui) view: super::review::ReviewSurface,
    labels: Localizer,
    session: Option<super::AuthoringSessionId>,
    token: Uuid,
    path: PathBuf,
    inventory: Rc<Snapshot>,
    page: Page,
    query: String,
    diagnostic: String,
    restart: bool,
}

impl Manager {
    pub(in crate::app_ui) fn is_open_request(action: &Action) -> bool {
        matches!(action,Action::Custom{namespace,name,payload} if namespace==NAMESPACE && name=="manager" && payload.is_null())
    }
    pub(in crate::app_ui) fn open(locale: AppUiLocale, state: &super::AppState) -> Result<Self> {
        Self::in_session(storage::path()?, locale, state.authoring_session_id())
    }
    pub(super) fn review_generated(
        locale: AppUiLocale,
        state: &super::AppState,
        package: Artifact,
    ) -> Result<Self> {
        let path = super::current()
            .and_then(|snapshot| snapshot.publication_path.clone())
            .context("missing workbench inventory")?;
        let mut manager = Self::in_session(path, locale, state.authoring_session_id())?;
        ensure!(
            matches!(manager.page, Page::Browse),
            "recover the extension inventory before installing"
        );
        manager.review(Change::Install(package))?;
        manager.rebuild();
        Ok(manager)
    }

    #[cfg(test)]
    fn from_path(path: PathBuf, locale: AppUiLocale) -> Result<Self> {
        Self::in_session(path, locale, None)
    }
    fn in_session(
        path: PathBuf,
        locale: AppUiLocale,
        session: Option<super::AuthoringSessionId>,
    ) -> Result<Self> {
        let (inventory, recovery) = read_inventory(&path)?;
        // Reopening an unchanged manager is not a reload. Keep the runtime
        // grants and faults, but never use them as the base for a saved change.
        let activation = if let Some(active) = super::current().filter(|s| {
            s.source == inventory.source
                && s.publication_path == inventory.publication_path
                && s.inventory.has_temporary()
        }) {
            activate(active.reproject(active.inventory.clone())?)
        } else {
            super::fault::apply_configured(inventory.clone())?
        };
        let restart = activation == LanguageUpdate::RestartRequired;
        let mut manager = Self {
            view: super::review::ReviewSurface::new(),
            session,
            labels: super::review::labels(locale)?,
            token: Uuid::new_v4(),
            path,
            inventory,
            page: Page::initial(recovery),
            query: String::new(),
            diagnostic: String::new(),
            restart,
        };
        manager.rebuild();
        Ok(manager)
    }
    fn review(&mut self, change: Change) -> Result<()> {
        let id = change.id().to_owned();
        let kind = match &change {
            Change::Grant(_, permission) => ReviewKind::Grant(*permission),
            Change::Revoke(..) => ReviewKind::Revoke,
            Change::ClipActions(_) => ReviewKind::ClipActions,
            Change::OfficialWeb(_) => ReviewKind::OfficialWeb,
            Change::OfficialWebSelect(_) | Change::OfficialWebRollback => {
                ReviewKind::OfficialWebSelect
            }
            Change::OfficialWebRemove(version) => ReviewKind::OfficialWebRemove(version.clone()),
            _ => ReviewKind::Package,
        };
        let inspect = change.needs_admission();
        let next = storage::prepare(&self.inventory.inventory, change)?;
        #[cfg(windows)]
        if matches!(kind, ReviewKind::OfficialWebSelect) {
            let mut next = next;
            next.publication_path = Some(self.path.clone());
            let version = super::provider::official_web_version(&next.inventory.web_runtime)
                .context("missing selected Web release")?
                .to_owned();
            let check = Pending::check_official_web(self.path.clone(), version)?;
            self.page = Page::Checking(Review { id, next: Rc::new(next), kind }, check);
            return Ok(());
        }
        self.stage(id, next, kind, inspect)
    }
    fn stage(
        &mut self,
        id: String,
        mut next: Snapshot,
        kind: ReviewKind,
        inspect: bool,
    ) -> Result<()> {
        next.publication_path = Some(self.path.clone());
        let modules = if inspect {
            let item =
                next.inventory.find(&id).ok_or_else(|| anyhow::anyhow!("missing candidate"))?;
            Modules::collect(&item.package)
        } else {
            None
        };
        let review = Review { id, next: Rc::new(next), kind };
        self.page = match modules {
            Some(modules) => Page::Checking(review, Pending::check(modules)?),
            None => Page::Review(review),
        };
        Ok(())
    }
    fn pick(&mut self, path: &Path) -> Result<()> {
        self.page = Page::Reading(Pending::read(path.to_owned())?);
        Ok(())
    }

    fn worker_import_label(worker: &super::provider::Worker) -> &'static str {
        if worker.bundle.is_some() {
            "extension-worker-bundle-import"
        } else {
            "extension-worker-import"
        }
    }

    fn worker_for(&self, id: &str) -> Result<&super::provider::Worker> {
        let item = self.inventory.inventory.find(id).context("unknown extension")?;
        item.package
            .worker_declaration()
            .and_then(|(_, declaration)| declaration.inspect().worker)
            .context("no runtime target for this platform")
    }

    fn stage_worker(&mut self, id: &str, path: PathBuf) -> Result<()> {
        let worker = self.worker_for(id)?.clone();
        self.page = Page::StagingArtifact(
            Pending::stage_worker(
                self.path.clone(),
                self.inventory.source,
                self.inventory.inventory.clone(),
                worker,
                path,
            )?,
            "extension-worker-importing",
            None,
        );
        Ok(())
    }

    #[cfg(windows)]
    fn stage_official_web(&mut self, version: String, archive: PathBuf) -> Result<()> {
        self.page = Page::StagingArtifact(
            Pending::stage_official_web(self.path.clone(), version, archive)?,
            "extension-web-installing",
            None,
        );
        Ok(())
    }

    #[cfg(windows)]
    fn download_official_web(&mut self, version: String) -> Result<()> {
        let release = super::official_web_windows::release(Some(&version))
            .context("unknown official Web release")?;
        let loaded = Arc::new(AtomicU64::new(0));
        self.page = Page::StagingArtifact(
            Pending::download_official_web(self.path.clone(), version, loaded.clone())?,
            "extension-web-downloading",
            Some(DownloadProgress {
                loaded,
                total: release.archive_bytes,
                shown: 0,
                label: None,
            }),
        );
        Ok(())
    }

    pub(in crate::app_ui) fn publication_finished(&mut self) {
        if matches!(self.page, Page::Permissions(_)) {
            self.rebuild();
        }
    }

    pub(in crate::app_ui) fn busy(&self) -> bool {
        matches!(
            self.page,
            Page::Reading(_) | Page::Checking(..) | Page::StagingArtifact(..)
        )
    }

    // Package inspection advances only through a live review page. Explicit
    // image imports run independently against the saved inventory identity,
    // with no UI handle or authority to change grants.
    pub(in crate::app_ui) fn poll(&mut self) -> bool {
        let result = match &mut self.page {
            Page::Reading(read) => {
                let Some(result) = read.poll() else {
                    return false;
                };
                self.page = Page::Browse;
                result.and_then(|package| self.review(Change::Install(package)))
            }
            Page::StagingArtifact(stage, _, progress) => {
                let Some(result) = stage.poll() else {
                    let Some(progress) = progress else {
                        return false;
                    };
                    let percent = progress.percent();
                    if percent == progress.shown {
                        return false;
                    }
                    progress.shown = percent;
                    if let Some(id) = progress.label
                        && let Some(label) = WidgetTreeView::new(&mut self.view)
                            .get_mut(id)
                            .and_then(Widget::as_any_mut)
                            .and_then(|w| w.downcast_mut::<Label>())
                    {
                        label.set_text(progress.text());
                        return true;
                    }
                    return false;
                };
                self.page = Page::Browse;
                result.map(|_| ())
            }
            Page::Checking(_, check) => {
                let Some(result) = check.poll() else {
                    return false;
                };
                let Page::Checking(review, _) = std::mem::take(&mut self.page) else {
                    unreachable!()
                };
                result.map(|()| self.page = Page::Review(review))
            }
            _ => return false,
        };
        self.diagnostic = result.err().map(|e| format!("{e:#}")).unwrap_or_default();
        self.rebuild();
        true
    }
    fn apply(&mut self, intent: Intent, platform: &dyn PlatformService) -> Result<()> {
        match (&self.page, intent) {
            (Page::Recovery(recovery), Intent::Recover) => {
                self.inventory = Rc::new(recovery.reset(&self.path)?);
                self.restart = activate(self.inventory.clone()) == LanguageUpdate::RestartRequired;
                self.page = Page::Browse;
            }
            (Page::Browse | Page::Recovery(_), Intent::Refresh) => {
                let (inventory, recovery) = read_inventory(&self.path)?;
                self.inventory = inventory;
                self.page = Page::initial(recovery);
                self.restart = activate(self.inventory.clone()) == LanguageUpdate::RestartRequired;
            }
            (
                Page::Review(_)
                | Page::Permissions(_)
                | Page::Reading(_)
                | Page::Checking(..)
                | Page::StagingArtifact(..),
                Intent::Cancel,
            ) => self.page = Page::Browse,
            (Page::Review(review), Intent::Confirm) => {
                // Consume consent even if publication loses a race with another editor.
                let next = review.next.clone();
                let temporary = match &review.kind {
                    ReviewKind::Temporary(_, token) => Some(*token),
                    _ => None,
                };
                #[cfg(windows)]
                let removing = match &review.kind {
                    ReviewKind::OfficialWebRemove(version) => Some(version.clone()),
                    _ => None,
                };
                self.page = Page::Browse;
                if let Some(token) = temporary {
                    ensure!(
                        super::current().is_some_and(|active| active.token == token),
                        "expired permission review"
                    );
                    let _guard = storage::guard_source(&self.path, next.source)?;
                    self.restart = activate(next) == LanguageUpdate::RestartRequired;
                    return Ok(());
                }
                storage::publish(&self.path, self.inventory.source, &next)?;
                self.inventory = next;
                self.restart = super::fault::apply_configured(self.inventory.clone())?
                    == LanguageUpdate::RestartRequired;
                #[cfg(windows)]
                if let Some(version) = removing {
                    self.page = Page::StagingArtifact(
                        Pending::remove_official_web(
                            self.path.clone(),
                            version,
                            self.inventory.source,
                        )?,
                        "extension-web-removing",
                        None,
                    );
                }
            }
            (Page::Permissions(id), Intent::Temporary(change)) => {
                self.review_temporary(id.clone(), change)?
            }
            (Page::Permissions(id), Intent::Grant(permission)) => {
                self.review(Change::Grant(id.clone(), permission))?
            }
            (Page::Permissions(id), Intent::Revoke(permission)) => {
                self.review(Change::Revoke(id.clone(), permission))?
            }
            (Page::Browse, Intent::Permissions(id)) => {
                ensure!(
                    self.inventory.inventory.find(&id).is_some(),
                    "unknown package"
                );
                self.page = Page::Permissions(id);
            }
            (Page::Browse, Intent::CopyFault(id)) => {
                let snapshot =
                    super::current().ok_or_else(|| anyhow::anyhow!("inactive workbench"))?;
                let report =
                    snapshot.faults.get(&id).ok_or_else(|| anyhow::anyhow!("no active fault"))?;
                platform
                    .clipboard_copy(&serde_json::to_string(report)?)
                    .map_err(|e| anyhow::anyhow!("clipboard: {e:?}"))?;
            }
            (Page::Browse, Intent::Search(query)) => self.query = query.trim().to_lowercase(),
            (Page::Browse, Intent::Pick) => {
                let title = self.labels.text("extension-pick");
                if let FileDialogOutcome::Selected(paths) =
                    platform.open_file_dialog(&title, &[FileFilter::new("JSON", vec!["json"])])?
                {
                    let [path] = paths.as_slice() else {
                        anyhow::bail!("select one extension")
                    };
                    self.pick(path)?;
                }
            }
            (Page::Browse, Intent::StageWorker(id)) => {
                let title = self.labels.text(Self::worker_import_label(self.worker_for(&id)?));
                if let FileDialogOutcome::Selected(paths) =
                    platform.open_file_dialog(&title, &[])?
                {
                    let [path] = paths.as_slice() else {
                        anyhow::bail!("select one worker image")
                    };
                    self.stage_worker(&id, path.clone())?;
                }
            }
            (Page::Browse, Intent::Enable(id, enabled)) => {
                self.review(Change::Enable(id, enabled))?
            }
            (Page::Browse, Intent::ClipActions(id)) => self.review(Change::ClipActions(id))?,
            (Page::Browse, Intent::OfficialWeb(enabled)) => {
                self.review(Change::OfficialWeb(enabled))?
            }
            #[cfg(windows)]
            (Page::Browse, Intent::OfficialWebDownload(version)) => {
                self.download_official_web(version)?
            }
            #[cfg(windows)]
            (Page::Browse, Intent::OfficialWebInstall(version)) => {
                let title = self.labels.text("extension-web-archive-install");
                if let FileDialogOutcome::Selected(paths) =
                    platform.open_file_dialog(&title, &[FileFilter::new("ZIP", vec!["zip"])])?
                {
                    let [path] = paths.as_slice() else {
                        anyhow::bail!("select one Web runtime archive");
                    };
                    self.stage_official_web(version, path.clone())?;
                }
            }
            (Page::Browse, Intent::OfficialWebSelect(version)) => {
                self.review(Change::OfficialWebSelect(version))?
            }
            (Page::Browse, Intent::OfficialWebRollback) => {
                self.review(Change::OfficialWebRollback)?
            }
            (Page::Browse, Intent::OfficialWebRemove(version)) => {
                self.review(Change::OfficialWebRemove(version))?
            }
            (Page::Browse, Intent::Rollback(id)) => self.review(Change::Rollback(id))?,
            (Page::Browse, Intent::Remove(id)) => self.review(Change::Remove(id))?,
            _ => anyhow::bail!("request not available on this page"),
        }
        Ok(())
    }

    pub(in crate::app_ui) fn applies_to(&self, state: &super::AppState) -> bool {
        self.session == state.authoring_session_id()
    }

    pub(in crate::app_ui) fn handle(
        &mut self,
        action: &Action,
        platform: &dyn PlatformService,
    ) -> Result<()> {
        let Action::Custom { namespace, name, payload } = action else {
            return Ok(());
        };
        ensure!(
            namespace == NAMESPACE && name == "manage",
            "unavailable in extension manager"
        );
        let (token, intent): (Uuid, Intent) = serde_json::from_value(payload.clone())?;
        ensure!(token == self.token, "stale extension manager request");
        self.diagnostic =
            self.apply(intent, platform).err().map(|e| format!("{e:#}")).unwrap_or_default();
        self.rebuild();
        Ok(())
    }
    // Always use the manager's built-in review locale, never a package
    // title or translation, for the source of an authorization request.
    fn publisher_label(&self, publisher: Option<&str>) -> String {
        match publisher {
            Some(key) => format!("{}  {key}", self.labels.text("extension-publisher-key")),
            None => self.labels.text("extension-unsigned"),
        }
    }

    fn runtime_review(&self, snapshot: &Snapshot, id: &str) -> Vec<String> {
        let mut lines = Vec::new();
        let text = |key| self.labels.text(key);
        let fields = |binding: &super::provider::Binding<'_>| {
            let labels = binding
                .selection_fields
                .iter()
                .map(|field| field.label(&self.labels))
                .collect::<Vec<_>>();
            if labels.is_empty() {
                String::new()
            } else {
                format!(
                    " · {} {}",
                    text("extension-runtime-fields"),
                    labels.join(", ")
                )
            }
        };
        if id == super::provider::OFFICIAL_WEB_ID {
            let deployment = super::provider::official_web_deployment(
                &self.path,
                &snapshot.inventory.web_runtime,
            );
            lines.push(format!(
                "{} · {} · {}",
                text("extension-runtime-official"),
                deployment.engine,
                text(snapshot.official_web_launch().label())
            ));
            if let Some(offer) = deployment.selected_offer() {
                lines.push(format!(
                    "v{} · {} · {}",
                    offer.version,
                    offer.arch,
                    text(if offer.installed {
                        "extension-web-files-present"
                    } else {
                        "extension-web-files-missing"
                    })
                ));
                lines.push(format!(
                    "{} {:.1} MiB · {} {:.1} MiB",
                    text("extension-web-download-cost"),
                    offer.download_bytes as f64 / (1024. * 1024.),
                    text("extension-web-install-cost"),
                    offer.installed_bytes as f64 / (1024. * 1024.)
                ));
                lines.push(text("extension-web-managed-source"));
            } else if deployment.source == super::provider::WebDeploymentSource::System {
                lines.push(text("extension-web-system-source"));
            } else if let Some(selected) = &deployment.selected {
                lines.push(format!(
                    "v{selected} · {}",
                    text("extension-runtime-release-unavailable")
                ));
            }
            if let Some(previous) = &deployment.previous {
                lines.push(format!(
                    "{} v{previous}",
                    text("extension-web-retained-version")
                ));
            }
        }
        if let Some(item) = snapshot.inventory.find(id) {
            if let Some((role, provider)) = item.package.worker_declaration() {
                let report = provider.inspect();
                lines.push(format!(
                    "{} · {} · {}",
                    text(if role == Permission::ProvideRuntime {
                        "extension-provider-registration"
                    } else {
                        "extension-native-registration"
                    }),
                    report.service,
                    text(report.launch.label())
                ));
                if let Some(worker) = report.worker {
                    lines.push(format!(
                        "{} / {} · BLAKE3 {}",
                        worker.os, worker.arch, worker.blake3
                    ));
                    if let Some(bundle) = &worker.bundle {
                        lines.push(format!(
                            "{} {:.2} MiB · {}",
                            text("extension-worker-expanded"),
                            bundle.expanded_bytes as f64 / (1024.0 * 1024.0),
                            bundle.files
                        ));
                    }
                }
            }
            for (command, entry) in snapshot.native_commands(&item.package) {
                lines.push(format!(
                    "#{command} · {} · {entry}",
                    text("extension-native-entry")
                ));
            }
            let windows = snapshot.window_providers(&item.package);
            let commands = snapshot.command_providers(&item.package);
            for (entry, binding) in windows.into_iter().chain(commands) {
                let target = binding.minimum.map_or_else(
                    || binding.id.to_owned(),
                    |v| format!("{} ≥ v{v}", binding.id),
                );
                lines.push(format!(
                    "#{entry} · {target} · {} · {}{}",
                    binding.service,
                    text(binding.launch.label()),
                    fields(&binding)
                ));
                if binding.official {
                    lines.push(text("extension-runtime-official"));
                } else {
                    lines.push(format!(
                        "{} · {}",
                        text("extension-key-pinned"),
                        self.publisher_label(binding.publisher)
                    ));
                }
                if let Some(version) = binding.revision {
                    lines.push(format!(
                        "v{version} · {}",
                        self.publisher_label(binding.actual_publisher)
                    ));
                }
            }
        }
        let consumers = snapshot.runtime_consumers(id);
        if !consumers.is_empty() {
            lines.push(text("extension-runtime-windows"));
        }
        for (key, consumer) in consumers {
            let status = text(if consumer.guest_enabled {
                "extension-on"
            } else {
                "extension-off"
            });
            let binding = consumer.binding;
            let minimum = binding.minimum.map_or_else(String::new, |v| format!(" · ≥ v{v}"));
            lines.push(format!(
                "{key} · {status}{minimum} · {}{}",
                text(binding.launch.label()),
                fields(&binding)
            ));
        }
        lines
    }

    fn identity(&self, snapshot: &Snapshot, id: &str, items: &mut Vec<FlexChild>) {
        // Removal has no candidate identity. Show the exact publication being
        // removed while evaluating its consumers against the new inventory.
        if let Some(item) =
            snapshot.inventory.find(id).or_else(|| self.inventory.inventory.find(id))
        {
            items.push(review_line(self.publisher_label(item.package.publisher())));
        }
        items.extend(self.runtime_review(snapshot, id).into_iter().map(review_line));
        for dep in snapshot.dependencies(id) {
            let status = self.labels.text(if dep.enabled {
                "extension-on"
            } else {
                "extension-off"
            });
            items.push(review_line(format!(
                "{}  {} ≥ v{} · v{} · {status}",
                self.labels.text("extension-dependency"),
                dep.id,
                dep.minimum,
                dep.revision
            )));
            let binding = self.labels.text(if dep.pinned {
                "extension-key-pinned"
            } else {
                "extension-key-unpinned"
            });
            items.push(review_line(format!(
                "{binding} · {}",
                self.publisher_label(dep.publisher)
            )));
        }
    }

    fn rebuild(&mut self) {
        self.token = Uuid::new_v4();
        let token = self.token;
        let text = |key: &str| self.labels.text(key);
        let label = |title: String| FlexChild::fixed(Box::new(Label::new(title)));
        let button = |key: &str, intent: Intent| {
            FlexChild::fixed(Box::new(
                Button::new(text(key)).on_click(request(token, intent)),
            ))
        };
        let row = |children| FlexChild::fixed(Box::new(FlexContainer::row(children).with_gap(8.0)));
        let mut header = vec![super::review::heading(text("extension-manager"))];
        if self.restart {
            header.push(label(text("extension-restart")));
        }
        if !self.diagnostic.is_empty() {
            header.push(label(self.diagnostic.clone()));
        }
        let active = super::current().filter(|a| a.source == self.inventory.source);
        let effective = active.as_ref().unwrap_or(&self.inventory);
        let mut items = Vec::new();
        let footer;
        if self.busy() {
            items.push(label(text(
                if let Page::StagingArtifact(_, label, _) = &self.page {
                    label
                } else {
                    "extension-checking-package"
                },
            )));
            if let Page::StagingArtifact(_, _, Some(progress)) = &mut self.page {
                progress.shown = progress.percent();
                let label = Label::new(progress.text()).wrapped();
                progress.label = Some(label.id());
                items.push(FlexChild::fixed(Box::new(label)));
            }
            footer = button("pending-close-cancel", Intent::Cancel);
        } else if let Page::Recovery(recovery) = &self.page {
            items.push(label(text("extension-recovery")));
            items.push(label(text("extension-backup")));
            items.push(label(
                recovery.backup().file_name().unwrap().to_string_lossy().into_owned(),
            ));
            footer = row(vec![
                FlexChild::fixed(Box::new(
                    Button::new(text("pending-close-cancel"))
                        .on_click(app_shell_close_modal_action()),
                )),
                button("menu-reload-extensions", Intent::Refresh),
                button("extension-reset", Intent::Recover),
            ]);
        } else if let Page::Permissions(id) = &self.page {
            items.push(label(id.clone()));
            self.identity(&self.inventory, id, &mut items);
            self.permission_controls(id, active.as_deref(), &mut items);
            footer = button("extension-done", Intent::Cancel);
        } else if let Page::Review(review) = &self.page {
            let id = &review.id;
            items.push(label(id.clone()));
            self.identity(&review.next, id, &mut items);
            let before = self
                .inventory
                .inventory
                .clip_actions
                .as_deref()
                .unwrap_or(super::clip_actions::DEFAULT);
            let after = review
                .next
                .inventory
                .clip_actions
                .as_deref()
                .unwrap_or(super::clip_actions::DEFAULT);
            if before != after {
                items.push(label(text("extension-clip-actions")));
                items.push(label(format!("{before} → {after}")));
            }
            if effective.inventory.has_temporary()
                && !matches!(review.kind, ReviewKind::Temporary(..))
            {
                items.push(label(text("extension-temporary-end")));
            }
            if matches!(review.kind, ReviewKind::ClipActions) {
                if let Some(owner) = review.next.active_package(id) {
                    for key in &owner.package.clip_actions {
                        items.push(label(format!("{id}#{key}")));
                    }
                }
            } else if matches!(review.kind, ReviewKind::OfficialWeb) {
                let enabled = !review.next.inventory.web_runtime.disabled;
                items.push(label(text(if enabled {
                    "extension-enable"
                } else {
                    "extension-disable"
                })));
            } else if matches!(review.kind, ReviewKind::OfficialWebSelect) {
                items.push(label(text("extension-web-select-version")));
            } else if let ReviewKind::OfficialWebRemove(version) = &review.kind {
                items.push(label(format!(
                    "{} v{version}",
                    text("extension-web-remove-version")
                )));
            } else if !matches!(review.kind, ReviewKind::Package) {
                self.permission_review(review, effective, &mut items);
            } else if let Some(item) = review.next.inventory.find(id) {
                if let Some(before) = self.inventory.inventory.find(id)
                    && before.package.revision > item.package.revision
                {
                    items.push(label(format!(
                        "{}  v{} → v{}",
                        text("extension-rollback"),
                        before.package.revision,
                        item.package.revision
                    )));
                }
                items.push(label(self.details(item)));
                self.network_review(&item.package, &mut items);
                items.push(review_line(text("extension-trust")));
                for permission in Permission::ALL {
                    if item.has(permission) {
                        items.push(review_line(text(&format!(
                            "extension-grant-{}",
                            permission.name()
                        ))));
                    }
                }
                for &p in &item.package.optional_permissions {
                    if !item.has(p) {
                        items.push(label(format!(
                            "{} · {}",
                            text("extension-optional-off"),
                            text(&format!("extension-{}", p.name()))
                        )));
                    }
                }
                for title in item
                    .package
                    .commands
                    .iter()
                    .map(|c| &c.title)
                    .chain(item.package.windows.iter().map(|w| &w.title))
                {
                    items.push(label(title.clone()));
                }
            } else {
                items.push(label(text("extension-remove-confirm")));
            }
            footer = row(vec![
                button("pending-close-cancel", Intent::Cancel),
                button("extension-apply", Intent::Confirm),
            ]);
        } else {
            let input = TextInput::new(text("extension-search"))
                .with_text(self.query.clone())
                .on_commit(move |q| request(token, Intent::Search(q.to_owned())));
            header.push(row(vec![
                FlexChild::flex(Box::new(input), 1.0),
                button("extension-pick", Intent::Pick),
                button("menu-reload-extensions", Intent::Refresh),
            ]));
            let official = super::provider::OFFICIAL_WEB_ID;
            let engine = super::provider::official_web_engine();
            let title = text("extension-runtime-official");
            if official.contains(&self.query)
                || engine.to_lowercase().contains(&self.query)
                || title.to_lowercase().contains(&self.query)
            {
                items.push(label(official.into()));
                items.extend(
                    self.runtime_review(&self.inventory, official).into_iter().map(review_line),
                );
                let disabled = self.inventory.inventory.web_runtime.disabled;
                items.push(button(
                    if disabled {
                        "extension-enable"
                    } else {
                        "extension-disable"
                    },
                    Intent::OfficialWeb(disabled),
                ));
                #[cfg(windows)]
                {
                    let deployment = super::provider::official_web_deployment(
                        &self.path,
                        &self.inventory.inventory.web_runtime,
                    );
                    for offer in &deployment.releases {
                        let current = deployment.selected.as_deref() == Some(offer.version);
                        let status = if offer.retirement_pending {
                            "extension-web-retirement-pending"
                        } else if current && offer.installed {
                            "extension-web-current-version"
                        } else if offer.installed {
                            "extension-web-files-present"
                        } else {
                            "extension-web-files-missing"
                        };
                        items.push(label(format!(
                            "v{} · {} · {:.1} MiB / {:.1} MiB",
                            offer.version,
                            text(status),
                            offer.download_bytes as f64 / (1024. * 1024.),
                            offer.installed_bytes as f64 / (1024. * 1024.)
                        )));
                        items.push(review_line(offer.download_url.clone()));
                        items.push(button(
                            "extension-web-download",
                            Intent::OfficialWebDownload(offer.version.into()),
                        ));
                        let mut actions = vec![button(
                            "extension-web-archive-install",
                            Intent::OfficialWebInstall(offer.version.into()),
                        )];
                        if offer.installed && !current {
                            actions.push(button(
                                "extension-web-select-version",
                                Intent::OfficialWebSelect(offer.version.into()),
                            ));
                        }
                        if offer.installed || offer.retirement_pending {
                            actions.push(button(
                                "extension-web-remove-version",
                                Intent::OfficialWebRemove(offer.version.into()),
                            ));
                        }
                        items.push(row(actions));
                    }
                    if deployment.previous.as_ref().is_some_and(|version| {
                        deployment
                            .releases
                            .iter()
                            .any(|offer| offer.version == version && offer.installed)
                    }) {
                        items.push(button(
                            "extension-web-rollback-version",
                            Intent::OfficialWebRollback,
                        ));
                    }
                }
            }
            for item in &self.inventory.inventory.packages {
                let p = &item.package;
                if !p.id.contains(&self.query)
                    && !p
                        .commands
                        .iter()
                        .map(|c| &c.title)
                        .chain(p.windows.iter().map(|w| &w.title))
                        .any(|t| t.to_lowercase().contains(&self.query))
                {
                    continue;
                }
                items.push(label(p.id.clone()));
                items.push(review_line(self.publisher_label(item.package.publisher())));
                if let Some((role, provider)) = p.worker_declaration() {
                    items.push(review_line(text(if role == Permission::ProvideRuntime {
                        "extension-provider-registration"
                    } else {
                        "extension-native-registration"
                    })));
                    let report = provider.inspect();
                    items.push(review_line(text(report.launch.label())));
                    if let Some(worker) = report.worker {
                        if let Some(bundle) = &worker.bundle {
                            items.push(label(format!(
                                "{} {:.2} MiB · {}",
                                text("extension-worker-expanded"),
                                bundle.expanded_bytes as f64 / (1024.0 * 1024.0),
                                bundle.files
                            )));
                        }
                        match super::runtime_images::stored_bytes(&self.path, worker) {
                            Ok(Some(bytes)) => items.push(label(format!(
                                "{} · {:.2} MiB",
                                text("extension-worker-stored"),
                                bytes as f64 / (1024.0 * 1024.0)
                            ))),
                            Ok(None) => items.push(label(text("extension-worker-missing"))),
                            Err(_) => items.push(label(text("extension-worker-invalid"))),
                        }
                        items.push(button(
                            Self::worker_import_label(worker),
                            Intent::StageWorker(p.id.clone()),
                        ));
                    }
                }
                if effective.active_package(&p.id).is_some_and(Installed::has_temporary) {
                    items.push(label(text("extension-temporary-active")));
                }
                items.push(FlexChild::fixed(Box::new(
                    Label::new(self.details(item)).muted(),
                )));
                let suspended = item.enabled
                    && active.as_ref().is_some_and(|s| s.active_package(&p.id).is_none());
                if suspended {
                    if let Some(report) = active.as_ref().and_then(|s| s.faults.get(&p.id)) {
                        items.push(label(text("extension-suspended")));
                        items.push(label(report.summary()));
                        items.push(button(
                            "extension-copy-report",
                            Intent::CopyFault(p.id.clone()),
                        ));
                    } else {
                        items.push(label(text("extension-suspended-dependency")));
                    }
                }
                let mut actions = vec![button(
                    if item.enabled {
                        "extension-disable"
                    } else {
                        "extension-enable"
                    },
                    Intent::Enable(p.id.clone(), !item.enabled),
                )];
                if p.permissions().next().is_some() {
                    actions.push(button(
                        "extension-permissions",
                        Intent::Permissions(p.id.clone()),
                    ));
                }
                actions.push(button("extension-remove", Intent::Remove(p.id.clone())));
                items.push(row(actions));
                if item.enabled && self.inventory.offers_clip_actions(p) {
                    if self.inventory.inventory.clip_actions.as_ref() == Some(&p.id) {
                        items.push(button(
                            "extension-default-clip-actions",
                            Intent::ClipActions(super::clip_actions::DEFAULT.into()),
                        ));
                    } else if !suspended {
                        items.push(button(
                            "extension-use-clip-actions",
                            Intent::ClipActions(p.id.clone()),
                        ));
                    }
                }
                if let Some(prior) = &item.previous {
                    items.push(row(vec![
                        button("extension-rollback", Intent::Rollback(p.id.clone())),
                        label(format!("v{}", prior.revision)),
                    ]));
                }
            }
            if items.is_empty() {
                items.push(label(text("extension-empty")));
            }
            footer = FlexChild::fixed(Box::new(
                Button::new(text("extension-done"))
                    .primary()
                    .on_click(app_shell_close_modal_action()),
            ));
        }
        self.view.set(header, items, footer);
    }
    fn details(&self, item: &Installed) -> String {
        let mut fields = vec![
            format!("v{}", item.package.revision),
            self.labels.text(if item.enabled {
                "extension-on"
            } else {
                "extension-off"
            }),
        ];
        for permission in Permission::ALL {
            if item.has(permission) {
                fields.push(self.labels.text(&format!("extension-{}", permission.name())));
            }
        }
        fields.join(" · ")
    }
}

// Single-line labels clip the end of a key at narrow dialog widths.
fn review_line(text: String) -> FlexChild {
    FlexChild::fixed(Box::new(Label::new(text).wrapped()))
}

#[cfg(test)]
#[path = "manager_tests.rs"]
pub(super) mod tests;
