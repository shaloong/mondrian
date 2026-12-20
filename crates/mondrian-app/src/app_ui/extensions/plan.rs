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
        matches!(
            s,
            Step::Set { .. } | Step::Adjust { .. } | Step::Wasm { .. }
        ) || matches!(s,Step::Builtin(id) if edits_project(id))
    })
}

pub(super) type Plans = BTreeMap<String, Plan>;

use super::broker::{EditTarget, Write};
pub(super) enum Operation {
    Builtin(super::AppUiCommandDescriptor),
    Seek(i32),
}

#[derive(Default)]
pub(super) struct Plan {
    pub operations: Vec<Operation>,
    pub(super) writes: Vec<Write>,
    module: Option<std::sync::Arc<[u8]>>,
    multiple: bool,
    preview: bool,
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
        let mut plan = Self { multiple: command.multiple, ..Default::default() };
        let mut budget = 8;
        plan.expand(package, command, &mut budget, builtins)?;
        ensure!(
            !plan.multiple || !plan.writes.is_empty(),
            "multiple requires a clip write"
        );
        ensure!(
            !plan.preview || !plan.writes.is_empty(),
            "preview requires a clip write"
        );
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
        self.preview |= command.preview;
        self.sequence |= matches!(command.when, When::Sequence);
        self.selection |= matches!(command.when, When::Selection);
        for step in &command.steps {
            ensure!(
                *budget > 0,
                "cyclic command or more than eight steps including calls"
            );
            *budget -= 1;
            ensure!(
                self.writes.is_empty()
                    || matches!(
                        step,
                        Step::Set { .. } | Step::Adjust { .. } | Step::Call { .. }
                    ),
                "settings must form one terminal batch"
            );
            match step {
                Step::Wasm { wasm } => {
                    ensure!(
                        self.writes.is_empty() && !wasm.fields.is_empty(),
                        "a Wasm transform must own the entire write batch"
                    );
                    ensure!(
                        wasm.module.len() <= mondrian_extension_runtime::MAX_MODULE
                            && wasm.module.starts_with(b"\0asm\x01\0\0\0"),
                        "expected a bounded binary Wasm module"
                    );
                    for &field in &wasm.fields {
                        ensure!(
                            !self.writes.iter().any(|w| w.field() == field),
                            "duplicate Wasm component"
                        );
                        self.writes.push(Write::Compute(field));
                    }
                    self.module = Some(wasm.module.as_slice().into());
                }
                Step::Set { set } | Step::Adjust { adjust: set } => {
                    ensure!(
                        self.module.is_none(),
                        "a Wasm transform must own the entire write batch"
                    );
                    let write = match step {
                        Step::Set { .. } => Write::Set(*set),
                        _ => Write::Adjust(*set),
                    };
                    ensure!(
                        write.valid() && !self.writes.iter().any(|s| s.field() == write.field()),
                        "invalid or repeated clip setting"
                    );
                    self.writes.push(write);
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

pub(super) fn target(snapshot: &Snapshot, key: &str, state: &AppState) -> Option<EditTarget> {
    snapshot.plans.get(key)?.target(state)
}

impl Plan {
    fn target(&self, state: &AppState) -> Option<EditTarget> {
        if self.writes.is_empty() {
            return None;
        }
        let max = if self.multiple {
            crate::app::product_action::MAX_ATOMIC_PARAMETER_WRITES / self.writes.len()
        } else {
            1
        };
        EditTarget::capture_up_to(state, max)
    }

    fn applicable(&self, state: &AppState) -> bool {
        (!self.sequence || state.active_sequence_id().is_some())
            && (!self.selection || has_timeline_selection(state))
            && (self.writes.is_empty() || self.target(state).is_some())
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
    pub(super) fn resolve(
        &self,
        state: &AppState,
        call: &super::Invocation,
        dialog: Option<uuid::Uuid>,
        locale: super::AppUiLocale,
    ) -> Result<super::Request> {
        ensure!(self.applicable(state), "command no longer available");
        let mut actions = self
            .actions(state)
            .collect::<Option<Vec<_>>>()
            .context("command no longer available")?;
        if !self.writes.is_empty() {
            let request = super::broker::Request::begin(call, state, dialog)?;
            if let Some(code) = &self.module {
                return Ok(super::Request::Compute(Box::new(
                    super::compute::Task::new(request, code.clone(), actions, dialog),
                )));
            }
            let proposal = request.evaluate()?;
            if self.preview {
                return Ok(super::Request::Preview(Box::new(super::Preview::prepare(
                    request, proposal, actions, state, dialog, locale,
                )?)));
            }
            actions.push(request.finish(state, dialog, proposal)?);
        }
        Ok(super::Request::Run(actions))
    }
}

pub(super) fn available(snapshot: &Snapshot, key: &str, state: &AppState) -> bool {
    snapshot
        .plans
        .get(key)
        .is_some_and(|plan| plan.applicable(state) && plan.actions(state).all(|a| a.is_some()))
}
