//! A recording is editable source, with no executable authority. Keep only
//! successful, replayable public transform intents from one authoring scope.
use super::{
    broker::{self, Access, ClipTarget, Field, Setting, Write},
    manifest::ScriptTransform,
    query::{self, Query},
    Action, AppState, AuthoringSessionId, Invocation, NAMESPACE,
};
use crate::app::{
    parameter_gesture::{ParameterGestureAction, ParameterGestureEdit},
    product_action::ClipWriteParameterValuesPayload,
};
use anyhow::{ensure, Context, Result};
use mondrian_core::{AuthoringGestureId, SequenceId};

const MAX_STEPS: usize = 32;

#[derive(Clone)]
pub(in crate::app_ui) struct RecordedEdit {
    target: ClipTarget,
    writes: Vec<Write>,
}

impl RecordedEdit {
    pub(super) fn new(target: Option<ClipTarget>, writes: &[Write]) -> Option<Self> {
        if writes.is_empty()
            || !writes
                .iter()
                .all(|w| w.valid() && matches!(w, Write::Set(_) | Write::Adjust(_)))
        {
            return None;
        }
        Some(Self { target: target?, writes: writes.to_vec() })
    }

    // Direct declarative commands have no dynamic inputs. Resolve the same
    // published plan that produced the already accepted editor action.
    pub(in crate::app_ui) fn invocation(
        action: &Action,
        state: &AppState,
        dialog: Option<super::Uuid>,
    ) -> Option<Self> {
        let Action::Custom { namespace, name, payload } = action else {
            return None;
        };
        if namespace != NAMESPACE || name != "invoke" {
            return None;
        }
        let call: Invocation = serde_json::from_value(payload.clone()).ok()?;
        let snapshot = call.check(state, dialog).ok()?;
        let plan = snapshot.plans.resolve(&call.key).ok()??;
        if plan.title {
            return None;
        }
        Self::new(call.target.clone(), &plan.writes)
    }

    // A direct, complete native parameter write is the same public absolute
    // operation when it covers every selected editable video clip uniformly.
    pub(in crate::app_ui) fn editor_action(action: &Action, state: &AppState) -> Option<Self> {
        use crate::app::product_action::{ClipProductAction, ProductAction};
        let Some(ProductAction::Clip(action)) = ProductAction::decode_external(action).ok()? else {
            return None;
        };
        let batch = match action {
            ClipProductAction::WriteParameterValues(payload) => vec![*payload],
            ClipProductAction::WriteParameterBatch(batch) => batch,
            _ => return None,
        };
        Self::from_batch(&batch, state)
    }

    fn from_batch(batch: &[ClipWriteParameterValuesPayload], state: &AppState) -> Option<Self> {
        let target = ClipTarget::capture_up_to(state, query::MAX_ROWS, Access::Edit)?;
        let selected = broker::map_selected(state, query::MAX_ROWS, |clip, _, _| Some(clip.id))?;
        if batch.len() != selected.len()
            || selected.iter().any(|id| !batch.iter().any(|row| row.clip_id == *id))
        {
            return None;
        }
        let sequence = state.active_sequence()?;
        let mut first: Option<Vec<Setting>> = None;
        for row in batch {
            let clip = sequence.find_clip(row.clip_id)?;
            let values = row
                .writes
                .iter()
                .map(|write| Setting::from_clip_write(clip, write))
                .collect::<Option<Vec<_>>>()?;
            if values.is_empty()
                || values
                    .iter()
                    .enumerate()
                    .any(|(i, value)| values[..i].iter().any(|v| v.field() == value.field()))
            {
                return None;
            }
            if let Some(expected) = &first {
                if values.len() != expected.len() || !expected.iter().all(|v| values.contains(v)) {
                    return None;
                }
            } else {
                first = Some(values);
            }
        }
        let writes: Vec<_> = first?.into_iter().map(Write::Set).collect();
        Self::new(Some(target), &writes)
    }
}

pub(in crate::app_ui) struct Recorder {
    session: AuthoringSessionId,
    sequence: SequenceId,
    target: ClipTarget,
    edits: Vec<RecordedEdit>,
    skipped: u32,
    gesture: Option<PendingGesture>,
}

impl Recorder {
    pub(in crate::app_ui) fn start(state: &AppState) -> Result<Self> {
        ensure!(
            state.active_parameter_gesture.is_none(),
            "finish the active parameter gesture before recording"
        );
        Ok(Self {
            session: state.authoring_session_id().context("no open project")?,
            sequence: state.active_sequence_id().context("no active sequence")?,
            target: ClipTarget::capture_up_to(state, query::MAX_ROWS, Access::Edit)
                .context("select editable video clips")?,
            edits: Vec::new(),
            skipped: 0,
            gesture: None,
        })
    }

