//! User-named machine-local layouts and their stable identities.

use super::{localization::Localizer, workspace_layout::AppUiWorkspaceLayout};
use mondrian_editor_state::state::WorkspacePreset;
use serde::{Deserialize, Serialize};

/// A named, machine-local workspace identity and its saved dock tree.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct NamedWorkspace {
    pub(super) id: uuid::Uuid,
    pub(super) name: String,
    pub(super) layout: AppUiWorkspaceLayout,
}

/// Machine-local collection of user-named layouts. Only the selected layout is mounted.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct NamedWorkspaceCatalog(Vec<NamedWorkspace>);

/// Rejected operation in the named workspace catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(super) enum WorkspaceEditError {
    #[error("workspace name is empty")]
    EmptyName,
    #[error("workspace name already exists")]
    DuplicateName,
    #[error("workspace no longer exists")]
    Missing,
    #[error("workspace layout is unavailable")]
    InvalidLayout,
}

impl NamedWorkspaceCatalog {
    /// Whether there are no named layouts to persist.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = &NamedWorkspace> {
        self.0.iter()
    }

    pub(super) fn get(&self, id: uuid::Uuid) -> Option<&NamedWorkspace> {
        self.0.iter().find(|workspace| workspace.id == id)
    }

    fn find_mut(&mut self, id: uuid::Uuid) -> Option<&mut NamedWorkspace> {
        self.0.iter_mut().find(|workspace| workspace.id == id)
    }

    fn validate_name(
        &self,
        name: &str,
        excluding: Option<uuid::Uuid>,
    ) -> Result<String, WorkspaceEditError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(WorkspaceEditError::EmptyName);
        }
        let folded = name.to_lowercase();
        if self.0.iter().any(|workspace| {
            Some(workspace.id) != excluding && workspace.name.to_lowercase() == folded
        }) {
            return Err(WorkspaceEditError::DuplicateName);
        }
        Ok(name.to_owned())
    }

    pub(super) fn create(
        &mut self,
        name: &str,
        layout: AppUiWorkspaceLayout,
    ) -> Result<uuid::Uuid, WorkspaceEditError> {
        let name = self.validate_name(name, None)?;
        let layout = layout
            .sanitized()
            .filter(AppUiWorkspaceLayout::is_split_root)
            .ok_or(WorkspaceEditError::InvalidLayout)?;
        let id = uuid::Uuid::new_v4();
        self.0.push(NamedWorkspace { id, name, layout });
        Ok(id)
    }

    pub(super) fn rename(&mut self, id: uuid::Uuid, name: &str) -> Result<(), WorkspaceEditError> {
        let name = self.validate_name(name, Some(id))?;
        self.find_mut(id).ok_or(WorkspaceEditError::Missing)?.name = name;
        Ok(())
    }

    pub(super) fn remove(&mut self, id: uuid::Uuid) -> bool {
        let initial = self.0.len();
        self.0.retain(|workspace| workspace.id != id);
        self.0.len() != initial
    }

    pub(super) fn update_layout(&mut self, id: uuid::Uuid, layout: AppUiWorkspaceLayout) -> bool {
        let Some(workspace) = self.find_mut(id) else {
            return false;
        };
        if workspace.layout == layout {
            return false;
        }
        workspace.layout = layout;
        true
    }

    pub(super) fn sanitized(self) -> Self {
        let mut result = Self::default();
        for workspace in self.0 {
            if workspace.id.is_nil() || result.get(workspace.id).is_some() {
                continue;
            }
            let Ok(name) = result.validate_name(&workspace.name, None) else {
                continue;
            };
            let Some(layout) =
                workspace.layout.sanitized().filter(AppUiWorkspaceLayout::is_split_root)
            else {
                continue;
            };
            result.0.push(NamedWorkspace { id: workspace.id, name, layout });
        }
        result
    }
}

/// Resolve the single saved layout for the active shell selection. Built-ins
/// use their own generated templates and have no persisted dock tree here.
pub(super) fn selected_workspace_layout<'a>(
    preset: WorkspacePreset,
    draft: Option<&'a AppUiWorkspaceLayout>,
    named: &'a NamedWorkspaceCatalog,
) -> Option<&'a AppUiWorkspaceLayout> {
    match preset {
        WorkspacePreset::Custom => draft,
        WorkspacePreset::Named(id) => named.get(id).map(|workspace| &workspace.layout),
        _ => None,
    }
}

/// A view label preserves the distinction between a localized preset and a user name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspaceLabel {
    Preset(WorkspacePreset),
    Named(String),
}

impl WorkspaceLabel {
    pub(super) fn localized(&self, localizer: &Localizer) -> String {
        match self {
            Self::Named(name) => name.clone(),
            Self::Preset(preset) => localizer.text(match preset {
                WorkspacePreset::Editing => "command-workspace-editing",
                WorkspacePreset::Color => "command-workspace-color",
                WorkspacePreset::Audio => "command-workspace-audio",
                WorkspacePreset::Compositing => "command-workspace-compositing",
                WorkspacePreset::Export => "command-workspace-export",
                WorkspacePreset::Custom | WorkspacePreset::Named(_) => "workspace-custom",
            }),
        }
    }
}

impl NamedWorkspaceCatalog {
    pub(super) fn label(&self, preset: WorkspacePreset) -> WorkspaceLabel {
        match preset {
            WorkspacePreset::Named(id) => self.get(id).map_or(
                WorkspaceLabel::Preset(WorkspacePreset::Custom),
                |workspace| WorkspaceLabel::Named(workspace.name.clone()),
            ),
            preset => WorkspaceLabel::Preset(preset),
        }
    }
}
