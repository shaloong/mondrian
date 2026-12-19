//! Compile bounded local workflows once. Menu projection and invocation both
//! consult current host availability, without executing actions on inspection.
use super::{
    manifest::{Command, Package, Step, When},
    Snapshot,
};
use crate::app::{
    product_action::{ClipWriteParameterValuesPayload, ParameterValueWrite},
    ui_actions::clip_write_parameter_values_action,
};
use crate::{
    app::AppState,
    app_ui::action_availability::{app_state_action_enabled, has_timeline_selection},
};
use anyhow::{ensure, Context, Result};
use mondrian_core::automation::PropertyValue;
use mondrian_editor_state::Action;
use mondrian_timeline::clip::Transform2D;
use std::collections::BTreeMap;

fn edits_project(id: &str) -> bool {
    matches!(
        id,
        "timeline.split_at_playhead"
            | "timeline.mark_in"
            | "timeline.mark_out"
            | "edit.duplicate"
            | "edit.delete_selection"
            | "edit.ripple_delete_selection"
    )
}
pub(super) fn requires_edit(package: &Package) -> bool {
    package.commands.iter().flat_map(|c| &c.steps).any(|s| {
        matches!(s, Step::Set { .. }) || matches!(s,Step::Builtin(id) if edits_project(id))
    })
}

pub(super) type Plans = BTreeMap<String, Plan>;

#[derive(Clone, Copy, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Setting {
    Position([f32; 2]),
    Scale([f32; 2]),
    RotationDegrees(f32),
    Opacity(f32),
    Anchor([f32; 2]),
}

impl Setting {
    fn property(self) -> (&'static str, PropertyValue) {
        match self {
            Self::Position(v) => (Transform2D::POSITION_PATH, PropertyValue::Vec2(v.into())),
            Self::Scale(v) => (Transform2D::SCALE_PATH, PropertyValue::Vec2(v.into())),
            Self::Anchor(v) => (
                Transform2D::ANCHOR_POINT_PATH,
                PropertyValue::Vec2(v.into()),
            ),
            Self::RotationDegrees(v) => (Transform2D::ROTATION_PATH, PropertyValue::Float(v)),
            Self::Opacity(v) => (Transform2D::OPACITY_PATH, PropertyValue::Float(v)),
        }
    }

    fn valid(self) -> bool {
        match self {
            Self::Opacity(v) => (0.0..=1.0).contains(&v),
            Self::RotationDegrees(v) => v.is_finite(),
            Self::Position(v) | Self::Scale(v) | Self::Anchor(v) => v.iter().all(|n| n.is_finite()),
        }
    }
}

pub(super) enum Operation {
    Builtin(super::AppUiCommandDescriptor),
    Seek(i32),
}

#[derive(Default)]
pub(super) struct Plan {
    pub operations: Vec<Operation>,
    writes: Vec<Setting>,
    pub sequence: bool,
    pub selection: bool,
}

impl Plan {
    // Expand local calls once. Count references as well as leaves so even cyclic
    // or branching input fails in bounded work, before publishing any commands.
    pub(super) fn compile(
        package: &Package,
        command: &Command,
        allow_edit: bool,
        builtins: &super::Builtins,
    ) -> Result<Self> {
        let mut plan = Self::default();
        let mut budget = 8;
        plan.expand(package, command, &mut budget, builtins)?;
        // Check the flattened order. A call cannot smuggle an authoring operation
        // into a prefix, bypass consent or weaken its own availability condition.
        for (i, operation) in plan.operations.iter().enumerate() {
            let last = i + 1 == plan.operations.len() && plan.writes.is_empty();
            let Operation::Builtin(descriptor) = operation else {
                ensure!(last, "frame offset must be final");
                continue;
            };
            if matches!(
                descriptor.action(),
                Action::FocusPanel(_) | Action::SwitchWorkspace(_)
            ) {
                continue;
            }
            ensure!(
                last,
                "only workspace and focus commands can precede the last step"
            );
            let id = descriptor.id;
            match id {
                "transport.shuttle_stop"
                | "transport.shuttle_reverse"
                | "transport.shuttle_forward"
                | "transport.go_to_start"
                | "transport.go_to_end"
                | "transport.step_back"
                | "transport.step_forward"
                | "edit.select_all"
                | "edit.deselect_all" => {}
                id if edits_project(id) => {
                    ensure!(allow_edit, "{id} requires explicit --allow-edit")
                }
                _ => anyhow::bail!("unavailable extension command {id}"),
            }
        }
        ensure!(
            allow_edit || plan.writes.is_empty(),
            "clip settings require --allow-edit"
        );
        Ok(plan)
    }

