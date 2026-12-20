//! Modal-local review. Only the host can stage packages or approve a change.
//! The filesystem and the native picker are touched only on explicit requests.
use super::{
    activate,
    manifest::Installed,
    plan, read_inventory,
    storage::{self, Change},
    Action, AppUiLocale, LanguageUpdate, Localizer, Snapshot, Uuid, NAMESPACE,
};
use crate::app::ui_actions::app_shell_close_modal_action;
use anyhow::{ensure, Context, Result};
use mondrian_platform::{FileDialogOutcome, FileFilter, PlatformService};
use mondrian_ui_widgets::{Button, FlexChild, FlexContainer, Label, TextInput};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    rc::Rc,
};

#[derive(Serialize, Deserialize)]
enum Intent {
    Search(String),
    Pick,
    Enable(String, bool),
    Remove(String),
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
    next: Snapshot,
    removing: bool,
}

/// One native extension manager dialog, including its pending consent.
pub struct Manager {
    pub(in crate::app_ui) view: super::review::ReviewSurface,
    labels: Localizer,
    token: Uuid,
    path: PathBuf,
    inventory: Rc<Snapshot>,
    pending: Option<Review>,
    recovery: Option<storage::Recovery>,
    query: String,
    diagnostic: String,
    restart: bool,
}

impl Manager {
    pub(in crate::app_ui) fn is_open_request(action: &Action) -> bool {
        matches!(action,Action::Custom{namespace,name,payload} if namespace==NAMESPACE && name=="manager" && payload.is_null())
    }
    pub(in crate::app_ui) fn open(locale: AppUiLocale) -> Result<Self> {
        Self::from_path(storage::path()?, locale)
    }
    fn from_path(path: PathBuf, locale: AppUiLocale) -> Result<Self> {
        let (inventory, recovery) = read_inventory(&path)?;
        let restart = activate(inventory.clone()) == LanguageUpdate::RestartRequired;
        let mut manager = Self {
            view: super::review::ReviewSurface::new(),
            labels: super::review::labels(locale)?,
            token: Uuid::new_v4(),
            path,
            inventory,
            pending: None,
            recovery,
            query: String::new(),
            diagnostic: String::new(),
            restart,
        };
        manager.rebuild();
        Ok(manager)
    }
    fn review(&mut self, change: Change) -> Result<()> {
        let id = change.id().to_owned();
        let removing = matches!(change, Change::Remove(_));
        let next = storage::prepare(&self.inventory.inventory, change)?;
        self.pending = Some(Review { id, next, removing });
        Ok(())
    }
    fn pick(&mut self, path: &Path) -> Result<()> {
        let package = storage::package(path)?;
        self.review(Change::Install(Box::new(Installed {
            allow_edit: plan::requires_edit(&package),
            allow_selection: package.requires_selection(),
            allow_compute: package.requires_compute(),
            allow_language: package.requires_language(),
            package,
            enabled: true,
        })))
    }
    fn apply(&mut self, intent: Intent, platform: &dyn PlatformService) -> Result<()> {
        ensure!(
            self.pending.is_none() || matches!(intent, Intent::Confirm | Intent::Cancel),
            "review in progress"
        );
        ensure!(
            self.recovery.is_none() || matches!(intent, Intent::Recover | Intent::Refresh),
            "inventory needs recovery"
        );
        match intent {
            Intent::Search(query) => self.query = query.trim().to_lowercase(),
            Intent::Pick => {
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
            Intent::Enable(id, enabled) => self.review(Change::Enable(id, enabled))?,
            Intent::Remove(id) => self.review(Change::Remove(id))?,
            Intent::Cancel => self.pending = None,
            Intent::Refresh => {
                (self.inventory, self.recovery) = read_inventory(&self.path)?;
                self.restart = activate(self.inventory.clone()) == LanguageUpdate::RestartRequired;
            }
            Intent::Recover => {
                self.recovery.as_ref().context("no damaged inventory")?.reset(&self.path)?;
                // Inspection already activated the empty inventory.
                self.recovery = None;
            }
            Intent::Confirm => {
                let review = self.pending.take().context("no pending change")?;
                storage::publish(&self.path, &self.inventory.inventory, &review.next)?;
                self.inventory = Rc::new(review.next);
                self.restart = activate(self.inventory.clone()) == LanguageUpdate::RestartRequired;
            }
        }
        Ok(())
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
        let mut header = vec![label(text("extension-manager"))];
        if self.restart {
            header.push(label(text("extension-restart")));
        }
        if !self.diagnostic.is_empty() {
            header.push(label(self.diagnostic.clone()));
        }
        let mut items = Vec::new();
        let footer;
        if let Some(recovery) = &self.recovery {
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
        } else if let Some(review) = &self.pending {
            let id = &review.id;
            items.push(label(id.clone()));
            if review.removing {
                items.push(label(text("extension-remove-confirm")));
            } else if let Some(item) =
                review.next.inventory.packages.iter().find(|i| i.package.id == *id)
            {
                items.push(label(self.details(item)));
                items.push(label(text("extension-trust")));
                if item.allow_compute {
                    items.push(label(text("extension-grant-compute")));
                }
                if item.allow_selection {
                    items.push(label(text("extension-grant-selection")));
                }
                if item.allow_edit {
                    items.push(label(text("extension-grant-edit")));
                }
                if item.allow_language {
                    items.push(label(text("extension-grant-language")));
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
                items.push(row(vec![
                    FlexChild::flex(Box::new(Label::new(self.details(item)).muted()), 1.0),
                    button(
                        if item.enabled {
                            "extension-disable"
                        } else {
                            "extension-enable"
                        },
                        Intent::Enable(p.id.clone(), !item.enabled),
                    ),
                    button("extension-remove", Intent::Remove(p.id.clone())),
                ]));
            }
            if items.is_empty() {
                items.push(label(text("extension-empty")));
            }
            footer = FlexChild::fixed(Box::new(
                Button::new(text("extension-done")).on_click(app_shell_close_modal_action()),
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
        if item.allow_compute {
            fields.push(self.labels.text("extension-compute"));
        }
        if item.allow_selection {
            fields.push(self.labels.text("extension-selection"));
        }
        if item.allow_edit {
            fields.push(self.labels.text("extension-edit"));
        }
        if item.allow_language {
            fields.push(self.labels.text("extension-language"));
        }
        fields.join(" · ")
    }
}

#[cfg(test)]
#[path = "manager_tests.rs"]
mod tests;
