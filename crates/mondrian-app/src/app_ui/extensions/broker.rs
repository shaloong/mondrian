//! Guest data ends at Selection and Proposal. Only the host owns object IDs,
//! parameter addresses, grants and the single-use request binding.
use super::{
    manifest::{Abi, Input, Permission},
    query::Query,
    AppState, Invocation, Snapshot,
};
use mondrian_extension_runtime::Layout;
#[path = "batch.rs"]
mod batch;
use crate::app::{
    product_action::{ClipWriteParameterValuesPayload, ParameterValueWrite},
    ui_actions::clip_write_parameter_values_action,
};
use crate::app_ui::action_availability::app_state_action_enabled;
use anyhow::{ensure, Context, Result};
use mondrian_core::automation::PropertyValue;
use mondrian_editor_state::Action;
use mondrian_timeline::{clip::Transform2D, Clip};
use serde::{Deserialize, Serialize};

// Reject the whole selection on a stale reference or overflow. Preserve order
// so that a preview and its panel cannot disagree about row numbers.
pub(super) fn map_selected<'a, T>(
    state: &'a AppState,
    max: usize,
    mut map: impl FnMut(&'a Clip, bool, bool) -> Option<T>,
) -> Option<Vec<T>> {
    let selected = &state.selection.selected_clips;
    if selected.is_empty()
        || selected.len() > max
        || state.selection.selected_video_transition.is_some()
        || !state.selection.selected_track_ids.is_empty()
    {
        return None;
    }
    let seq = state.active_sequence()?;
    let mut rows = Vec::with_capacity(selected.len());
    for (i, selection) in selected.iter().enumerate() {
        if selected[..i].iter().any(|s| s.clip_id == selection.clip_id) {
            return None;
        }
        let video = selection.is_video_track;
        let tracks = if video {
            &seq.video_tracks
        } else {
            &seq.audio_tracks
        };
        let track = tracks.iter().find(|t| t.id == selection.track_id)?;
        let clip = track.clips.iter().find(|c| c.id == selection.clip_id)?;
        rows.push(map(clip, video, track.is_locked)?);
    }
    Some(rows)
}

// Never resolve a queued setting against a different clip or a new playhead.
// Read addresses from the current clip, never from the untrusted manifest.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq, Debug)]
#[serde(deny_unknown_fields)]
pub(super) struct ClipTarget {
    clips: Vec<mondrian_core::types::ClipId>,
    time: mondrian_core::TimelineTime,
}

#[derive(Clone, Copy)]
pub(super) enum Access {
    ShotList,
    Read,
    Edit,
    Title,
}

impl ClipTarget {
    pub(super) fn len(&self) -> usize {
        self.clips.len()
    }

