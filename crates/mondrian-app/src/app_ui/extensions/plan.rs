//! Compile bounded local workflows once. Menu projection and invocation both
//! consult current host availability, without executing actions on inspection.
use super::{
    manifest::{Command, Input, Package, Step, When},
    Snapshot,
};
use crate::{
    app::AppState,
    app_ui::action_availability::{app_state_action_enabled, has_timeline_selection},
};
use anyhow::{ensure, Context, Result};
use mondrian_editor_state::Action;

use crate::app_ui::commands::{extension_policy, ExtensionPolicy};
impl Step {
    // Shared by manifest review and command expansion. Calls inherit the
    // permissions of every leaf, including operations without broker writes.
    pub(super) fn permissions(&self) -> &'static [super::manifest::Permission] {
        use super::manifest::Permission as P;
        match self {
            Self::Builtin(id) if extension_policy(id) == Some(ExtensionPolicy::Edit) => &[P::Edit],
            Self::Action { .. } | Self::Set { .. } | Self::Range { .. } | Self::Title { .. } => {
                &[P::Edit]
            }
            Self::Adjust { .. } => &[P::Selection, P::Edit],
            Self::Copy { .. } => &[P::Selection, P::Copy],
            Self::Save { .. } | Self::ShotList { .. } => &[P::Selection, P::Save],
            Self::Import { .. } => &[P::Metadata, P::Edit],
            Self::Fetch { .. } => &[P::Network, P::Edit],
            Self::Paste { .. } => &[P::Paste, P::Edit],
            Self::JavaScript { javascript } => compute_permissions(&javascript.input, false),
            Self::Runtime { runtime } => compute_permissions(&runtime.input, false),
            Self::Native { native } => compute_permissions(&native.input, true),
            Self::Wasm { wasm } => compute_permissions(&wasm.input, false),
            Self::Builtin(_) | Self::Seek { .. } | Self::Call { .. } => &[],
        }
    }

    pub(super) fn network_endpoint(&self) -> Option<&super::network::Endpoint> {
        match self {
            Self::Fetch { fetch } => Some(&fetch.endpoint),
            Self::Wasm { wasm } => wasm.input.network_endpoint(),
            Self::JavaScript { javascript } => javascript.input.network_endpoint(),
            Self::Runtime { runtime } => runtime.input.network_endpoint(),
            Self::Native { native } => native.input.network_endpoint(),
            _ => None,
        }
    }
}

fn compute_permissions(input: &Input, native: bool) -> &'static [super::manifest::Permission] {
    use super::manifest::Permission as P;
    match (input, native) {
        (Input::Selection, false) => &[P::Compute, P::Selection, P::Edit],
        (Input::Metadata, false) => &[P::Compute, P::Metadata, P::Edit],
        (Input::Network(_), false) => &[P::Compute, P::Network, P::Edit],
        (Input::Selection, true) => &[P::Compute, P::Selection, P::Edit, P::ExecuteNative],
        (Input::Metadata, true) => &[P::Compute, P::Metadata, P::Edit, P::ExecuteNative],
        (Input::Network(_), true) => &[P::Compute, P::Network, P::Edit, P::ExecuteNative],
    }
}

use super::broker::{Access, ClipTarget, Field, Write};
/// Parameterized public actions are an explicit closed subset of product
/// operations. No generic Custom action, project path or unvalidated ID can
/// cross this interface.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum PublicAction {
    CreateSolidColorAsset {},
    CreateAdjustmentLayerAsset {},
    CreateAssetFolder {},
    SetViewerPreviewResolution {
        scale: f32,
    },
    SetExportPreset {
        preset: mondrian_export::BuiltinExportPreset,
    },
}

impl PublicAction {
    fn validate(&self) -> Result<()> {
        if let Self::SetViewerPreviewResolution { scale } = self {
            ensure!(
                *scale == crate::app::preview_quality::normalize_preview_resolution_scale(*scale),
                "invalid preview resolution scale"
            );
        }
        Ok(())
    }

