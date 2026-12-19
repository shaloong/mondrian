//! Guest data ends at Selection and Proposal. Only the host owns object IDs,
//! parameter addresses, grants and the single-use request binding.
use super::{AppState, Invocation, Snapshot};
use crate::app::{
    product_action::{ClipWriteParameterValuesPayload, ParameterValueWrite},
    ui_actions::clip_write_parameter_values_action,
};
use crate::app_ui::action_availability::app_state_action_enabled;
use anyhow::{ensure, Context, Result};
use mondrian_core::automation::PropertyValue;
use mondrian_editor_state::Action;
use mondrian_timeline::clip::Transform2D;
use serde::{Deserialize, Serialize};

// Never resolve a queued setting against a different clip or a new playhead.
// Read addresses from the current clip, never from the untrusted manifest.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq, Debug)]
#[serde(deny_unknown_fields)]
pub(super) struct EditTarget {
    clip: mondrian_core::types::ClipId,
    time: mondrian_core::TimelineTime,
}

impl EditTarget {
    pub(super) fn capture(state: &AppState) -> Option<Self> {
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
    Adjust(Setting),
}
impl Write {
    pub(super) fn field(self) -> Field {
        match self {
            Self::Set(s) | Self::Adjust(s) => s.field(),
        }
    }
    pub(super) fn valid(self) -> bool {
        match self {
            Self::Adjust(Setting::Opacity(factor)) => factor.is_finite() && factor >= 0.0,
            Self::Set(s) | Self::Adjust(s) => s.valid(),
        }
    }

    fn evaluate(self, selection: &[Setting]) -> Result<Setting> {
        use Setting::*;
        let delta = match self {
            Self::Set(s) => return Ok(s),
            Self::Adjust(s) => s,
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

impl EditTarget {
    pub(super) fn sample(&self, state: &AppState, field: Field) -> Option<Setting> {
        let clip = state.active_sequence()?.find_clip(self.clip)?;
        let time = clip.clamped_visual_author_time(self.time).ok()?;
        let t = &clip.transform;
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
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Proposal {
    api: u32,
    writes: Vec<Setting>,
}

pub(super) struct Request {
    call: Invocation,
    pub(super) selection: Selection,
    writes: Vec<Write>,
}

fn authorized<'a>(snapshot: &'a Snapshot, call: &Invocation) -> Result<&'a [Write]> {
    let (owner, _) = call.key.split_once('#').context("unknown extension")?;
    let item = snapshot
        .inventory
        .packages
        .iter()
        .find(|i| i.package.id == owner && i.enabled)
        .context("inactive extension")?;
    let writes = &snapshot.plans.get(&call.key).context("unknown command")?.writes;
    ensure!(
        item.allow_edit && !writes.is_empty(),
        "extension edit denied"
    );
    ensure!(
        item.allow_selection || !writes.iter().any(|w| matches!(w, Write::Adjust(_))),
        "selection access denied"
    );
    Ok(writes)
}

impl Request {
    pub(super) fn begin(
        call: &Invocation,
        state: &AppState,
        dialog: Option<uuid::Uuid>,
    ) -> Result<Self> {
        let snapshot = call.check(state, dialog)?;
        let writes = authorized(&snapshot, call)?;
        let target = call.target.as_ref().context("no selection")?;
        let mut values = Vec::new();
        for write in writes {
            if let Write::Adjust(_) = write {
                values.push(target.sample(state, write.field()).context("invalid input value")?);
            }
        }
        Ok(Self {
            call: call.clone(),
            selection: Selection { api: 1, values },
            writes: writes.to_vec(),
        })
    }

    pub(super) fn evaluate(&self) -> Result<Proposal> {
        Ok(Proposal {
            api: 1,
            writes: self
                .writes
                .iter()
                .map(|w| w.evaluate(&self.selection.values))
                .collect::<Result<_>>()?,
        })
    }

    // Consume the request. A late, malformed or out-of-scope reply cannot partially
    // apply an edit, even if the command still exists under the same name.
    pub(super) fn finish(
        self,
        state: &AppState,
        dialog: Option<uuid::Uuid>,
        proposal: Proposal,
    ) -> Result<Action> {
        let snapshot = self.call.check(state, dialog)?;
        let allowed = authorized(&snapshot, &self.call)?;
        ensure!(
            proposal.api == 1 && proposal.writes.len() == allowed.len(),
            "invalid edit proposal"
        );
        let clip_id = self.call.target.context("no selection")?.clip;
        let bag = state
            .active_sequence()
            .and_then(|seq| seq.find_clip(clip_id))
            .context("missing clip")?
            .intrinsic_parameter_bag();
        let mut writes = Vec::with_capacity(allowed.len());
        for (rule, setting) in allowed.iter().zip(proposal.writes) {
            ensure!(
                setting.valid() && rule.field() == setting.field(),
                "invalid or out-of-scope write"
            );
            if let Write::Set(fixed) = rule {
                ensure!(*fixed == setting, "changed constant write");
            }
            let (path, value) = setting.property();
            writes.push(ParameterValueWrite::Value {
                parameter: bag.address_for_path(path).context("missing parameter")?,
                value,
            });
        }
        let action =
            clip_write_parameter_values_action(ClipWriteParameterValuesPayload { clip_id, writes });
        ensure!(
            app_state_action_enabled(&action, state),
            "edit no longer available"
        );
        Ok(action)
    }
}
