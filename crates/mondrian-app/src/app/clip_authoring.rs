//! Stable-identity authoring for properties owned directly by a Timeline Clip.
//!
//! Inspector, Viewer, Headless, scripting, and future Extension Adapters all use
//! this Module. It derives current Track placement, resolves persistent
//! parameters, prepares exact mutations, rejects stale/no-op requests before a
//! mutable candidate exists, and commits one Author Transaction per gesture.

use std::collections::HashSet;

use mondrian_core::automation::{AnimationParameterAddress, PropertyHost, PropertyMutation};
use mondrian_core::{BlendMode, ClipId, Color, MondrianError, Result};

use super::animation_authoring::ClipNumericCurveEdit;
use super::product_action::{
    ClipCurveEditPayload, ClipEditNumericCurvePayload, ClipWriteParameterValuesPayload,
};
use super::*;

use super::product_action::MAX_ATOMIC_PARAMETER_WRITES;

struct PreparedClipParameterWrites {
    sequence_id: SequenceId,
    mutations: Vec<PropertyMutation>,
}

impl AppState {
    pub(super) fn clip_enabled_write_would_change(
        &self,
        clip_id: ClipId,
        enabled: bool,
    ) -> Result<bool> {
        let (_, clip) = authorable_clip(self, clip_id, false, "clip_set_enabled")?;
        Ok(clip.is_disabled == enabled)
    }

    pub(super) fn set_clip_enabled_by_id(
        &mut self,
        clip_id: ClipId,
        enabled: bool,
    ) -> Result<bool> {
        if !self.clip_enabled_write_would_change(clip_id, enabled)? {
            return Ok(false);
        }
        let sequence_id = self
            .active_sequence_id()
            .ok_or_else(|| clip_authoring_error("clip_set_enabled", "no active Sequence"))?;
        self.commit_sequence_edit(sequence_id, "切换片段启用状态", |sequence| {
            let clip = sequence
                .find_clip_mut(clip_id)
                .ok_or_else(|| MondrianError::ClipNotFound { clip_id: clip_id.to_string() })?;
            clip.is_disabled = !enabled;
            Ok(())
        })?;
        Ok(true)
    }

    pub(super) fn clip_solid_color_write_would_change(
        &self,
        clip_id: ClipId,
        color: Color,
    ) -> Result<bool> {
        let (_, clip) = authorable_clip(self, clip_id, true, "clip_set_solid_color")?;
        let current = clip.content.solid_color().ok_or_else(|| {
            clip_authoring_error("clip_set_solid_color", "target is not a Solid Color Clip")
        })?;
        Ok(current != color)
    }

    pub(super) fn set_clip_solid_color_by_id(
        &mut self,
        clip_id: ClipId,
        color: Color,
    ) -> Result<bool> {
        if !self.clip_solid_color_write_would_change(clip_id, color)? {
            return Ok(false);
        }
        let sequence_id = self
            .active_sequence_id()
            .ok_or_else(|| clip_authoring_error("clip_set_solid_color", "no active Sequence"))?;
        self.commit_sequence_edit(sequence_id, "调整片段颜色", |sequence| {
            let clip = sequence
                .find_clip_mut(clip_id)
                .ok_or_else(|| MondrianError::ClipNotFound { clip_id: clip_id.to_string() })?;
            if !clip.set_solid_color(color)? {
                return Err(clip_authoring_error(
                    "clip_set_solid_color",
                    "Solid Color Clip already has the requested source color",
                ));
            }
            Ok(())
        })?;
        Ok(true)
    }

    pub(super) fn clip_blend_mode_write_would_change(
        &self,
        clip_id: ClipId,
        blend_mode: Option<BlendMode>,
    ) -> Result<bool> {
        let (_, clip) = authorable_clip(self, clip_id, true, "clip_set_blend_mode")?;
        Ok(clip.blend_mode != blend_mode)
    }

    pub(super) fn set_clip_blend_mode_by_id(
        &mut self,
        clip_id: ClipId,
        blend_mode: Option<BlendMode>,
    ) -> Result<bool> {
        if !self.clip_blend_mode_write_would_change(clip_id, blend_mode)? {
            return Ok(false);
        }
        let sequence_id = self
            .active_sequence_id()
            .ok_or_else(|| clip_authoring_error("clip_set_blend_mode", "no active Sequence"))?;
        self.commit_sequence_edit(sequence_id, "切换片段混合模式", |sequence| {
            let clip = sequence
                .find_clip_mut(clip_id)
                .ok_or_else(|| MondrianError::ClipNotFound { clip_id: clip_id.to_string() })?;
            clip.blend_mode = blend_mode;
            Ok(())
        })?;
        Ok(true)
    }