    fn action(&self) -> Action {
        use crate::app::{
            product_action::{
                AssetCreateFolderPayload, ExportDraftEdit, ViewerSetPreviewResolutionScalePayload,
            },
            ui_actions::{
                asset_create_adjustment_layer_action, asset_create_folder_action,
                asset_create_solid_color_action, export_edit_draft_action,
                viewer_set_preview_resolution_scale_action,
            },
        };
        match self {
            Self::CreateSolidColorAsset {} => asset_create_solid_color_action(None),
            Self::CreateAdjustmentLayerAsset {} => asset_create_adjustment_layer_action(None),
            Self::CreateAssetFolder {} => {
                asset_create_folder_action(AssetCreateFolderPayload { parent_folder_id: None })
            }
            Self::SetViewerPreviewResolution { scale } => {
                viewer_set_preview_resolution_scale_action(ViewerSetPreviewResolutionScalePayload {
                    scale: *scale,
                })
            }
            Self::SetExportPreset { preset } => {
                export_edit_draft_action(ExportDraftEdit::BuiltinPreset(*preset))
            }
        }
    }
}

pub(super) enum Operation {
    Builtin(super::AppUiCommandDescriptor),
    Public(PublicAction),
    Seek(i32),
}

pub(super) enum Output {
    Clipboard(Vec<Field>),
    File(Vec<Field>),
    ShotList(Vec<super::query::Readout>),
}

fn check_reads(reads: &[super::query::Query]) -> Result<()> {
    ensure!(
        !reads.is_empty() && reads.iter().enumerate().all(|(i, field)| !reads[..i].contains(field)),
        "batch input fields must be nonempty and unique"
    );
    Ok(())
}

fn output_fields<T: PartialEq + Clone>(fields: &[T]) -> Result<Vec<T>> {
    ensure!(
        !fields.is_empty() && fields.iter().enumerate().all(|(i, f)| !fields[..i].contains(f)),
        "expected distinct shot output fields"
    );
    Ok(fields.to_vec())
}

#[derive(Clone)]
pub(super) enum Program {
    Wasm(std::sync::Arc<[u8]>),
    JavaScript(std::sync::Arc<str>),
    External(RuntimeCommand),
}

#[derive(Clone)]
pub(super) enum RuntimeCommand {
    Provider(std::sync::Arc<super::manifest::RuntimeTransform>),
    Native(std::sync::Arc<super::manifest::NativeTransform>),
}

impl RuntimeCommand {
    pub(super) fn program(&self) -> mondrian_extension_runtime::provider_compute::Program<'_> {
        use mondrian_extension_runtime::provider_compute::Program;
        match self {
            Self::Provider(runtime) => Program::Script(&runtime.source),
            Self::Native(native) => Program::NativeEntry(&native.entry),
        }
    }
}

