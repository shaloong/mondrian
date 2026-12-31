//! Viewer-only repair settings. No preferences, selection or transient
//! donor state enter an effect property, author transaction or render key.

use super::{AppState, PaintCapture, SequenceRevision, ViewerPaintTool, APP_SHELL_NAMESPACE};
use mondrian_core::{ClipId, EffectId, SequenceId};
use mondrian_editor_state::{Action, AuthoringSessionId};
use mondrian_effects::dead_pixel_fixer::RepairPatch;
use serde::{Deserialize, Serialize};

const ACTION: &str = "set_repair_editor_preference";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RepairTarget {
    pub(super) session: AuthoringSessionId,
    pub(super) sequence: SequenceId,
    pub(super) clip: ClipId,
    pub(crate) effect: EffectId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RepairSettings {
    pub(crate) show: bool,
    pub(crate) hide_during_edit: bool,
    pub(crate) aligned_clone: bool,
    pub(crate) keep_selection: bool,
    pub(crate) line_width: u8,
}

impl Default for RepairSettings {
    fn default() -> Self {
        Self {
            show: true,
            hide_during_edit: false,
            aligned_clone: false,
            keep_selection: false,
            line_width: 1,
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(crate) enum RepairSetting {
    Show(bool),
    HideDuringEdit(bool),
    AlignedClone(bool),
    KeepSelection(bool),
    LineWidth(u8),
}

impl RepairTarget {
    pub(crate) fn action(self, setting: RepairSetting) -> Action {
        Action::Custom {
            namespace: APP_SHELL_NAMESPACE.into(),
            name: ACTION.into(),
            payload: serde_json::json!((self, setting)),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct RepairSession {
    target: RepairTarget,
    pub(super) settings: RepairSettings,
    // A revision change may be an Undo followed by reusing a deleted ID.
    // Never recover a selection or donor from the ID alone.
    recent: Option<(SequenceRevision, RepairPatch)>,
}

impl RepairSession {
    pub(super) fn recent(
        self,
        revision: SequenceRevision,
        effect: &mondrian_core::effect_data::EffectNode,
    ) -> Option<RepairPatch> {
        let (at, patch) = self.recent?;
        if at == revision {
            return Some(patch);
        }
        // Changing tools also increments the revision. Keep the selection
        // only when the exact patch survived the intervening author edits.
        mondrian_effects::dead_pixel_fixer::RepairPatches::from_params(&effect.params)
            .ok()?
            .as_slice()
            .contains(&patch)
            .then_some(patch)
    }
}

impl PaintCapture {
    fn target(self) -> RepairTarget {
        RepairTarget {
            session: self.session,
            sequence: self.sequence,
            clip: self.clip,
            effect: self.effect,
        }
    }

    pub(crate) fn repair_settings(self) -> Option<RepairSettings> {
        match self.tool {
            ViewerPaintTool::Repair(tool) => Some(tool.settings),
            _ => None,
        }
    }

    pub(crate) fn selected_repair_id(self) -> Option<u32> {
        match self.tool {
            ViewerPaintTool::Repair(tool) => tool.selected,
            _ => None,
        }
    }

    pub(crate) fn clone_cursor_offset(self) -> Option<[f32; 2]> {
        match self.tool {
            ViewerPaintTool::Repair(tool)
                if tool.clone_fill && tool.action == super::PatchAction::Add =>
            {
                tool.aligned_offset
            }
            _ => None,
        }
    }
}

impl AppState {
    pub(super) fn repair_session(&self, target: RepairTarget) -> RepairSession {
        self.repair_editor.filter(|s| s.target == target).unwrap_or(RepairSession {
            target,
            settings: RepairSettings::default(),
            recent: None,
        })
    }

    pub(crate) fn selected_repair_editor(&self) -> Option<(RepairTarget, RepairSettings)> {
        let capture = self.selected_paint_capture()?;
        Some((capture.target(), capture.repair_settings()?))
    }

    pub(crate) fn try_set_repair_preference(&mut self, action: &Action) -> bool {
        let Action::Custom { namespace, name, payload } = action else {
            return false;
        };
        if namespace != APP_SHELL_NAMESPACE || name != ACTION {
            return false;
        }
        let Ok((target, setting)) =
            serde_json::from_value::<(RepairTarget, RepairSetting)>(payload.clone())
        else {
            return true;
        };
        if self.selected_repair_editor().is_none_or(|(selected, _)| selected != target) {
            return true;
        }
        let mut session = self.repair_session(target);
        match setting {
            RepairSetting::Show(value) => session.settings.show = value,
            RepairSetting::HideDuringEdit(value) => session.settings.hide_during_edit = value,
            RepairSetting::KeepSelection(value) => session.settings.keep_selection = value,
            RepairSetting::AlignedClone(value) => session.settings.aligned_clone = value,
            RepairSetting::LineWidth(width) if (1..=8).contains(&width) => {
                session.settings.line_width = width
            }
            RepairSetting::LineWidth(_) => return true,
        }
        self.repair_editor = Some(session);
        true
    }

    pub(super) fn finish_repair_edit(&mut self, capture: PaintCapture, patch: Option<RepairPatch>) {
        let mut session = self.repair_session(capture.target());
        session.recent = self
            .active_sequence()
            .filter(|sequence| sequence.id == capture.sequence)
            .and_then(|sequence| patch.map(|patch| (sequence.revision, patch)));
        self.repair_editor = Some(session);
    }
}