    pub(super) fn clip_parameter_writes_would_change(
        &self,
        batch: &[ClipWriteParameterValuesPayload],
    ) -> Result<bool> {
        Ok(!prepare_batch(self, batch)?.is_empty())
    }

    pub(super) fn write_clip_parameter_values(
        &mut self,
        batch: &[ClipWriteParameterValuesPayload],
    ) -> Result<bool> {
        let prepared = prepare_batch(self, batch)?;
        let Some((_, first)) = prepared.first() else {
            return Ok(false);
        };
        self.commit_sequence_edit(first.sequence_id, "调整片段属性", move |sequence| {
            for (clip_id, changes) in prepared {
                let clip = sequence
                    .find_clip_mut(clip_id)
                    .ok_or_else(|| MondrianError::ClipNotFound { clip_id: clip_id.to_string() })?;
                for mutation in changes.mutations {
                    clip.apply_property_mutation(mutation)?;
                }
            }
            Ok(())
        })?;
        Ok(true)
    }

    pub(super) fn clip_numeric_curve_payload_would_change(
        &self,
        payload: &ClipEditNumericCurvePayload,
    ) -> Result<bool> {
        self.clip_numeric_curve_edit_would_change(
            payload.clip_id,
            &payload.parameter,
            payload.channel_index,
            numeric_curve_edit_from_payload(&payload.edit)?,
        )
    }

    pub(super) fn edit_clip_numeric_curve_payload(
        &mut self,
        payload: ClipEditNumericCurvePayload,
    ) -> Result<super::animation_authoring::ClipNumericCurveEditOutcome> {
        let edit = numeric_curve_edit_from_payload(&payload.edit)?;
        self.edit_clip_numeric_curve(
            payload.clip_id,
            payload.parameter,
            payload.channel_index,
            edit,
        )
    }
}

// Validate all clips, including no-ops, before opening a history candidate.
// The bound covers the whole gesture, not each clip independently.
fn prepare_batch(
    state: &AppState,
    batch: &[ClipWriteParameterValuesPayload],
) -> Result<Vec<(ClipId, PreparedClipParameterWrites)>> {
    if batch.is_empty() || batch.len() > MAX_ATOMIC_PARAMETER_WRITES {
        return Err(clip_authoring_error(
            "clip_write_parameter_values",
            "invalid clip count",
        ));
    }
    let mut remaining = MAX_ATOMIC_PARAMETER_WRITES;
    let mut seen = HashSet::with_capacity(batch.len());
    let mut changes = Vec::new();
    for payload in batch {
        if !seen.insert(payload.clip_id) {
            return Err(clip_authoring_error(
                "clip_write_parameter_values",
                "duplicate clip",
            ));
        }
        remaining = remaining.checked_sub(payload.writes.len()).ok_or_else(|| {
            clip_authoring_error(
                "clip_write_parameter_values",
                format!("exceeds the {MAX_ATOMIC_PARAMETER_WRITES}-entry gesture limit"),
            )
        })?;
        let prepared = prepare_clip_parameter_writes(state, payload)?;
        if !prepared.mutations.is_empty() {
            changes.push((payload.clip_id, prepared));
        }
    }
    Ok(changes)
}

fn prepare_clip_parameter_writes(
    state: &AppState,
    payload: &ClipWriteParameterValuesPayload,
) -> Result<PreparedClipParameterWrites> {
    if payload.writes.is_empty() {
        return Err(clip_authoring_error(
            "clip_write_parameter_values",
            "parameter write set is empty",
        ));
    }
    let (sequence, clip) =
        authorable_clip(state, payload.clip_id, true, "clip_write_parameter_values")?;
    let sequence_id = sequence.id;
    let author_time = clip
        .clamped_visual_author_time(state.current_timeline_time()?.unwrap_or(sequence.playhead))?;
    let parameters = clip.intrinsic_parameter_bag();
    let mut seen = HashSet::<AnimationParameterAddress>::with_capacity(payload.writes.len());
    let mut mutations = Vec::with_capacity(payload.writes.len());
    for write in &payload.writes {
        let parameter = write.parameter();
        if !seen.insert(parameter.clone()) {
            return Err(clip_authoring_error(
                "clip_write_parameter_values",
                format!(
                    "duplicate parameter instance {} / {}",
                    parameter.animation_track_id, parameter.parameter_id
                ),
            ));
        }
        let write = state.resolve_resource_parameter_write(write)?;
        let mutation = parameters.prepare_parameter_write(&write, author_time)?;
        if let Some(mutation) = mutation {
            mutations.push(mutation);
        }
    }
    Ok(PreparedClipParameterWrites { sequence_id, mutations })
}