#[derive(Default)]
pub(super) struct Plan {
    pub permissions: std::collections::BTreeSet<super::manifest::Permission>,
    pub operations: Vec<Operation>,
    pub(super) writes: Vec<Write>,
    pub(super) output: Option<Output>,
    pub(super) program: Option<Program>,
    pub(super) abi: super::manifest::Abi,
    pub(super) input: Input,
    pub(super) title: bool,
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
        builtins: &super::Builtins,
    ) -> Result<Self> {
        let mut plan = Self { multiple: command.multiple, ..Default::default() };
        let mut budget = 8;
        plan.expand(package, command, &mut budget, builtins)?;
        if plan.title || plan.writes.iter().any(|w| matches!(w, Write::Range(_))) {
            ensure!(
                command.preview && command.is_panel_form(),
                "panel inputs require a standalone reviewed form"
            );
        }
        ensure!(
            plan.output.is_none() || (plan.operations.is_empty() && plan.writes.is_empty()),
            "shot output must be the sole operation"
        );
        ensure!(
            !plan.multiple || plan.title || !plan.writes.is_empty() || plan.output.is_some(),
            "multiple requires a clip operation"
        );
        ensure!(
            !plan.preview || plan.title || !plan.writes.is_empty(),
            "preview requires a clip write"
        );
        ensure!(
            !plan.pastes() || plan.operations.is_empty(),
            "paste_settings must be the sole operation"
        );
        // Check the flattened order. A call cannot smuggle an authoring operation
        // into a prefix, bypass consent or weaken its own availability condition.
        for (i, operation) in plan.operations.iter().enumerate() {
            let last = i + 1 == plan.operations.len() && plan.writes.is_empty();
            let Operation::Builtin(descriptor) = operation else {
                ensure!(last, "public action or frame offset must be final");
                continue;
            };
            match extension_policy(descriptor.id) {
                Some(ExtensionPolicy::Prefix) => {}
                Some(ExtensionPolicy::Session | ExtensionPolicy::Edit) => ensure!(
                    last,
                    "only workspace and focus commands can precede the last step"
                ),
                None => anyhow::bail!("unavailable extension command {}", descriptor.id),
            }
        }
        Ok(plan)
    }

    fn pastes(&self) -> bool {
        matches!(self.writes.first(), Some(Write::Paste(_)))
    }

    fn external(&mut self, fields: &[Field], write: fn(Field) -> Write) -> Result<()> {
        ensure!(
            self.writes.is_empty() && !fields.is_empty(),
            "external input must own the entire write batch"
        );
        for &field in fields {
            ensure!(
                !self.writes.iter().any(|w| w.field() == field),
                "duplicate input field"
            );
            self.writes.push(write(field));
        }
        Ok(())
    }

    fn external_input(&mut self, fields: &[Field], input: Input) -> Result<()> {
        input.validate()?;
        self.external(
            fields,
            if input.is_selection() {
                Write::Compute
            } else {
                Write::Import
            },
        )?;
        self.input = input;
        Ok(())
    }

    fn transform(
        &mut self,
        fields: &[Field],
        input: &Input,
        abi: super::manifest::Abi,
        program: Program,
    ) -> Result<()> {
        ensure!(
            input.is_selection() || !abi.reads_time(),
            "timeline queries require selection input"
        );
        if let super::manifest::Abi::BatchV1 { reads } = &abi {
            check_reads(reads)?;
        }
        self.external_input(fields, input.clone())?;
        self.abi = abi;
        self.program = Some(program);
        Ok(())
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
            ensure!(self.output.is_none(), "shot output must be terminal");
            self.permissions.extend(step.permissions());
            ensure!(
                self.writes.is_empty()
                    || matches!(
                        step,
                        Step::Set { .. }
                            | Step::Adjust { .. }
                            | Step::Call { .. }
                            | Step::Range { .. }
                            | Step::Title { .. }
                    ),
                "settings must form one terminal batch"
            );
            match step {
                Step::Copy { copy_settings } => {
                    self.output = Some(Output::Clipboard(output_fields(copy_settings)?));
                }
                Step::Save { save_settings } => {
                    self.output = Some(Output::File(output_fields(save_settings)?));
                }
                Step::ShotList { save_shot_list } => {
                    self.output = Some(Output::ShotList(output_fields(save_shot_list)?));
                }
                Step::Import { import } => self.external_input(import, Input::Metadata)?,
                Step::Fetch { fetch } => {
                    self.external_input(&fetch.fields, Input::Network(fetch.endpoint.clone()))?
                }
                Step::Paste { paste_settings } => self.external(paste_settings, Write::Paste)?,
                Step::Wasm { wasm } => {
                    ensure!(
                        wasm.module.len() <= mondrian_extension_runtime::MAX_MODULE
                            && wasm.module.starts_with(b"\0asm\x01\0\0\0"),
                        "expected a bounded binary Wasm module"
                    );
                    self.transform(
                        &wasm.fields,
                        &wasm.input,
                        wasm.abi.clone(),
                        Program::Wasm(wasm.module.as_slice().into()),
                    )?;
                }
                Step::JavaScript { javascript } => {
                    ensure!(
                        javascript.api == 1
                            && mondrian_extension_runtime::script::valid_source(&javascript.source),
                        "expected bounded JavaScript API v1 source"
                    );
                    self.transform(
                        &javascript.fields,
                        &javascript.input,
                        super::manifest::Abi::BatchV1 { reads: javascript.reads.clone() },
                        Program::JavaScript(javascript.source.as_str().into()),
                    )?;
                }
                Step::Runtime { runtime } => {
                    ensure!(
                        runtime.api == 1
                            && mondrian_extension_runtime::script::valid_source(&runtime.source),
                        "expected bounded provider API v1 source"
                    );
                    runtime.provider.validate(&package.id)?;
                    self.transform(
                        &runtime.fields,
                        &runtime.input,
                        super::manifest::Abi::BatchV1 { reads: runtime.reads.clone() },
                        Program::External(RuntimeCommand::Provider(std::sync::Arc::new(
                            runtime.clone(),
                        ))),
                    )?;
                }
                Step::Native { native } => {
                    ensure!(
                        package.native_worker.is_some()
                            && native.api == 1
                            && mondrian_extension_runtime::provider_compute::valid_entry(
                                &native.entry
                            ),
                        "expected a declared native worker with a valid API v1 entry"
                    );
                    self.transform(
                        &native.fields,
                        &native.input,
                        super::manifest::Abi::BatchV1 { reads: native.reads.clone() },
                        Program::External(RuntimeCommand::Native(std::sync::Arc::new(
                            native.clone(),
                        ))),
                    )?;
                }
                Step::Title { title_text: super::manifest::TitleEdit::Replace } => {
                    ensure!(!self.title, "repeated title input");
                    self.title = true
                }
                Step::Range { range } => {
                    ensure!(
                        range.valid() && !self.writes.iter().any(|w| w.field() == range.field),
                        "invalid or repeated panel field"
                    );
                    self.writes.push(Write::Range(*range));
                }
                Step::Set { set } | Step::Adjust { adjust: set } => {
                    ensure!(
                        !self.writes.iter().any(|w| w.external()),
                        "external input must own the entire write batch"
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
                Step::Action { action } => {
                    action.validate()?;
                    self.operations.push(Operation::Public(action.clone()));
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

pub(super) fn target(snapshot: &Snapshot, key: &str, state: &AppState) -> Option<ClipTarget> {
    if !snapshot.applies_to(state) {
        return None;
    }
    snapshot.plans.get(key)?.target(state)
}

impl Plan {
    pub(super) fn target(&self, state: &AppState) -> Option<ClipTarget> {
        use crate::app::product_action::MAX_ATOMIC_PARAMETER_WRITES as WRITES;
        let (limit, access) = match &self.output {
            // Lists are read-only, with the same selection bound as the Web panel.
            Some(Output::ShotList(_)) => (super::query::MAX_ROWS, Access::ShotList),
            // Settings must fit a single import transaction of the same shape.
            Some(Output::File(fields) | Output::Clipboard(fields)) => {
                (WRITES / fields.len(), Access::Read)
            }
            None if self.title => (WRITES / (1 + self.writes.len()), Access::Title),
            None if !self.writes.is_empty() => (WRITES / self.writes.len(), Access::Edit),
            None => return None,
        };
        ClipTarget::capture_up_to(state, if self.multiple { limit } else { 1 }, access)
    }

    fn applicable(&self, state: &AppState) -> bool {
        (!self.sequence || state.active_sequence_id().is_some())
            && (!self.selection || has_timeline_selection(state))
            && ((!self.title && self.writes.is_empty() && self.output.is_none())
                || self.target(state).is_some())
    }
    fn actions<'a>(&'a self, state: &'a AppState) -> impl Iterator<Item = Option<Action>> + 'a {
        self.operations.iter().map(move |step| {
            let action = match step {
                Operation::Builtin(descriptor) => descriptor.action(),
                Operation::Public(action) => action.action(),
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
        input: Option<super::PanelInput>,
    ) -> Result<super::Request> {
        ensure!(self.applicable(state), "command no longer available");
        let needs_input = self.title || self.writes.iter().any(|w| matches!(w, Write::Range(_)));
        ensure!(
            needs_input == input.is_some(),
            "unexpected or missing panel input"
        );
        let super::PanelInput { title, ticks } = input.unwrap_or_default();
        ensure!(title.is_some() == self.title, "unexpected or missing title");
        ensure!(!needs_input || dialog.is_none(), "nested panel preview");
        if self.output.is_some() {
            return super::broker::export_selection(call, state, dialog);
        }
        let mut actions = self
            .actions(state)
            .collect::<Option<Vec<_>>>()
            .context("command no longer available")?;
        let mut recorded = None;
        if self.title || !self.writes.is_empty() {
            let mut request = super::broker::Request::begin(call, state, dialog)?;
            request.bind_ranges((!ticks.is_empty()).then_some(ticks.as_slice()))?;
            if self.writes.iter().any(|w| w.external()) {
                return Ok(super::Request::Compute(Box::new(
                    super::compute::Task::new(request, self.program.clone(), actions, dialog),
                )));
            }
            let proposal = request.evaluate()?;
            if self.preview {
                return Ok(super::Request::Preview(Box::new(super::Preview::prepare(
                    request,
                    proposal,
                    actions,
                    state,
                    dialog,
                    locale,
                    super::preview::Details { title, output: String::new() },
                )?)));
            }
            recorded = request.recorded_edit(self.title);
            actions.push(request.finish(state, dialog, proposal)?);
        }
        Ok(super::Request::Run(super::RunActions { actions, recorded }))
    }
}

pub(super) fn available(snapshot: &Snapshot, key: &str, state: &AppState) -> bool {
    snapshot.applies_to(state)
        && snapshot.command_available(key)
        && snapshot
            .plans
            .get(key)
            .is_some_and(|plan| plan.applicable(state) && plan.actions(state).all(|a| a.is_some()))
}