    pub(super) fn capture_up_to(state: &AppState, max: usize, access: Access) -> Option<Self> {
        let seq = state.active_sequence()?;
        let clips = map_selected(state, max, |clip, video, locked| {
            let allowed = match access {
                Access::ShotList => true,
                Access::Read => video,
                Access::Edit => video && !locked,
                Access::Title => video && !locked && clip.is_basic_title(),
            };
            allowed.then_some(clip.id)
        })?;
        Some(Self {
            clips,
            time: state.current_timeline_time().ok()?.unwrap_or(seq.playhead),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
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

    pub(super) fn from_clip_write(clip: &Clip, write: &ParameterValueWrite) -> Option<Self> {
        let ParameterValueWrite::Value { parameter, value } = write else {
            return None;
        };
        let options: Vec<Self> = match value {
            PropertyValue::Vec2(v) => vec![
                Self::Position((*v).into()),
                Self::Scale((*v).into()),
                Self::Anchor((*v).into()),
            ],
            PropertyValue::Float(v) => vec![Self::RotationDegrees(*v), Self::Opacity(*v)],
            _ => return None,
        };
        let bag = clip.intrinsic_parameter_bag();
        options.into_iter().find(|setting| {
            setting.valid()
                && bag.address_for_path(setting.property().0).as_ref() == Some(parameter)
        })
    }

    pub(super) fn valid(self) -> bool {
        match self {
            Self::Opacity(v) => (0.0..=1.0).contains(&v),
            Self::RotationDegrees(v) => v.is_finite(),
            Self::Position(v) | Self::Scale(v) | Self::Anchor(v) => v.iter().all(|n| n.is_finite()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Field {
    Position,
    Scale,
    Anchor,
    RotationDegrees,
    Opacity,
}

impl Setting {
    pub(super) fn field(self) -> Field {
        match self {
            Self::Position(_) => Field::Position,
            Self::Scale(_) => Field::Scale,
            Self::Anchor(_) => Field::Anchor,
            Self::RotationDegrees(_) => Field::RotationDegrees,
            Self::Opacity(_) => Field::Opacity,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Write {
    Set(Setting),
    Range(super::range::Range),
    Adjust(Setting),
    Compute(Field),
    Import(Field),
    Paste(Field),
}
impl Write {
    pub(super) fn external(self) -> bool {
        matches!(self, Self::Compute(_) | Self::Import(_) | Self::Paste(_))
    }
    pub(super) fn field(self) -> Field {
        match self {
            Self::Compute(field) | Self::Import(field) | Self::Paste(field) => field,
            Self::Range(r) => r.field,
            Self::Set(s) | Self::Adjust(s) => s.field(),
        }
    }
    pub(super) fn valid(self) -> bool {
        match self {
            Self::Compute(_) | Self::Import(_) | Self::Paste(_) => true,
            Self::Adjust(Setting::Opacity(factor)) => factor.is_finite() && factor >= 0.0,
            Self::Range(r) => r.valid(),
            Self::Set(s) | Self::Adjust(s) => s.valid(),
        }
    }

    fn check_value(&self, setting: Setting, bound: Option<&Write>) -> Result<()> {
        ensure!(
            setting.valid() && self.field() == setting.field(),
            "invalid or out-of-scope write"
        );
        if let Write::Range(_) = self {
            ensure!(
                matches!(bound, Some(Write::Set(fixed)) if *fixed == setting),
                "changed panel value"
            );
        }
        if let Write::Set(fixed) = self {
            ensure!(*fixed == setting, "changed constant write");
        }
        Ok(())
    }

    fn evaluate(self, selection: &[Setting]) -> Result<Setting> {
        use Setting::*;
        let delta = match self {
            Self::Range(_) => anyhow::bail!("unbound range"),
            Self::Set(s) => return Ok(s),
            Self::Adjust(s) => s,
            Self::Import(field) | Self::Paste(field) => {
                return selection
                    .iter()
                    .copied()
                    .find(|v| v.field() == field)
                    .context("missing metadata")
            }
            Self::Compute(_) => anyhow::bail!("requires external computation"),
        };
        let value =
            selection.iter().find(|v| v.field() == delta.field()).context("missing input")?;
        Ok(match (*value, delta) {
            (Position([x, y]), Position([a, b])) => Position([x + a, y + b]),
            (Anchor([x, y]), Anchor([a, b])) => Anchor([x + a, y + b]),
            (Scale([x, y]), Scale([a, b])) => Scale([x * a, y * b]),
            (RotationDegrees(x), RotationDegrees(a)) => RotationDegrees(x + a),
            (Opacity(x), Opacity(a)) => Opacity(x * a),
            _ => anyhow::bail!("inconsistent selection field"),
        })
    }
}

// Resolve identity and the visual clock once for all properties of a row.
pub(super) struct Visual<'a> {
    clip: &'a Clip,
    time: mondrian_core::TimelineTime,
}

impl<'a> Visual<'a> {
    pub(super) fn at(clip: &'a Clip, playhead: mondrian_core::TimelineTime) -> Option<Self> {
        Some(Self {
            clip,
            time: clip.clamped_visual_author_time(playhead).ok()?,
        })
    }

    pub(super) fn sample(&self, field: Field) -> Option<Setting> {
        let time = self.time;
        let t = &self.clip.transform;
        let value = match field {
            Field::Position => Setting::Position(t.get_position(time).into()),
            Field::Scale => Setting::Scale(t.get_scale(time).into()),
            Field::Anchor => Setting::Anchor(t.get_anchor_point(time).into()),
            Field::RotationDegrees => Setting::RotationDegrees(t.get_rotation_degrees(time)),
            Field::Opacity => Setting::Opacity(t.evaluate_opacity(time)),
        };
        value.valid().then_some(value)
    }
}

#[derive(Serialize)]
pub(super) struct Selection {
    api: u32,
    values: Vec<Setting>,
    #[serde(skip)]
    timing: mondrian_extension_runtime::batch::Timing,
}

pub(super) struct Components {
    pub layout: Layout,
    pub values: Vec<f32>,
    pub timing: Vec<mondrian_extension_runtime::batch::Timing>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Proposal {
    api: u32,
    writes: Vec<Setting>,
}

pub(super) enum ReadSource<'a> {
    Metadata(&'a str),
    Network(&'a super::network::Endpoint),
    Clipboard,
}

/// A serialized package action can only enter the published route. The editor
/// supplies a separate, non-serializable owner for each expressly approved run.
/// Both authorities share one context and transaction implementation.
pub(super) struct EditAuthority {
    invocation: Invocation,
    draft: Option<std::rc::Rc<super::draft::Run>>,
}

struct CheckedAuthority<'a> {
    snapshot: std::rc::Rc<Snapshot>,
    authority: &'a EditAuthority,
}

impl CheckedAuthority<'_> {
    fn plan(&self) -> Result<&super::plan::Plan> {
        if let Some(draft) = &self.authority.draft {
            Ok(&draft.plan)
        } else {
            authorized(&self.snapshot, &self.authority.invocation)
        }
    }
}

impl EditAuthority {
    fn published(call: &Invocation) -> Self {
        Self { invocation: call.clone(), draft: None }
    }

    fn draft(run: std::rc::Rc<super::draft::Run>) -> Self {
        Self {
            invocation: run.invocation.clone(),
            draft: Some(run),
        }
    }

    fn check(&self, state: &AppState, dialog: Option<uuid::Uuid>) -> Result<CheckedAuthority<'_>> {
        let call = &self.invocation;
        let snapshot = if let Some(draft) = &self.draft {
            ensure!(draft.live(), "script approval expired");
            let snapshot = super::current().context("inactive workbench")?;
            call.check_context(state, dialog, &snapshot, || draft.plan.target(state))?;
            let path =
                snapshot.publication_path.as_deref().context("missing workbench inventory")?;
            super::storage::check_epoch(path, snapshot.source)?;
            snapshot
        } else {
            call.check(state, dialog)?
        };
        Ok(CheckedAuthority { snapshot, authority: self })
    }

    pub(super) fn confirm_context(&self, state: &AppState, ticket: uuid::Uuid) -> Result<()> {
        self.check(state, Some(ticket))?.plan().map(|_| ())
    }

    pub(super) fn set_dialog(&mut self, ticket: uuid::Uuid) {
        self.invocation.dialog = Some(ticket);
    }

    pub(super) fn title(&self, localizer: &super::Localizer) -> String {
        if self.draft.is_some() {
            localizer.text("extension-script-editor")
        } else {
            self.invocation.key.clone()
        }
    }
}

pub(in crate::app_ui) struct Request {
    call: EditAuthority,
    pub(super) selections: Vec<Selection>,
    writes: Vec<Write>,
    abi: Abi,
    input: Input,
}

fn authorized<'a>(snapshot: &'a Snapshot, call: &Invocation) -> Result<&'a super::plan::Plan> {
    let (owner, _) = call.key.split_once('#').context("unknown extension")?;
    let item = snapshot.active_package(owner).context("inactive extension")?;
    let plan = snapshot.plans.resolve(&call.key)?.context("unknown command")?;
    ensure!(snapshot.command_available(&call.key), "runtime unavailable");
    let writes = &plan.writes;
    ensure!(
        item.has(Permission::Edit) && (plan.title || !writes.is_empty()),
        "extension edit denied"
    );
    for &permission in &plan.permissions {
        ensure!(
            item.has(permission),
            "extension permission denied: {}",
            permission.name()
        );
    }
    Ok(plan)
}

impl Request {
    pub(super) fn begin(
        call: &Invocation,
        state: &AppState,
        dialog: Option<uuid::Uuid>,
    ) -> Result<Self> {
        Self::begin_authority(EditAuthority::published(call), state, dialog)
    }

    pub(super) fn begin_draft(
        draft: std::rc::Rc<super::draft::Run>,
        state: &AppState,
    ) -> Result<Self> {
        let dialog = draft.invocation.dialog;
        Self::begin_authority(EditAuthority::draft(draft), state, dialog)
    }

    fn begin_authority(
        call: EditAuthority,
        state: &AppState,
        dialog: Option<uuid::Uuid>,
    ) -> Result<Self> {
        let checked = call.check(state, dialog)?;
        let plan = checked.plan()?;
        let writes = plan.writes.as_slice();
        ensure!(
            writes.iter().any(|write| matches!(write, Write::Import(_)))
                != plan.input.is_selection(),
            "inconsistent compiled input source"
        );
        let abi = &plan.abi;
        let target = call.invocation.target.as_ref().context("no selection")?;
        let mut selections = Vec::with_capacity(target.clips.len());
        let sequence = state.active_sequence().context("missing sequence")?;
        for &id in &target.clips {
            let clip = sequence.find_clip(id).context("missing selection clip")?;
            let visual = Visual::at(clip, target.time);
            let mut values = Vec::new();
            let mut timing = Default::default();
            let mut sample = |field| -> Result<()> {
                values.push(
                    visual.as_ref().and_then(|v| v.sample(field)).context("invalid input value")?,
                );
                Ok(())
            };
            match abi {
                Abi::Scalar => {
                    for write in writes {
                        if let Write::Adjust(_) | Write::Compute(_) = write {
                            sample(write.field())?;
                        }
                    }
                }
                Abi::BatchV1 { reads } => {
                    if writes.iter().all(|w| matches!(w, Write::Compute(_))) {
                        for query in reads {
                            match *query {
                                Query::Transform(field) => sample(field)?,
                                Query::Timing(field) => batch::read_time(&mut timing, field, clip)?,
                            }
                        }
                    }
                }
            }
            selections.push(Selection { api: 1, values, timing });
        }
        let writes = writes.to_vec();
        let abi = abi.clone();
        let input = plan.input.clone();
        Ok(Self { call, selections, writes, abi, input })
    }

    // Values follow the manifest, never DOM order. Replace the private
    // request only after the entire form has passed validation.
    pub(super) fn bind_ranges(&mut self, ticks: Option<&[u16]>) -> Result<()> {
        let Some(ticks) = ticks else {
            ensure!(
                !self.writes.iter().any(|w| matches!(w, Write::Range(_))),
                "missing panel input"
            );
            return Ok(());
        };
        ensure!(
            !ticks.is_empty() && ticks.len() == self.writes.len(),
            "invalid panel input count"
        );
        self.writes = self
            .writes
            .iter()
            .zip(ticks)
            .map(|(write, &tick)| {
                let Write::Range(range) = write else {
                    anyhow::bail!("unexpected panel input")
                };
                Ok(Write::Set(
                    range.setting(tick).context("invalid panel input")?,
                ))
            })
            .collect::<Result<_>>()?;
        Ok(())
    }

    pub(super) fn evaluate(&self) -> Result<Vec<Proposal>> {
        self.selections
            .iter()
            .map(|s| {
                Ok(Proposal {
                    api: 1,
                    writes: self
                        .writes
                        .iter()
                        .map(|w| w.evaluate(&s.values))
                        .collect::<Result<_>>()?,
                })
            })
            .collect()
    }

    // An editable recording is captured from these exact bound operations.
    // External data and script results are never converted to replayable intent.
    pub(super) fn recorded_edit(
        &self,
        has_title: bool,
    ) -> Option<super::macro_recording::RecordedEdit> {
        if has_title {
            return None;
        }
        super::macro_recording::RecordedEdit::new(self.call.invocation.target.clone(), &self.writes)
    }

    // Consume the request. A late, malformed or out-of-scope reply cannot partially
    // apply an edit, even if the command still exists under the same name.
    pub(super) fn finish(
        self,
        state: &AppState,
        dialog: Option<uuid::Uuid>,
        proposals: Vec<Proposal>,
    ) -> Result<Action> {
        self.build(state, dialog, proposals, None)
    }

    pub(super) fn review(
        self,
        state: &AppState,
        dialog: Option<uuid::Uuid>,
        proposals: Vec<Proposal>,
        title: Option<String>,
    ) -> Result<(EditAuthority, Action, Review)> {
        let mut review = Review { title, rows: Vec::with_capacity(proposals.len()) };
        let action = self.build(state, dialog, proposals, Some(&mut review))?;
        Ok((self.call, action, review))
    }

    // Derive each row and its writes from the same clip. A text replacement
    // comes only from the native review path, never a numeric guest proposal.
    fn build(
        &self,
        state: &AppState,
        dialog: Option<uuid::Uuid>,
        proposals: Vec<Proposal>,
        mut review: Option<&mut Review>,
    ) -> Result<Action> {
        let checked = self.call.check(state, dialog)?;
        let plan = checked.plan()?;
        let allowed = &plan.writes;
        let title = review.as_ref().and_then(|r| r.title.as_deref());
        ensure!(
            plan.title == title.is_some() && title.is_none_or(valid_title_input),
            "invalid title input"
        );
        let target = self.call.invocation.target.as_ref().context("no selection")?;
        ensure!(
            proposals.len() == target.clips.len(),
            "missing or extra clip reply"
        );
        let sequence = state.active_sequence().context("missing sequence")?;
        let mut batch = Vec::with_capacity(proposals.len());
        for (&clip_id, proposal) in target.clips.iter().zip(proposals) {
            ensure!(
                proposal.api == 1 && proposal.writes.len() == allowed.len(),
                "invalid edit proposal"
            );
            let (location, clip) = if review.is_some() {
                locate(sequence, clip_id)?
            } else {
                (
                    String::new(),
                    sequence.find_clip(clip_id).context("missing clip")?,
                )
            };
            let bag = clip.intrinsic_parameter_bag();
            let mut writes = Vec::with_capacity(allowed.len() + usize::from(plan.title));
            let mut row = ClipDiff { location, original: None, changes: Vec::new() };
            if let Some(text) = review.as_ref().and_then(|r| r.title.as_deref()) {
                ensure!(clip.is_basic_title(), "expected basic title");
                let path = mondrian_core::BasicTitle::TEXT_PATH;
                let Some(PropertyValue::Text(original)) =
                    bag.property(path).map(|p| p.static_value())
                else {
                    anyhow::bail!("missing title text")
                };
                if original != text {
                    row.original = Some(original.clone());
                    writes.push(ParameterValueWrite::Value {
                        parameter: bag.address_for_path(path).context("missing title parameter")?,
                        value: PropertyValue::Text(text.to_owned()),
                    });
                }
            }
            let visual = if review.is_some() && !allowed.is_empty() {
                Some(Visual::at(clip, target.time).context("invalid preview time")?)
            } else {
                None
            };
            for (slot, (rule, setting)) in allowed.iter().zip(proposal.writes).enumerate() {
                rule.check_value(setting, self.writes.get(slot))?;
                if let Some(visual) = &visual {
                    let before = visual.sample(setting.field()).context("invalid preview value")?;
                    row.changes.push((before, setting));
                }
                let (path, value) = setting.property();
                writes.push(ParameterValueWrite::Value {
                    parameter: bag.address_for_path(path).context("missing parameter")?,
                    value,
                });
            }
            if !writes.is_empty() {
                if let Some(review) = &mut review {
                    review.rows.push(row);
                }
                batch.push(ClipWriteParameterValuesPayload { clip_id, writes });
            }
        }
        batch_action(state, batch)
    }
}

fn batch_action(
    state: &AppState,
    mut batch: Vec<ClipWriteParameterValuesPayload>,
) -> Result<Action> {
    use crate::app::product_action::{ClipProductAction, ProductAction};
    ensure!(!batch.is_empty(), "empty clip batch");
    let action = if batch.len() == 1 {
        clip_write_parameter_values_action(batch.pop().context("missing clip")?)
    } else {
        ProductAction::Clip(ClipProductAction::WriteParameterBatch(batch)).into_external_action()
    };
    ensure!(
        app_state_action_enabled(&action, state),
        "edit no longer available"
    );
    Ok(action)
}

pub(super) fn valid_title_input(text: &str) -> bool {
    text.len() <= 1024 && !text.trim().is_empty() && !text.chars().any(char::is_control)
}

// Only the host formats the diff. Previewing a constant write does not
// disclose the original property to a package without selection permission.
pub(super) struct Review {
    pub title: Option<String>,
    pub rows: Vec<ClipDiff>,
}

pub(super) struct ClipDiff {
    pub location: String,
    pub original: Option<String>,
    pub changes: Vec<(Setting, Setting)>,
}

impl Request {
    pub(super) fn fault(&self, request: uuid::Uuid, code: super::fault::Code) -> anyhow::Error {
        if let Some(draft) = &self.call.draft {
            draft.revoke();
            return anyhow::anyhow!("script worker failed: {code:?}");
        }
        match super::fault::suspend(&self.call.invocation, request, code) {
            Ok(report) => anyhow::anyhow!("extension suspended: {}", report.summary()),
            Err(error) => error,
        }
    }

    pub(super) fn admit_service(
        &self,
        state: &AppState,
        dialog: Option<uuid::Uuid>,
        permission: Permission,
    ) -> Result<super::activity::Receipt> {
        if self.call.draft.is_some() {
            let checked = self.call.check(state, dialog)?;
            ensure!(
                checked.plan()?.permissions.contains(&permission),
                "script service denied"
            );
            Ok(super::activity::Receipt::draft())
        } else {
            self.call.invocation.admit_service(state, dialog, permission)
        }
    }

    /// Capture the saved publication used to admit a mediated service.
    /// Background network and native execution recheck it independently.
    pub(super) fn publication(
        &self,
        state: &AppState,
        dialog: Option<uuid::Uuid>,
    ) -> Result<(std::path::PathBuf, super::storage::Source)> {
        let checked = self.call.check(state, dialog)?;
        checked.plan()?;
        let snapshot = &checked.snapshot;
        ensure!(
            self.call.draft.is_some() || matches!(snapshot.source, super::storage::Source::File(_)),
            "script requires a reviewed publication"
        );
        Ok((
            snapshot.publication_path.clone().context("missing script inventory")?,
            snapshot.source,
        ))
    }

    pub(super) fn provider_binding(
        &self,
        state: &AppState,
        dialog: Option<uuid::Uuid>,
    ) -> Result<super::provider::NativeBinding> {
        let checked = self.call.check(state, dialog)?;
        checked.plan()?;
        if let Some(draft) = &self.call.draft {
            return draft.binding.clone().context("script runtime unavailable");
        }
        checked
            .snapshot
            .command_binding(&self.call.invocation.key)
            .context("runtime unavailable")
    }

    pub(super) fn read_source(&self) -> Option<ReadSource<'_>> {
        match self.writes.first()? {
            Write::Import(_) => match &self.input {
                Input::Metadata => Some(ReadSource::Metadata(&self.call.invocation.key)),
                Input::Network(endpoint) => Some(ReadSource::Network(endpoint)),
                Input::Selection => None,
            },
            Write::Paste(_) if self.writes.iter().all(|w| matches!(w, Write::Paste(_))) => {
                Some(ReadSource::Clipboard)
            }
            _ => None,
        }
    }

    pub(super) fn is_current(&self, state: &AppState) -> bool {
        self.call.draft.as_ref().is_none_or(|draft| draft.live())
            && super::current()
                .is_some_and(|snapshot| self.call.invocation.same_context(state, &snapshot))
    }

    // Recheck after the picker and after I/O, before handing any data to a guest.
    pub(super) fn revalidate(&self, state: &AppState, dialog: Option<uuid::Uuid>) -> Result<()> {
        self.call.check(state, dialog)?.plan().map(|_| ())
    }

    pub(super) fn supply_rows(&mut self, rows: Vec<Vec<Setting>>) -> Result<()> {
        ensure!(self.read_source().is_some(), "unexpected external rows");
        ensure!(
            rows.len() == self.selections.len(),
            "expected one row per selected clip"
        );
        for row in &rows {
            let fields = row.iter().map(|v| v.field());
            let matches = match &self.abi {
                Abi::BatchV1 { reads } => fields.map(Query::Transform).eq(reads.iter().copied()),
                Abi::Scalar => fields.eq(self.writes.iter().map(|w| w.field())),
            };
            ensure!(
                matches && row.iter().all(|v| v.valid()),
                "invalid metadata or unexpected field order"
            );
        }
        for (selection, row) in self.selections.iter_mut().zip(rows) {
            selection.values = row;
        }
        Ok(())
    }

    // Flatten just the declared components. Neither parameter addresses nor
    // the shape of the remainder of the project are visible to the child.
    pub(super) fn components(&self) -> Result<Components> {
        if let Abi::BatchV1 { reads } = &self.abi {
            return batch::encode(self, reads);
        }
        ensure!(
            self.writes.iter().all(|w| w.external()),
            "not a compute plan"
        );
        let mut values = Vec::new();
        for selection in &self.selections {
            for input in &selection.values {
                match input {
                    Setting::Scale(v) | Setting::Position(v) | Setting::Anchor(v) => {
                        values.extend(v)
                    }
                    Setting::RotationDegrees(v) | Setting::Opacity(v) => values.push(*v),
                }
            }
        }
        ensure!(
            !self.selections.is_empty()
                && !values.is_empty()
                && values.len() <= mondrian_extension_runtime::MAX_VALUES,
            "invalid component count"
        );
        Ok(Components {
            layout: Layout::Scalar {
                width: u8::try_from(values.len() / self.selections.len())?,
            },
            values,
            timing: Vec::new(),
        })
    }

    pub(super) fn decode_components(&self, values: Vec<f32>) -> Result<Vec<Proposal>> {
        if let Abi::BatchV1 { .. } = &self.abi {
            return batch::decode(self, &values);
        }
        let mut values = values.into_iter();
        let mut replies = Vec::with_capacity(self.selections.len());
        for selection in &self.selections {
            let mut writes = Vec::new();
            for input in &selection.values {
                let mut next = || values.next().context("short worker response");
                writes.push(match input.field() {
                    Field::Scale => Setting::Scale([next()?, next()?]),
                    Field::Position => Setting::Position([next()?, next()?]),
                    Field::Anchor => Setting::Anchor([next()?, next()?]),
                    Field::Opacity => Setting::Opacity(next()?),
                    Field::RotationDegrees => Setting::RotationDegrees(next()?),
                });
            }
            ensure!(
                writes.iter().all(|value| value.valid()),
                "invalid worker value"
            );
            replies.push(Proposal { api: 1, writes });
        }
        ensure!(values.next().is_none(), "extra worker response");
        Ok(replies)
    }
}

#[path = "shot_data.rs"]
mod shot_data;
pub(super) use shot_data::{decode_shot_data, export_selection, SHOT_DATA_MAX};

fn locate(
    sequence: &mondrian_timeline::Sequence,
    id: mondrian_core::types::ClipId,
) -> Result<(String, &Clip)> {
    let (track_index, clip_index, clip) = sequence
        .video_tracks
        .iter()
        .enumerate()
        .find_map(|(ti, track)| {
            track
                .clips
                .iter()
                .enumerate()
                .find(|(_, clip)| clip.id == id)
                .map(|(ci, c)| (ti, ci, c))
        })
        .context("clip no longer available")?;
    let label = clip.label.as_deref().unwrap_or_default();
    let location = format!("V{} · #{}  {}", track_index + 1, clip_index + 1, label);
    Ok((location, clip))
}
