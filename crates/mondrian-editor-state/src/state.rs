//! Stable UI vocabulary shared by the application shell and widget crates.
//!
//! This Module deliberately contains no authored Project, transport, selection,
//! or Undo state. Canonical project authoring belongs to `AuthoringSession`;
//! UI adapters consume purpose-built immutable view models.

use serde::{Deserialize, Serialize};

/// Stable panel identity used by docking, focus, shortcuts, and persisted UI layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PanelKind {
    Viewer,
    Scopes,
    Timeline,
    Assets,
    Inspector,
    Mixer,
    Effects,
    NodeGraph,
    /// Stable contribution identity, independent of installation and tab order.
    Extension(uuid::Uuid),
    Export,
}

impl PanelKind {
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Viewer => "预览",
            Self::Scopes => "示波器",
            Self::Timeline => "时间线",
            Self::Assets => "素材",
            Self::Inspector => "检查器",
            Self::Mixer => "音频混音器",
            Self::Effects => "效果",
            Self::NodeGraph => "节点图",
            Self::Export => "导出",
            Self::Extension(_) => "扩展",
        }
    }

    pub fn icon_name(self) -> &'static str {
        match self {
            Self::Viewer => "viewer",
            Self::Scopes => "scopes",
            Self::Timeline => "timeline",
            Self::Assets => "assets",
            Self::Inspector => "inspector",
            Self::Mixer => "mixer",
            Self::Effects => "effects",
            Self::NodeGraph => "node_graph",
            Self::Export => "export",
            Self::Extension(_) => "extension",
        }
    }

    /// Built-in panels. Dynamic contributions are enumerated by the workbench.
    pub const ALL: [Self; 9] = [
        Self::Viewer,
        Self::Scopes,
        Self::Timeline,
        Self::Assets,
        Self::Inspector,
        Self::Mixer,
        Self::Effects,
        Self::NodeGraph,
        Self::Export,
    ];
}

/// Stable workspace-layout preset identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum WorkspacePreset {
    #[default]
    Editing,
    Color,
    Audio,
    Compositing,
    Export,
    /// Automatically captured, unnamed rearrangement of the current workbench.
    Custom,
    /// User-named layout, resolved by the app shell.
    Named(uuid::Uuid),
}

impl WorkspacePreset {
    pub const ALL: [Self; 6] = [
        Self::Editing,
        Self::Color,
        Self::Audio,
        Self::Compositing,
        Self::Export,
        Self::Custom,
    ];

    /// Whether the selection uses a persisted layout rather than a generated preset.
    pub const fn is_custom_layout(self) -> bool {
        matches!(self, Self::Custom | Self::Named(_))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn panel_kind_contract_is_unique_and_serializable() {
        let mut identities = HashSet::new();
        let mut labels = HashSet::new();
        for kind in PanelKind::ALL {
            assert!(identities.insert(kind));
            assert!(labels.insert(kind.display_name()));
            assert!(!kind.icon_name().is_empty());
            let encoded = serde_json::to_string(&kind).expect("serialize panel kind");
            assert_eq!(
                serde_json::from_str::<PanelKind>(&encoded).expect("deserialize panel kind"),
                kind
            );
        }
    }

    #[test]
    fn workspace_preset_contract_is_unique_and_serializable() {
        assert_eq!(WorkspacePreset::default(), WorkspacePreset::Editing);
        let named = WorkspacePreset::Named(uuid::Uuid::new_v4());
        for preset in WorkspacePreset::ALL.into_iter().chain([named]) {
            let encoded = serde_json::to_string(&preset).expect("serialize workspace preset");
            assert_eq!(
                serde_json::from_str::<WorkspacePreset>(&encoded)
                    .expect("deserialize workspace preset"),
                preset
            );
        }
    }
}