    pub(in crate::app_ui) fn same_project(&self, state: &AppState) -> bool {
        Some(self.session) == state.authoring_session_id()
            && Some(self.sequence) == state.active_sequence_id()
    }

    pub(in crate::app_ui) fn record(&mut self, edit: RecordedEdit, state: &AppState) {
        if self.same_project(state)
            && self.target == edit.target
            && ClipTarget::capture_up_to(state, query::MAX_ROWS, Access::Edit).as_ref()
                == Some(&self.target)
            && self.edits.len() < MAX_STEPS
            && self.fits(&edit)
        {
            self.edits.push(edit);
        } else {
            self.skip();
        }
    }

    fn fits(&self, edit: &RecordedEdit) -> bool {
        use crate::app::product_action::MAX_ATOMIC_PARAMETER_WRITES;
        let mut fields = Vec::new();
        for write in self.edits.iter().flat_map(|step| &step.writes).chain(&edit.writes) {
            let field = write.field();
            if !fields.contains(&field) {
                fields.push(field);
            }
        }
        self.target.len() * fields.len() <= MAX_ATOMIC_PARAMETER_WRITES
    }

    // An implicitly sealed or interrupted gesture is not assumed to have
    // committed: it may have been cancelled by another authoring owner.
    pub(in crate::app_ui) fn reconcile(&mut self, state: &AppState) {
        if self.gesture.as_ref().is_some_and(|g| !state.parameter_gesture_owns(g.id))
            && let Some(gesture) = self.gesture.take()
            && gesture.changed
        {
            self.skip();
        }
    }

    pub(in crate::app_ui) fn gesture(
        &mut self,
        event: GestureEvent,
        state: &AppState,
        changed: bool,
    ) {
        match event {
            GestureEvent::Begin(id, edit) => {
                self.reconcile(state);
                if state.parameter_gesture_owns(id) {
                    self.gesture = Some(PendingGesture { id, edit, changed });
                }
            }
            GestureEvent::Update(id, edit) => {
                if let Some(pending) = self.gesture.as_mut().filter(|g| g.id == id)
                    && state.parameter_gesture_owns(id)
                {
                    pending.changed |= changed;
                    pending.edit = edit;
                }
            }
            GestureEvent::Finish(id) => {
                if self.gesture.as_ref().is_some_and(|g| g.id == id)
                    && let Some(pending) = self.gesture.take()
                    && (pending.changed || changed)
                {
                    if let Some(edit) = pending.edit {
                        self.record(edit, state);
                    } else {
                        self.skip();
                    }
                }
            }
            GestureEvent::Cancel(id) => {
                if self.gesture.as_ref().is_some_and(|g| g.id == id) {
                    self.gesture = None;
                }
            }
            GestureEvent::Interrupted(id) => {
                if self.gesture.as_ref().is_some_and(|g| g.id == id)
                    && let Some(pending) = self.gesture.take()
                    && (pending.changed || changed)
                {
                    self.skip();
                }
            }
        }
    }

    pub(in crate::app_ui) fn skip(&mut self) {
        self.skipped = self.skipped.saturating_add(1);
    }

    pub(super) fn finish(mut self, state: &AppState) -> Result<(ScriptTransform, u32)> {
        ensure!(
            self.same_project(state),
            "the recording project or sequence changed"
        );
        self.reconcile(state);
        ensure!(
            !self.edits.is_empty(),
            "no replayable transform operations were recorded"
        );
        Ok((source(&self.edits)?, self.skipped))
    }
}

