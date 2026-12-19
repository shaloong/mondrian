//! Compile bounded local workflows once. Menu projection and invocation both
//! consult current host availability, without executing actions on inspection.
use super::{
    manifest::{Command, Package, Step, When},
    Snapshot,
};
use crate::{
    app::AppState,
    app_ui::action_availability::{app_state_action_enabled, has_timeline_selection},
};
use anyhow::{ensure, Context, Result};
use mondrian_editor_state::Action;
use std::collections::BTreeMap;

pub(super) type Plans = BTreeMap<String, Plan>;

pub(super) enum Operation {
    Builtin(super::AppUiCommandDescriptor),
    Seek(i32),
}

#[derive(Default)]
pub(super) struct Plan {
    pub operations: Vec<Operation>,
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
            let last = i + 1 == plan.operations.len();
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
                "timeline.split_at_playhead"
                | "timeline.mark_in"
                | "timeline.mark_out"
                | "edit.duplicate"
                | "edit.delete_selection"
                | "edit.ripple_delete_selection" => {
                    ensure!(allow_edit, "{id} requires explicit --allow-edit")
                }
                _ => anyhow::bail!("unavailable extension command {id}"),
            }
        }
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
            match step {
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

pub(super) fn steps<'a>(
    snapshot: &'a Snapshot,
    key: &str,
    state: &'a AppState,
) -> Option<impl Iterator<Item = Option<Action>> + 'a> {
    let plan = snapshot.plans.get(key)?;
    if (plan.sequence && state.active_sequence_id().is_none())
        || (plan.selection && !has_timeline_selection(state))
    {
        return None;
    }
    Some(plan.operations.iter().map(move |step| {
        let action = match step {
            Operation::Builtin(descriptor) => descriptor.action(),
            Operation::Seek(offset_frames) => {
                let seq = state.active_sequence()?;
                let target = state.current_frame().checked_add(i64::from(*offset_frames))?.max(0);
                Action::Seek(mondrian_core::FramePosition::new(target, seq.time_base()))
            }
        };
        app_state_action_enabled(&action, state).then_some(action)
    }))
}

pub(super) fn available(snapshot: &Snapshot, key: &str, state: &AppState) -> bool {
    steps(snapshot, key, state).is_some_and(|mut actions| actions.all(|a| a.is_some()))
}