fn authorable_clip<'a>(
    state: &'a AppState,
    clip_id: ClipId,
    require_video: bool,
    step_id: &'static str,
) -> Result<(&'a Sequence, &'a Clip)> {
    let sequence = state
        .active_sequence()
        .ok_or_else(|| clip_authoring_error(step_id, "no active Sequence"))?;
    let Some(location) = sequence.clip_track_location(clip_id) else {
        return Err(MondrianError::ClipNotFound { clip_id: clip_id.to_string() });
    };
    if require_video && !location.is_video_track {
        return Err(clip_authoring_error(
            step_id,
            "visual Clip authoring requires a video Clip",
        ));
    }
    if location.is_locked {
        return Err(MondrianError::TrackLocked { track_id: location.track_id.to_string() });
    }
    let clip = sequence
        .find_clip(clip_id)
        .ok_or_else(|| MondrianError::ClipNotFound { clip_id: clip_id.to_string() })?;
    Ok((sequence, clip))
}

pub(super) fn numeric_curve_edit_from_payload(
    edit: &ClipCurveEditPayload,
) -> Result<ClipNumericCurveEdit> {
    match edit {
        ClipCurveEditPayload::TransformMany { keyframe_ids, time_delta, value_delta, steps } => {
            Ok(ClipNumericCurveEdit::TransformMany {
                keyframe_ids: keyframe_ids.clone(),
                time_delta: *time_delta,
                value_delta: *value_delta,
                steps: *steps,
            })
        }
        ClipCurveEditPayload::OffsetValuesMany { keyframe_ids, delta, steps } => {
            Ok(ClipNumericCurveEdit::OffsetValuesMany {
                keyframe_ids: keyframe_ids.clone(),
                delta: *delta,
                steps: *steps,
            })
        }
        ClipCurveEditPayload::ShiftMany { keyframe_ids, delta } => {
            Ok(ClipNumericCurveEdit::ShiftMany {
                keyframe_ids: keyframe_ids.clone(),
                delta: *delta,
            })
        }
        ClipCurveEditPayload::RemoveMany { keyframe_ids, retain_time } => {
            Ok(ClipNumericCurveEdit::RemoveMany {
                keyframe_ids: keyframe_ids.clone(),
                retain_time: *retain_time,
            })
        }
        ClipCurveEditPayload::EditHandle { keyframe_id, side, edit } => {
            Ok(ClipNumericCurveEdit::EditHandle {
                keyframe_id: *keyframe_id,
                side: *side,
                edit: *edit,
            })
        }
        ClipCurveEditPayload::Move { keyframe_id, time, value } => Ok(ClipNumericCurveEdit::Move {
            keyframe_id: *keyframe_id,
            time: *time,
            value: value.clone(),
        }),
        ClipCurveEditPayload::Upsert { keyframe_id, point } => {
            Ok(ClipNumericCurveEdit::Upsert { keyframe_id: *keyframe_id, point: point.clone() })
        }
        ClipCurveEditPayload::Remove { keyframe_id } => {
            Ok(ClipNumericCurveEdit::Remove { keyframe_id: *keyframe_id })
        }
        ClipCurveEditPayload::SetInterpolations { keyframe_ids, interpolation } => {
            Ok(ClipNumericCurveEdit::SetInterpolations {
                keyframe_ids: keyframe_ids.clone(),
                interpolation: *interpolation,
            })
        }
        ClipCurveEditPayload::SetInterpolation { keyframe_id, interpolation } => {
            Ok(ClipNumericCurveEdit::SetInterpolation {
                keyframe_id: *keyframe_id,
                interpolation: *interpolation,
            })
        }
    }
}

fn clip_authoring_error(step_id: &'static str, reason: impl Into<String>) -> MondrianError {
    MondrianError::WorkflowStepFailed { step_id: step_id.to_owned(), reason: reason.into() }
}