// Preserve f32 arithmetic and each intermediate validation when composing
// relative steps. All proposals eventually pass the regular script broker.
fn source(edits: &[RecordedEdit]) -> Result<ScriptTransform> {
    use std::fmt::Write as _;
    let mut fields = Vec::<Field>::new();
    let mut reads = Vec::<Query>::new();
    let mut source = String::from(
        "function transform(clips) {\n    return clips.map(clip => {\n        const out = {};\n",
    );
    for edit in edits {
        for &write in &edit.writes {
            let (setting, relative) = match write {
                Write::Set(s) => (s, false),
                Write::Adjust(s) => (s, true),
                _ => anyhow::bail!("unsupported recorded write"),
            };
            let field = setting.field();
            let key = serde_json::to_string(&field)?;
            let dest = format!("out[{key}]");
            let is_first = !fields.contains(&field);
            if is_first {
                fields.push(field);
                if relative {
                    reads.push(Query::Transform(field));
                    writeln!(source, "        {dest} = clip[{key}];")?;
                }
            }
            let json = serde_json::to_value(setting)?;
            let value = json
                .as_object()
                .and_then(|obj| obj.values().next())
                .context("invalid recorded field")?;
            let literal = serde_json::to_string(value)?;
            if relative {
                let operator = match field {
                    Field::Position | Field::Anchor | Field::RotationDegrees => "+",
                    Field::Scale | Field::Opacity => "*",
                };
                match setting {
                    Setting::Position(_) | Setting::Scale(_) | Setting::Anchor(_) => {
                        writeln!(source,"        {dest} = {dest}.map((v, i) => Math.fround(v {operator} Math.fround({literal}[i])));")?;
                        writeln!(source,"        if (!{dest}.every(Number.isFinite)) throw new RangeError({key});")?;
                    }
                    Setting::RotationDegrees(_) | Setting::Opacity(_) => {
                        writeln!(source,"        {dest} = Math.fround({dest} {operator} Math.fround({literal}));")?;
                        writeln!(
                            source,
                            "        if (!Number.isFinite({dest})) throw new RangeError({key});"
                        )?;
                        if field == Field::Opacity {
                            writeln!(source,"        if ({dest} < 0 || {dest} > 1) throw new RangeError({key});")?;
                        }
                    }
                }
            } else {
                match setting {
                    Setting::Position(_) | Setting::Scale(_) | Setting::Anchor(_) => {
                        writeln!(source, "        {dest} = {literal}.map(Math.fround);")?
                    }
                    _ => writeln!(source, "        {dest} = Math.fround({literal});")?,
                }
            }
        }
    }
    source.push_str("        return out;\n    });\n}\n");
    // The version-1 batch ABI requires at least one declared input field,
    // even for a constant transform. Request only one in that case.
    if reads.is_empty() {
        reads.push(Query::Transform(
            *fields.first().context("no recorded fields")?,
        ));
    }
    ensure!(
        mondrian_extension_runtime::script::valid_source(&source),
        "recorded script exceeds source limit"
    );
    Ok(ScriptTransform { api: 1, reads, fields, source })
}

pub(in crate::app_ui) fn toggle_action() -> Action {
    Action::Custom {
        namespace: NAMESPACE.into(),
        name: "record-macro".into(),
        payload: serde_json::Value::Null,
    }
}

pub(in crate::app_ui) fn is_toggle(action: &Action) -> bool {
    matches!(action,Action::Custom{namespace,name,payload} if namespace==NAMESPACE && name=="record-macro" && payload.is_null())
}

pub(in crate::app_ui) enum Intent {
    Replay(RecordedEdit),
    Unsupported,
}

struct PendingGesture {
    id: AuthoringGestureId,
    edit: Option<RecordedEdit>,
    changed: bool,
}

pub(in crate::app_ui) enum GestureEvent {
    Begin(AuthoringGestureId, Option<RecordedEdit>),
    Update(AuthoringGestureId, Option<RecordedEdit>),
    Finish(AuthoringGestureId),
    Cancel(AuthoringGestureId),
    Interrupted(AuthoringGestureId),
}

impl GestureEvent {
    pub(in crate::app_ui) fn from_action(
        action: &ParameterGestureAction,
        state: &AppState,
    ) -> Option<Self> {
        let project = |edit: &ParameterGestureEdit| match edit {
            ParameterGestureEdit::Clip(payload) => {
                RecordedEdit::from_batch(std::slice::from_ref(payload), state)
            }
            _ => None,
        };
        match action {
            ParameterGestureAction::Begin { gesture_id, edit } => {
                Some(Self::Begin(*gesture_id, project(edit)))
            }
            ParameterGestureAction::BeginCurve { gesture_id, .. } => {
                Some(Self::Begin(*gesture_id, None))
            }
            ParameterGestureAction::Update { gesture_id, edit } => {
                Some(Self::Update(*gesture_id, project(edit)))
            }
            ParameterGestureAction::Finish { gesture_id }
                if state.parameter_gesture_owns(*gesture_id) =>
            {
                Some(Self::Finish(*gesture_id))
            }
            ParameterGestureAction::Cancel { gesture_id }
                if state.parameter_gesture_owns(*gesture_id) =>
            {
                Some(if state.parameter_gesture_is_current() {
                    Self::Cancel(*gesture_id)
                } else {
                    Self::Interrupted(*gesture_id)
                })
            }
            _ => None,
        }
    }
}