    fn expand(
        &mut self,
        package: &Package,
        command: &Command,
        budget: &mut usize,
        builtins: &super::Builtins,
    ) -> Result<()> {
        ensure!(!command.steps.is_empty(), "empty command");
        self.sequence |= matches!(command.when, When::Sequence);
        self.selection |= matches!(command.when, When::Selection);
        for step in &command.steps {
            ensure!(
                *budget > 0,
                "cyclic command or more than eight steps including calls"
            );
            *budget -= 1;
            ensure!(
                self.writes.is_empty() || matches!(step, Step::Set { .. } | Step::Call { .. }),
                "settings must form one terminal batch"
            );
            match step {
                Step::Set { set } => {
                    ensure!(
                        set.valid()
                            && !self.writes.iter().any(|s| s.property().0 == set.property().0),
                        "invalid or repeated clip setting"
                    );
                    self.writes.push(*set);
                }
                Step::Call { command } => {
                    let target = package
                        .commands
                        .iter()
                        .find(|c| c.id == *command)
                        .context("unknown local command")?;
                    self.expand(package, target, budget, builtins)?;
                }
                Step::Builtin(id) => {
                    let descriptor = builtins.get(id.as_str()).context("unknown command")?;
                    self.operations.push(Operation::Builtin(descriptor.clone()));
                }
                Step::Seek { offset_frames } => {
                    ensure!(*offset_frames != 0, "zero frame offset");
                    self.operations.push(Operation::Seek(*offset_frames));
                }
            }
        }
        Ok(())
    }
}

// Never resolve a queued setting against a different clip or a new playhead.
// Read addresses from the current clip, never from the untrusted manifest.
#[derive(serde::Serialize, serde::Deserialize, PartialEq, Eq, Debug)]
#[serde(deny_unknown_fields)]
pub(super) struct EditTarget {
    clip: mondrian_core::types::ClipId,
    time: mondrian_core::TimelineTime,
}

impl EditTarget {
    fn capture(state: &AppState) -> Option<Self> {
        let [selection] = state.selection.selected_clips.as_slice() else {
            return None;
        };
        if !selection.is_video_track
            || state.selection.selected_video_transition.is_some()
            || !state.selection.selected_track_ids.is_empty()
        {
            return None;
        }
        let seq = state.active_sequence()?;
        let track = seq.video_tracks.iter().find(|track| track.id == selection.track_id)?;
        if track.is_locked || !track.clips.iter().any(|clip| clip.id == selection.clip_id) {
            return None;
        }
        Some(Self {
            clip: selection.clip_id,
            time: state.current_timeline_time().ok()?.unwrap_or(seq.playhead),
        })
    }
}

pub(super) fn target(snapshot: &Snapshot, key: &str, state: &AppState) -> Option<EditTarget> {
    if snapshot.plans.get(key)?.writes.is_empty() {
        return None;
    }
    EditTarget::capture(state)
}

impl Plan {
    fn applicable(&self, state: &AppState) -> bool {
        (!self.sequence || state.active_sequence_id().is_some())
            && (!self.selection || has_timeline_selection(state))
            && (self.writes.is_empty() || EditTarget::capture(state).is_some())
    }
    fn actions<'a>(&'a self, state: &'a AppState) -> impl Iterator<Item = Option<Action>> + 'a {
        self.operations.iter().map(move |step| {
            let action = match step {
                Operation::Builtin(descriptor) => descriptor.action(),
                Operation::Seek(offset_frames) => {
                    let seq = state.active_sequence()?;
                    let target =
                        state.current_frame().checked_add(i64::from(*offset_frames))?.max(0);
                    Action::Seek(mondrian_core::FramePosition::new(target, seq.time_base()))
                }
            };
            app_state_action_enabled(&action, state).then_some(action)
        })
    }
    pub(super) fn resolve(&self, state: &AppState) -> Option<Vec<Action>> {
        if !self.applicable(state) {
            return None;
        }
        let mut actions = self.actions(state).collect::<Option<Vec<_>>>()?;
        if !self.writes.is_empty() {
            let clip_id = EditTarget::capture(state)?.clip;
            let bag = state.active_sequence()?.find_clip(clip_id)?.intrinsic_parameter_bag();
            let writes = self
                .writes
                .iter()
                .map(|setting| {
                    let (path, value) = setting.property();
                    Some(ParameterValueWrite::Value {
                        parameter: bag.address_for_path(path)?,
                        value,
                    })
                })
                .collect::<Option<Vec<_>>>()?;
            let action = clip_write_parameter_values_action(ClipWriteParameterValuesPayload {
                clip_id,
                writes,
            });
            if !app_state_action_enabled(&action, state) {
                return None;
            }
            actions.push(action);
        }
        Some(actions)
    }
}
pub(super) fn available(snapshot: &Snapshot, key: &str, state: &AppState) -> bool {
    snapshot
        .plans
        .get(key)
        .is_some_and(|plan| plan.applicable(state) && plan.actions(state).all(|a| a.is_some()))
}
