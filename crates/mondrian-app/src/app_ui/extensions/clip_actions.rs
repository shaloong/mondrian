//! One user-selected Inspector contribution. Built-in commands go through
//! the same plan compiler, target binding and edit broker as installed ones.
use super::{
    dock,
    manifest::{Installed, Package},
    AppState, AppUiLocale, Snapshot,
};
use anyhow::{ensure, Result};

pub(super) const DEFAULT: &str = "mondrian.clip-actions";

pub(super) fn bundled() -> Result<Installed> {
    let package: Package = serde_json::from_str(include_str!("clip_actions.json"))?;
    ensure!(
        package.id == DEFAULT
            && !package.clip_actions.is_empty()
            && package.permissions().all(|p| matches!(
                p,
                super::manifest::Permission::Edit | super::manifest::Permission::Selection
            )),
        "invalid bundled clip actions"
    );
    Ok(Installed::proposed(
        super::artifact::Artifact::local(package),
        true,
    ))
}

impl Snapshot {
    pub(super) fn offers_clip_actions(&self, package: &Package) -> bool {
        package
            .clip_actions
            .iter()
            .any(|id| self.command_configured(&format!("{}#{id}", package.id)))
    }

    pub(super) fn active_package(&self, id: &str) -> Option<&Installed> {
        if id == DEFAULT {
            return Some(&self.bundled);
        }
        self.inventory.find(id).filter(|i| i.enabled)
    }
}

#[derive(Clone, Debug)]
pub(in crate::app_ui) struct ClipActions {
    pub owner: String,
    pub buttons: Vec<dock::Row>,
}

impl ClipActions {
    pub(in crate::app_ui) fn project(state: &AppState, locale: AppUiLocale) -> Option<Self> {
        let snapshot = super::current()?;
        let id = snapshot
            .inventory
            .clip_actions
            .as_deref()
            .filter(|id| {
                snapshot
                    .active_package(id)
                    .is_some_and(|i| snapshot.offers_clip_actions(&i.package))
            })
            .unwrap_or(DEFAULT);
        let p = &snapshot.active_package(id)?.package;
        let buttons = p
            .clip_actions
            .iter()
            .map(|id| dock::button(&snapshot, p, id, state, locale, None))
            .collect();
        Some(Self { owner: p.id.clone(), buttons })
    }
}
