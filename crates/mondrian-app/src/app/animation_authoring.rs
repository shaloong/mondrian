//! Stable-identity authoring for visual-owner numeric automation.
//!
//! UI Adapters submit exact typed insertion and move targets. This module resolves
//! the current property path and keyframe time from stable identities, prepares
//! the smallest exact mutation set, and commits it through one Author
//! Transaction. Widgets never replace an entire curve or infer author identity
//! from point order.

use super::{AppState, SelectedClipRef};
use mondrian_core::automation::{
    AnimatedProperty, AnimationChannelValue, AnimationParameterAddress, ChannelKeyframeEdit,
    ChannelValueOffset, InterpolationType, Keyframe, PropertyBag, PropertyHost, PropertyMutation,
    PropertyValueType,
};
use mondrian_core::{EffectId, KeyframeId, MondrianError, Result, TimeScale, TimelineTime};

const CURVE_QUANTIZATION_DENOMINATOR: u32 = 1_000_000;

/// Exact owner coordinates submitted by a product author adapter.
/// The existing Clip-prefixed codec is coordinate-only; the resolved owner
/// supplies its clock and legal time bounds.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClipCurveAuthorPoint {
    /// Absolute author time in the resolved owner domain.
    pub time: TimelineTime,
    /// Canonical scalar channel value; evaluation derives the native scalar type.
    pub value: AnimationChannelValue,
}

/// One stable-identity curve edit requested by a product Adapter.
#[derive(Debug, Clone, PartialEq)]
pub enum ClipNumericCurveEdit {
    /// Transform complete stable keys from one gesture origin in a single candidate.
    TransformMany {
        /// Nonempty unique complete key identities.
        keyframe_ids: Vec<KeyframeId>,
        /// Signed exact owner-time translation.
        time_delta: TimelineTime,
        /// Finite common displacement in author value units.
        value_delta: f64,
        /// Signed value increment count.
        steps: i8,
    },

    /// Offset complete stable keys with one common numeric displacement.
    OffsetValuesMany {
        /// Nonempty unique complete key identities.
        keyframe_ids: Vec<KeyframeId>,
        /// Finite increment in author value units.
        delta: f64,
        /// Signed increment count.
        steps: i8,
    },
    /// Translate complete stable keys together in their exact owner-time domain.
    ShiftMany {
        /// Nonempty unique complete canonical key identities.
        keyframe_ids: Vec<KeyframeId>,
        /// Signed exact owner-time translation.
        delta: TimelineTime,
    },
    /// Remove a unique nonempty key set in one author transaction.
    RemoveMany {
        /// Complete canonical key identities.
        keyframe_ids: Vec<KeyframeId>,
        /// Exact owner time whose original evaluation survives deletion of all keys.
        retain_time: TimelineTime,
    },
    /// Move an existing key without reconstructing untouched coordinates.
    Move {
        /// Stable identity of the existing complete key.
        keyframe_id: KeyframeId,
        /// Absolute owner time; absence retains the current exact time.
        time: Option<TimelineTime>,
        /// Canonical scalar author value; absence retains the current channel value.
        value: Option<AnimationChannelValue>,
    },
    /// Insert a key, or edit the key with the supplied stable identity.
    Upsert {
        /// Reserved or existing identity; `None` inserts at the
        /// requested time or updates the existing key already at that time.
        keyframe_id: Option<KeyframeId>,
        /// Exact owner time and typed author value.
        point: ClipCurveAuthorPoint,
    },
    /// Edit supplied exact coordinates of one canonical Bezier control.
    EditHandle {
        /// Stable identity of the owning key.
        keyframe_id: KeyframeId,
        /// Temporal side of the control being edited.
        side: mondrian_core::BezierHandleSide,
        /// Exact supplied coordinates; omitted axes retain current author values.
        edit: mondrian_core::ExactBezierHandleEdit,
    },
    /// Remove one existing key by stable identity.
    Remove { keyframe_id: KeyframeId },
    /// Set one preset on a complete stable key selection in one transaction.
    SetInterpolations {
        /// Nonempty unique complete key identities.
        keyframe_ids: Vec<KeyframeId>,
        /// Current-schema interpolation preset.
        interpolation: InterpolationType,
    },
    /// Change one complete key's interpolation using its stable identity.
    SetInterpolation {
        keyframe_id: KeyframeId,
        interpolation: InterpolationType,
    },
}

/// Result of one curve authoring request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClipNumericCurveEditOutcome {
    /// Whether an Author Transaction committed.
    pub changed: bool,
    /// Stable identity created, edited, or removed; the first supplied key for a batch.
    pub keyframe_id: KeyframeId,
}

#[derive(Debug)]
struct PreparedCurveEdit {
    mutations: Vec<PropertyMutation>,
    keyframe_id: KeyframeId,
}

impl AppState {
    /// Edit the canonical Sequence Transition bag. Its render span is not a
    /// bound on author key time; no UI display interval is accepted as authority.
    pub fn edit_video_transition_numeric_curve(
        &mut self,
        id: mondrian_core::VideoTransitionId,
        address: AnimationParameterAddress,
        edit: ClipNumericCurveEdit,
    ) -> Result<ClipNumericCurveEditOutcome> {
        let transition = super::video_transitions::editable_transition(self, id)?;
        let (edit, source_key) =
            complete_curve_targets(&transition.properties, &address, None, edit)?;
        let generation = self.project_author_generation();
        let keyframe_id = self.commit_active_sequence_edit("调整转场关键帧", |sequence| {
            let transition = sequence
                .video_transitions
                .iter_mut()
                .find(|transition| transition.id == id)
                .ok_or_else(|| curve_error("Transition curve owner is stale"))?;
            let prepared = prepare_resolved_curve_edit(
                &transition.properties,
                None,
                &address,
                None,
                edit,
                source_key,
            )?;
            for mutation in prepared.mutations {
                transition.properties.apply_mutation(mutation)?;
            }
            Ok(prepared.keyframe_id)
        })?;
        Ok(ClipNumericCurveEditOutcome {
            changed: self.project_author_generation() != generation,
            keyframe_id,
        })
    }

    pub fn video_transition_numeric_curve_edit_would_change(
        &self,
        id: mondrian_core::VideoTransitionId,
        address: &AnimationParameterAddress,
        edit: ClipNumericCurveEdit,
    ) -> Result<bool> {
        let transition = super::video_transitions::editable_transition(self, id)?;
        let (path, property) = transition
            .properties
            .property_by_address(address)
            .ok_or_else(|| curve_error("Transition curve parameter is stale"))?;
        Ok(
            !prepare_property_curve_edit(path, property, None, address, None, edit)?
                .mutations
                .is_empty(),
        )
    }

    /// Apply one exact numeric curve edit through stable author identities.
    ///
    /// The current property path and key time are resolved from the canonical
    /// Sequence snapshot. A stale or ambiguous identity fails before the Author
    /// Transaction begins. Existing interpolation, temporal flags, and
    /// Keyframe ID survive time/value edits.
    pub fn edit_clip_numeric_curve(
        &mut self,
        clip_id: mondrian_core::ClipId,
        address: AnimationParameterAddress,
        channel_index: usize,
        edit: ClipNumericCurveEdit,
    ) -> Result<ClipNumericCurveEditOutcome> {
        let (_, clip) = numeric_curve_target(self, clip_id)?;
        let (edit, source_key) = complete_curve_targets(
            &clip.intrinsic_parameter_bag(),
            &address,
            Some(channel_index),
            edit,
        )?;
        let generation = self.project_author_generation();
        let keyframe_id = self.commit_active_sequence_edit("调整关键帧", |sequence| {
            let clip = sequence
                .find_clip_mut(clip_id)
                .ok_or_else(|| MondrianError::ClipNotFound { clip_id: clip_id.to_string() })?;
            let prepared = prepare_resolved_curve_edit(
                &clip.intrinsic_parameter_bag(),
                Some(numeric_curve_owner_range(clip)?),
                &address,
                Some(channel_index),
                edit,
                source_key,
            )?;
            for mutation in prepared.mutations {
                clip.apply_property_mutation(mutation)?;
            }
            Ok(prepared.keyframe_id)
        })?;
        Ok(ClipNumericCurveEditOutcome {
            changed: self.project_author_generation() != generation,
            keyframe_id,
        })
    }

    /// Return whether one stable-identity numeric curve edit would commit.
    pub fn clip_numeric_curve_edit_would_change(
        &self,
        clip_id: mondrian_core::ClipId,
        address: &AnimationParameterAddress,
        channel_index: usize,
        edit: ClipNumericCurveEdit,
    ) -> Result<bool> {
        let (_, clip) = numeric_curve_target(self, clip_id)?;
        Ok(!prepare_curve_edit(
            &clip.intrinsic_parameter_bag(),
            clip,
            address,
            Some(channel_index),
            edit,
        )?
        .mutations
        .is_empty())
    }

    /// Edit one floating-point visual Effect curve through its stable instance address.
    pub fn edit_effect_numeric_curve(
        &mut self,
        clip_id: mondrian_core::ClipId,
        effect_id: EffectId,
        address: AnimationParameterAddress,
        edit: ClipNumericCurveEdit,
    ) -> Result<ClipNumericCurveEditOutcome> {
        let (_, clip) = numeric_curve_target(self, clip_id)?;
        let effect =
            clip.effects.iter().find(|effect| effect.id == effect_id).ok_or_else(|| {
                curve_error(format!(
                    "Effect {effect_id} does not belong to Clip {clip_id}"
                ))
            })?;
        let (edit, source_key) = complete_curve_targets(&effect.properties, &address, None, edit)?;
        let generation = self.project_author_generation();
        let keyframe_id = self.commit_active_sequence_edit("调整特效关键帧", |sequence| {
            let clip = sequence
                .find_clip_mut(clip_id)
                .ok_or_else(|| MondrianError::ClipNotFound { clip_id: clip_id.to_string() })?;
            let index =
                clip.effects.iter().position(|effect| effect.id == effect_id).ok_or_else(|| {
                    curve_error(format!(
                        "Effect {effect_id} does not belong to Clip {clip_id}"
                    ))
                })?;
            let prepared = prepare_resolved_curve_edit(
                &clip.effects[index].properties,
                Some(numeric_curve_owner_range(clip)?),
                &address,
                None,
                edit,
                source_key,
            )?;
            for mutation in prepared.mutations {
                clip.effects[index].apply_property_mutation(mutation)?;
            }
            Ok(prepared.keyframe_id)
        })?;
        Ok(ClipNumericCurveEditOutcome {
            changed: self.project_author_generation() != generation,
            keyframe_id,
        })
    }

    /// Return whether an Effect curve edit would commit, including lock and stale-ID checks.
    pub fn effect_numeric_curve_edit_would_change(
        &self,
        clip_id: mondrian_core::ClipId,
        effect_id: EffectId,
        address: &AnimationParameterAddress,
        edit: ClipNumericCurveEdit,
    ) -> Result<bool> {
        let (_, clip) = numeric_curve_target(self, clip_id)?;
        let effect =
            clip.effects.iter().find(|effect| effect.id == effect_id).ok_or_else(|| {
                curve_error(format!(
                    "Effect {effect_id} does not belong to Clip {clip_id}"
                ))
            })?;
        Ok(
            !prepare_curve_edit(&effect.properties, clip, address, None, edit)?
                .mutations
                .is_empty(),
        )
    }

    /// Whether an intrinsic property supports a complete current-time key.
    pub(crate) fn clip_current_key_toggle_available(
        &self,
        clip_id: mondrian_core::ClipId,
        address: &AnimationParameterAddress,
    ) -> bool {
        let Ok((_, clip)) = numeric_curve_target(self, clip_id) else {
            return false;
        };
        let bag = clip.intrinsic_parameter_bag();
        bag.property_by_address(address).is_some_and(|(_, property)| {
            property.descriptor.schema.is_animatable
                && property.channel_count() > 0
                && !property.descriptor.schema.allowed_interpolations.is_empty()
        })
    }

    /// Toggle the entire intrinsic key, preserving all declared channels and
    /// the evaluated value when the final key is removed.
    pub(crate) fn toggle_clip_current_key(
        &mut self,
        clip_id: mondrian_core::ClipId,
        address: AnimationParameterAddress,
    ) -> Result<()> {
        let (_, clip) = numeric_curve_target(self, clip_id)?;
        if !self.clip_current_key_toggle_available(clip_id, &address) {
            return Err(curve_error("Clip parameter is stale or not animatable"));
        }
        let sequence = self.active_sequence().ok_or_else(|| curve_error("no active Sequence"))?;
        let time = clip.clamped_visual_author_time(
            self.current_timeline_time()?.unwrap_or(sequence.playhead),
        )?;
        let bag = clip.intrinsic_parameter_bag();
        let (path, property) = bag
            .property_by_address(&address)
            .ok_or_else(|| curve_error("Clip parameter is stale"))?;
        let mutation = if !property.is_enabled() && property.is_animated() {
            PropertyMutation::EnableAnimation { path: path.to_owned(), time }
        } else {
            current_key_toggle_mutation(path, property, time)?
        };
        self.commit_active_sequence_edit("切换片段关键帧", |sequence| {
            let clip = sequence
                .find_clip_mut(clip_id)
                .ok_or_else(|| MondrianError::ClipNotFound { clip_id: clip_id.to_string() })?;
            clip.apply_property_mutation(mutation)?;
            Ok(())
        })?;
        self.set_active_animation_property(clip_id, address);
        Ok(())
    }

    /// Whether the current exact Effect key can be toggled without changing author state.
    pub fn effect_current_key_toggle_available(
        &self,
        clip_id: mondrian_core::ClipId,
        effect_id: EffectId,
        address: &AnimationParameterAddress,
    ) -> bool {
        let Ok((_, clip)) = numeric_curve_target(self, clip_id) else {
            return false;
        };
        let Some(effect) = clip.effects.iter().find(|effect| effect.id == effect_id) else {
            return false;
        };
        let Some((_, property)) = effect.properties.property_by_address(address) else {
            return false;
        };
        property.descriptor.schema.is_animatable
            && property.channel_count() == 1
            && matches!(
                property.value_type(),
                PropertyValueType::Float | PropertyValueType::Double | PropertyValueType::Int
            )
            && property.descriptor.schema.numeric.is_some()
            && !property.descriptor.schema.allowed_interpolations.is_empty()
    }

    /// Toggle a key at the exact current Clip-local time, preserving its evaluated value.
    pub fn toggle_effect_current_key(
        &mut self,
        clip_id: mondrian_core::ClipId,
        effect_id: EffectId,
        address: AnimationParameterAddress,
    ) -> Result<bool> {
        let (selection, clip) = numeric_curve_target(self, clip_id)?;
        let sequence = self.active_sequence().ok_or_else(|| curve_error("no active Sequence"))?;
        let sequence_id = sequence.id;
        let time = clip.clamped_visual_author_time(
            self.current_timeline_time()?.unwrap_or(sequence.playhead),
        )?;
        let effect =
            clip.effects.iter().find(|effect| effect.id == effect_id).ok_or_else(|| {
                curve_error(format!(
                    "Effect {effect_id} does not belong to Clip {clip_id}"
                ))
            })?;
        let (path, property) =
            effect.properties.property_by_address(&address).ok_or_else(|| {
                curve_error(format!(
                    "parameter {} is stale or not owned by Effect {effect_id}",
                    address.parameter_id
                ))
            })?;
        if !property.descriptor.schema.is_animatable
            || property.channel_count() != 1
            || !matches!(
                property.value_type(),
                PropertyValueType::Float | PropertyValueType::Double | PropertyValueType::Int
            )
            || property.descriptor.schema.numeric.is_none()
        {
            return Err(curve_error(
                "Effect parameter is not an animatable numeric scalar",
            ));
        }
        let mutation = current_key_toggle_mutation(path, property, time)?;
        self.commit_sequence_edit(sequence_id, "切换特效关键帧", |sequence| {
            let clip = sequence
                .find_clip_mut(selection.clip_id)
                .ok_or_else(|| MondrianError::ClipNotFound { clip_id: clip_id.to_string() })?;
            let effect =
                clip.effects.iter_mut().find(|effect| effect.id == effect_id).ok_or_else(|| {
                    curve_error(format!(
                        "Effect {effect_id} does not belong to Clip {clip_id}"
                    ))
                })?;
            effect.apply_property_mutation(mutation)?;
            Ok(sequence.id)
        })?;
        self.set_active_animation_property(clip_id, address);
        Ok(true)
    }
}

/// Toggle the logical key groups at the exact current owner time.
pub(super) fn current_key_toggle_mutation(
    path: &str,
    property: &AnimatedProperty,
    time: TimelineTime,
) -> Result<PropertyMutation> {
    let keyframe_ids: std::collections::HashSet<_> = property
        .channels()
        .iter()
        .filter_map(|channel| channel.keyframe_at(time).map(|key| key.id))
        .collect();
    Ok(if !keyframe_ids.is_empty() {
        PropertyMutation::RemoveKeyframeGroups {
            path: path.to_owned(),
            keyframe_ids: keyframe_ids.into_iter().collect(),
            retain_time: time,
        }
    } else {
        PropertyMutation::SetKeyframe {
            path: path.to_owned(),
            keyframe: Keyframe::from_preset(
                time,
                property.evaluate(time),
                property.default_interpolation()?,
            ),
        }
    })
}

fn numeric_curve_target(
    state: &AppState,
    clip_id: mondrian_core::ClipId,
) -> Result<(SelectedClipRef, &mondrian_timeline::Clip)> {
    let sequence = state.active_sequence().ok_or_else(|| curve_error("no active Sequence"))?;
    let Some(location) = sequence.clip_track_location(clip_id) else {
        return Err(MondrianError::ClipNotFound { clip_id: clip_id.to_string() });
    };
    if !location.is_video_track {
        return Err(curve_error("visual Clip automation requires a video Clip"));
    }
    if location.is_locked {
        return Err(MondrianError::TrackLocked { track_id: location.track_id.to_string() });
    }
    let clip = sequence
        .find_clip(clip_id)
        .ok_or_else(|| MondrianError::ClipNotFound { clip_id: clip_id.to_string() })?;
    Ok((
        SelectedClipRef {
            track_id: location.track_id,
            is_video_track: location.is_video_track,
            clip_id,
        },
        clip,
    ))
}

// Resolve identity and omitted axes against the current author state before
// deriving an absolute gesture candidate from its original geometry.
fn complete_curve_targets(
    properties: &PropertyBag,
    address: &AnimationParameterAddress,
    channel: Option<usize>,
    edit: ClipNumericCurveEdit,
) -> Result<(
    ClipNumericCurveEdit,
    Option<Keyframe<AnimationChannelValue>>,
)> {
    let (_, property) = properties
        .property_by_address(address)
        .ok_or_else(|| curve_error("curve parameter is not owned by this target"))?;
    let channel_index = validate_numeric_curve_property(property, address, channel)?;
    match edit {
        ClipNumericCurveEdit::EditHandle { keyframe_id, side, edit } => {
            let handle = property
                .channel_keyframe_handle(channel_index, keyframe_id, side)
                .ok_or_else(|| curve_error("Bezier owner or temporal side is stale"))?;
            if edit.time_offset.is_none() && edit.value_offset.is_none() {
                return Err(curve_error("Bezier edit has no coordinates"));
            }
            Ok((
                ClipNumericCurveEdit::EditHandle {
                    keyframe_id,
                    side,
                    edit: mondrian_core::ExactBezierHandleEdit {
                        time_offset: Some(edit.time_offset.unwrap_or(handle.time_offset)),
                        value_offset: Some(edit.value_offset.unwrap_or(handle.value_offset)),
                    },
                },
                None,
            ))
        }
        ClipNumericCurveEdit::Move { keyframe_id, time, value } => {
            let author_key = property
                .channel(channel_index)
                .and_then(|channel| {
                    channel.keyframes().iter().find(|candidate| candidate.id == keyframe_id)
                })
                .cloned()
                .ok_or_else(|| curve_error("canonical channel key is missing"))?;
            Ok((
                ClipNumericCurveEdit::Move {
                    keyframe_id,
                    time: Some(time.unwrap_or(author_key.time)),
                    value: Some(value.unwrap_or_else(|| author_key.value.clone())),
                },
                Some(author_key),
            ))
        }
        ClipNumericCurveEdit::Upsert { keyframe_id: None, point } => {
            let time = point.time;
            Ok((
                ClipNumericCurveEdit::Upsert {
                    keyframe_id: property
                        .channel(channel_index)
                        .and_then(|channel| channel.keyframe_at(time))
                        .map(|key| key.id),
                    point,
                },
                None,
            ))
        }
        edit => Ok((edit, None)),
    }
}

// A valid current key may have been inserted after the gesture began. Carry its
// author metadata into the origin candidate at the requested final position.
fn prepare_resolved_curve_edit(
    properties: &PropertyBag,
    bounds: Option<mondrian_core::TimelineTimeRange>,
    address: &AnimationParameterAddress,
    channel: Option<usize>,
    edit: ClipNumericCurveEdit,
    source_key: Option<Keyframe<AnimationChannelValue>>,
) -> Result<PreparedCurveEdit> {
    if let ClipNumericCurveEdit::Move { keyframe_id, time: Some(time), value: Some(value) } = &edit
        && let Some(mut key) = source_key
        && key.id == *keyframe_id
    {
        let (path, property) = properties
            .property_by_address(address)
            .ok_or_else(|| curve_error("curve parameter is not owned by this target"))?;
        let channel_index = validate_numeric_curve_property(property, address, channel)?;
        if let Some(range) = bounds
            && (*time < range.start || *time > range.end()?)
        {
            return Err(curve_error("curve move time is outside the owner interval"));
        }
        // Existing gesture keys retain origin controls; a late inserted key
        // carries its current metadata because the origin has no such key.
        key = property
            .channel(channel_index)
            .and_then(|channel| {
                channel.keyframes().iter().find(|original| original.id == *keyframe_id)
            })
            .cloned()
            .unwrap_or(key);
        key.time = *time;
        key.value = value.clone();
        return prepare_channel_key_position_edit(property, path, channel_index, key);
    }
    let (path, property) = properties
        .property_by_address(address)
        .ok_or_else(|| curve_error("curve parameter is not owned by this target"))?;
    prepare_property_curve_edit(path, property, bounds, address, channel, edit)
}

fn prepare_channel_key_position_edit(
    property: &AnimatedProperty,
    path: &str,
    channel_index: usize,
    keyframe: Keyframe<AnimationChannelValue>,
) -> Result<PreparedCurveEdit> {
    let keyframe_id = keyframe.id;
    prepare_channel_curve_command(
        property,
        path,
        channel_index,
        ChannelKeyframeEdit::SetKey { keyframe },
        keyframe_id,
        None,
    )
}

fn numeric_curve_owner_range(
    clip: &mondrian_timeline::Clip,
) -> Result<mondrian_core::TimelineTimeRange> {
    mondrian_core::TimelineTimeRange::new(
        clip.clip_time_in,
        clip.clip_time_out()?.checked_sub(clip.clip_time_in)?,
    )
    .map_err(Into::into)
}

fn prepare_curve_edit(
    properties: &PropertyBag,
    clip: &mondrian_timeline::Clip,
    address: &AnimationParameterAddress,
    channel: Option<usize>,
    edit: ClipNumericCurveEdit,
) -> Result<PreparedCurveEdit> {
    let (path, property) = properties.property_by_address(address).ok_or_else(|| {
        curve_error(format!(
            "animation parameter {} / {} is not owned by Clip {}",
            address.animation_track_id, address.parameter_id, clip.id
        ))
    })?;
    let range = numeric_curve_owner_range(clip)?;
    prepare_property_curve_edit(path, property, Some(range), address, channel, edit)
}

/// Derive display author state through the same preparation used by visual author commands.
pub(crate) fn preview_numeric_curve_edit(
    property: &mondrian_core::automation::AnimatedProperty,
    bounds: Option<mondrian_core::TimelineTimeRange>,
    channel_index: usize,
    edit: &crate::app::product_action::ClipCurveEditPayload,
) -> Result<mondrian_core::automation::AnimatedProperty> {
    property.validate()?;
    let edit = super::clip_authoring::numeric_curve_edit_from_payload(edit)?;
    let prepared = prepare_property_curve_edit(
        &property.descriptor.path,
        property,
        bounds,
        &property.address(),
        Some(channel_index),
        edit,
    )?;
    let mut candidate = property.clone();
    for mutation in prepared.mutations {
        candidate.apply_mutation(mutation)?;
    }
    candidate.validate()?;
    Ok(candidate)
}

fn validate_numeric_curve_property(
    property: &AnimatedProperty,
    address: &AnimationParameterAddress,
    channel: Option<usize>,
) -> Result<usize> {
    let channel_index = channel.unwrap_or(0);
    if (channel.is_none() && property.channel_count() != 1)
        || property.numeric_curve_contract(channel_index).is_none()
    {
        return Err(curve_error(format!(
            "parameter {} has no editable numeric curve for channel {channel_index}",
            address.parameter_id
        )));
    }
    Ok(channel_index)
}

fn validate_curve_group_times(
    property: &AnimatedProperty,
    channel_index: usize,
    ids: &[KeyframeId],
    range: Option<mondrian_core::TimelineTimeRange>,
) -> Result<()> {
    let Some(range) = range else {
        return Ok(());
    };
    let end = range.end()?;
    let identities = ids.iter().copied().collect::<std::collections::HashSet<_>>();
    if property.channels()[channel_index]
        .keyframes()
        .iter()
        .filter(|key| identities.contains(&key.id))
        .any(|key| key.time < range.start || key.time > end)
    {
        return Err(curve_error("transformed key is outside the owner interval"));
    }
    Ok(())
}

fn prepare_channel_curve_command(
    property: &AnimatedProperty,
    path: &str,
    channel_index: usize,
    edit: ChannelKeyframeEdit,
    keyframe_id: KeyframeId,
    bounds: Option<mondrian_core::TimelineTimeRange>,
) -> Result<PreparedCurveEdit> {
    let mut candidate = property.clone();
    candidate.edit_channel_keyframes(channel_index, edit.clone())?;
    if let ChannelKeyframeEdit::Translate { keyframe_ids, time_delta, .. } = &edit
        && !time_delta.is_zero()
    {
        validate_curve_group_times(&candidate, channel_index, keyframe_ids, bounds)?;
    }
    let mutations = if candidate == *property {
        Vec::new()
    } else {
        vec![PropertyMutation::EditChannelKeyframes { path: path.to_owned(), channel_index, edit }]
    };
    Ok(PreparedCurveEdit { mutations, keyframe_id })
}

fn prepare_property_curve_edit(
    path: &str,
    property: &AnimatedProperty,
    range: Option<mondrian_core::TimelineTimeRange>,
    address: &AnimationParameterAddress,
    channel: Option<usize>,
    edit: ClipNumericCurveEdit,
) -> Result<PreparedCurveEdit> {
    let channel_index = validate_numeric_curve_property(property, address, channel)?;
    let channel_keys = property.channels()[channel_index].keyframes();
    let key_by_id = |id| {
        channel_keys
            .iter()
            .find(|key| key.id == id)
            .ok_or_else(|| curve_error("canonical channel key is stale"))
    };
    let prepare = |ids: &[KeyframeId], edit: ChannelKeyframeEdit| {
        let keyframe_id =
            ids.first().copied().ok_or_else(|| curve_error("key selection is empty"))?;
        prepare_channel_curve_command(property, path, channel_index, edit, keyframe_id, range)
    };
    let check_time = |time| {
        if let Some(range) = range
            && (time < range.start || time > range.end()?)
        {
            return Err(curve_error("curve time is outside the owner interval"));
        }
        Ok(())
    };
    match edit {
        ClipNumericCurveEdit::TransformMany { keyframe_ids, time_delta, value_delta, steps } => {
            prepare(
                &keyframe_ids,
                ChannelKeyframeEdit::Translate {
                    keyframe_ids: keyframe_ids.clone(),
                    time_delta,
                    value_offset: Some(ChannelValueOffset { delta: value_delta, steps }),
                },
            )
        }
        ClipNumericCurveEdit::OffsetValuesMany { keyframe_ids, delta, steps } => prepare(
            &keyframe_ids,
            ChannelKeyframeEdit::Translate {
                keyframe_ids: keyframe_ids.clone(),
                time_delta: TimelineTime::ZERO,
                value_offset: Some(ChannelValueOffset { delta, steps }),
            },
        ),
        ClipNumericCurveEdit::ShiftMany { keyframe_ids, delta } => prepare(
            &keyframe_ids,
            ChannelKeyframeEdit::Translate {
                keyframe_ids: keyframe_ids.clone(),
                time_delta: delta,
                value_offset: None,
            },
        ),
        ClipNumericCurveEdit::RemoveMany { keyframe_ids, retain_time } => {
            check_time(retain_time)?;
            prepare(
                &keyframe_ids,
                ChannelKeyframeEdit::Remove { keyframe_ids: keyframe_ids.clone(), retain_time },
            )
        }
        ClipNumericCurveEdit::Remove { keyframe_id } => {
            let key = key_by_id(keyframe_id)?;
            prepare(
                &[keyframe_id],
                ChannelKeyframeEdit::Remove {
                    keyframe_ids: vec![keyframe_id],
                    retain_time: key.time,
                },
            )
        }
        ClipNumericCurveEdit::SetInterpolation { keyframe_id, interpolation } => prepare(
            &[keyframe_id],
            ChannelKeyframeEdit::Interpolation { keyframe_ids: vec![keyframe_id], interpolation },
        ),
        ClipNumericCurveEdit::SetInterpolations { keyframe_ids, interpolation } => prepare(
            &keyframe_ids,
            ChannelKeyframeEdit::Interpolation {
                keyframe_ids: keyframe_ids.clone(),
                interpolation,
            },
        ),
        ClipNumericCurveEdit::EditHandle { keyframe_id, side, edit } => {
            let key = key_by_id(keyframe_id)?;
            let original = property
                .channel_keyframe_handle(channel_index, keyframe_id, side)
                .ok_or_else(|| curve_error("Bezier handle has no editable segment"))?;
            if edit.time_offset.is_none() && edit.value_offset.is_none() {
                return Err(curve_error("Bezier edit has no coordinates"));
            }
            let handle = mondrian_core::ExactBezierHandle {
                time_offset: edit.time_offset.unwrap_or(original.time_offset),
                value_offset: edit.value_offset.unwrap_or(original.value_offset),
            };
            if handle == original {
                return Ok(PreparedCurveEdit { mutations: Vec::new(), keyframe_id });
            }
            let (interp_in, interp_out) = match side {
                mondrian_core::BezierHandleSide::Incoming => (
                    mondrian_core::KeyframeInterpolation::Bezier(handle),
                    key.interp_out,
                ),
                mondrian_core::BezierHandleSide::Outgoing => (
                    key.interp_in,
                    mondrian_core::KeyframeInterpolation::Bezier(handle),
                ),
            };
            let mutation = PropertyMutation::UpdateChannelKeyframeHandles {
                path: path.to_owned(),
                time: key.time,
                channel_index,
                interp_in,
                interp_out,
            };
            let mut candidate = property.clone();
            candidate.apply_mutation(mutation.clone())?;
            let mutations = if candidate == *property {
                Vec::new()
            } else {
                vec![mutation]
            };
            Ok(PreparedCurveEdit { mutations, keyframe_id })
        }
        ClipNumericCurveEdit::Move { keyframe_id, time, value } => {
            let mut keyframe = key_by_id(keyframe_id)?.clone();
            if let Some(time) = time {
                check_time(time)?;
                keyframe.time = time;
            }
            if let Some(value) = value {
                keyframe.value = value;
            }
            prepare_channel_key_position_edit(property, path, channel_index, keyframe)
        }
        ClipNumericCurveEdit::Upsert { keyframe_id, point } => {
            check_time(point.time)?;
            let channel = &property.channels()[channel_index];
            let existing = if let Some(id) = keyframe_id {
                channel.keyframes().iter().find(|key| key.id == id)
            } else {
                channel.keyframe_at(point.time)
            };
            let mut keyframe = if let Some(existing) = existing {
                existing.clone()
            } else {
                let mut new = Keyframe::from_preset(
                    point.time,
                    point.value.clone(),
                    property.default_interpolation()?,
                );
                if let Some(id) = keyframe_id {
                    new.id = id;
                }
                new
            };
            keyframe.time = point.time;
            keyframe.value = point.value;
            prepare_channel_key_position_edit(property, path, channel_index, keyframe)
        }
    }
}

/// Map a changed viewport time through the canonical owner interval.
pub(crate) fn numeric_curve_author_time(
    range: mondrian_core::TimelineTimeRange,
    ratio: f64,
) -> Result<TimelineTime> {
    if !ratio.is_finite() || !(0.0..=1.0).contains(&ratio) {
        return Err(curve_error("invalid viewport time coordinate"));
    }
    let ratio = TimelineTime::from_f64_quantized(ratio, CURVE_QUANTIZATION_DENOMINATOR)?;
    let scale = TimeScale::try_from(ratio)?;
    range
        .start
        .checked_add(range.duration.checked_scale(scale)?)
        .map_err(Into::into)
}

/// Lower an absolute UI value to the canonical scalar channel author kind.
pub(crate) fn numeric_curve_author_value(
    property: &mondrian_core::automation::AnimatedProperty,
    value: f64,
) -> Result<AnimationChannelValue> {
    curve_value(property.value_type(), value)
}

fn curve_value(value_type: PropertyValueType, value: f64) -> Result<AnimationChannelValue> {
    if !value.is_finite() {
        return Err(curve_error(
            "curve value mapping produced a non-finite number",
        ));
    }
    match value_type {
        PropertyValueType::Float
        | PropertyValueType::Double
        | PropertyValueType::Vec2
        | PropertyValueType::Vec3
        | PropertyValueType::Vec4
        | PropertyValueType::DoubleVec2
        | PropertyValueType::DoubleVec3 => Ok(AnimationChannelValue::Number(value)),
        PropertyValueType::Int if value.round().abs() <= 9_007_199_254_740_992.0 => {
            Ok(AnimationChannelValue::Integer(value.round() as i64))
        }
        _ => Err(curve_error(
            "curve value mapping requires an exactly representable numeric value",
        )),
    }
}

fn curve_error(reason: impl Into<String>) -> MondrianError {
    MondrianError::WorkflowStepFailed {
        step_id: "edit_clip_numeric_curve".to_owned(),
        reason: reason.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_core::automation::PropertyValue;
    use mondrian_core::automation::{
        ExactBezierHandle, KeyframeInterpolation, KeyframeTemporalFlags, ParameterInterpolation,
        PropertyHost,
    };
    use mondrian_core::{AssetId, Rational};
    use mondrian_effects::{EffectNodeExt, EffectType};
    use mondrian_timeline::clip::Transform2D;
    use mondrian_timeline::{Clip, Sequence};

    #[test]
    fn batch_key_removal_product_action_is_atomic_and_one_reversible_edit() {
        use super::super::product_action::{ClipCurveEditPayload, ClipEditNumericCurvePayload};
        use super::super::ui_actions::clip_edit_numeric_curve_action;
        for preset in [
            InterpolationType::AutoBezier,
            InterpolationType::ContinuousBezier,
        ] {
            let mut sequence = Sequence::new("Batch keys");
            let time_base = sequence.time_base();
            let clip =
                Clip::new_basic_title("Batch", "Arial", TimelineTime::ZERO, tt(20, time_base))
                    .expect("title");
            let selection = SelectedClipRef {
                clip_id: clip.id,
                track_id: sequence.video_tracks[0].id,
                is_video_track: true,
            };
            sequence.video_tracks[0].add_clip(clip).expect("place");
            let mut state = AppState::new();
            state.test_set_sequence(Some(sequence));
            let mut ids = Vec::new();
            for (frame, value) in [(0, 0.1), (5, 0.7), (10, 0.4), (15, 0.9), (20, 0.2)] {
                let key = Keyframe::from_preset(
                    tt(frame, time_base),
                    PropertyValue::Float(value),
                    preset,
                );
                ids.push(key.id);
                state
                    .mutate_clip_property(
                        selection,
                        PropertyMutation::SetKeyframe {
                            path: Transform2D::OPACITY_PATH.into(),
                            keyframe: key,
                        },
                        "seed",
                    )
                    .expect("seed");
            }
            let address = opacity_address(&state, selection);
            state.set_animation_keyframe_selection(
                ids.iter()
                    .map(|id| super::super::AnimationKeyframeSelection {
                        property: super::super::AnimationPropertySelection {
                            owner: crate::app::AnimationOwner::Clip(selection.clip_id),
                            property: address.clone(),
                        },
                        keyframe_id: *id,
                    })
                    .collect(),
            );
            let selected = |state: &AppState| {
                state
                    .selected_animation_keyframes_for_clip(selection.clip_id)
                    .into_iter()
                    .map(|key| key.keyframe_id)
                    .collect::<std::collections::HashSet<_>>()
            };
            let original = state.active_sequence().expect("origin").clone();
            let history = state.authoring_history().expect("history").diagnostics();
            let generation = state.project_author_generation();
            let action = |keyframe_ids| {
                clip_edit_numeric_curve_action(ClipEditNumericCurvePayload {
                    channel_index: 0,
                    clip_id: selection.clip_id,
                    parameter: address.clone(),
                    edit: ClipCurveEditPayload::RemoveMany {
                        keyframe_ids,
                        retain_time: tt(7, time_base),
                    },
                })
            };
            for invalid in [
                vec![],
                vec![ids[1], ids[1]],
                vec![ids[1], KeyframeId::new()],
            ] {
                state.dispatch_action(action(invalid)).expect_err("reject batch");
                assert!(state
                    .active_sequence()
                    .expect("unchanged")
                    .author_state_eq_ignoring_revision(&original));
                assert_eq!(state.project_author_generation(), generation);
                assert_eq!(
                    selected(&state),
                    ids.iter().copied().collect(),
                    "invalid selection cannot alter current selection"
                );
                assert_eq!(
                    state.authoring_history().expect("unchanged history").diagnostics(),
                    history
                );
            }
            state
                .dispatch_action(action(vec![ids[3], ids[1]]))
                .expect("remove selected keys");
            let changed = state.active_sequence().expect("changed").clone();
            let bag = state.clip_snapshot(selection).expect("clip").property_bag().expect("bag");
            let property = bag.property(Transform2D::OPACITY_PATH).expect("opacity");
            assert_eq!(
                property
                    .channel(0)
                    .expect("channel")
                    .keyframes()
                    .iter()
                    .map(|key| key.id)
                    .collect::<Vec<_>>(),
                [ids[0], ids[2], ids[4]]
            );
            property.validate().expect("constraints");
            assert_eq!(
                selected(&state),
                [ids[0], ids[2], ids[4]].into_iter().collect(),
                "only surviving author keys may stay selected"
            );
            let directory = tempfile::tempdir().expect("archives");
            let changed_path = directory.path().join("批量删除🙂.mdp");
            state.save_project_file_as(changed_path.clone()).expect("save batch");
            let mut reopened = AppState::new();
            reopened.open_project_file(changed_path).expect("fresh batch reopen");
            assert!(reopened
                .active_sequence()
                .expect("saved batch")
                .author_state_eq_ignoring_revision(&changed));
            assert!(!reopened.can_undo_action() && !reopened.can_redo_action());
            drop(reopened);

            assert!(state.undo_timeline().expect("one undo"));
            assert!(state
                .active_sequence()
                .expect("origin after undo")
                .author_state_eq_ignoring_revision(&original));
            let undone_path = directory.path().join("批量撤销🙂.mdp");
            state.save_project_file_as(undone_path.clone()).expect("save undo");
            let mut reopened = AppState::new();
            reopened.open_project_file(undone_path).expect("fresh undone reopen");
            assert!(reopened
                .active_sequence()
                .expect("saved origin")
                .author_state_eq_ignoring_revision(&original));
            assert!(!reopened.can_undo_action() && !reopened.can_redo_action());
            drop(reopened);
            assert!(state.redo_timeline().expect("one redo"));
            assert!(state
                .active_sequence()
                .expect("changed after redo")
                .author_state_eq_ignoring_revision(&changed));
            let retained = state
                .clip_snapshot(selection)
                .expect("clip")
                .property_bag()
                .expect("bag")
                .property(Transform2D::OPACITY_PATH)
                .expect("property")
                .evaluate(tt(7, time_base));
            state
                .dispatch_action(action(vec![ids[0], ids[2], ids[4]]))
                .expect("remove every surviving key");
            let cleared = state.active_sequence().expect("cleared").clone();
            let bag = state.clip_snapshot(selection).expect("clip").property_bag().expect("bag");
            let property = bag.property(Transform2D::OPACITY_PATH).expect("property");
            assert!(property.channel(0).expect("channel").keyframes().is_empty());
            assert_eq!(property.evaluate(TimelineTime::ZERO), retained);
            assert!(selected(&state).is_empty());
            let path = directory.path().join("清空后保留求值🙂.mdp");
            state.save_project_file_as(path.clone()).expect("save unkeyed");
            let mut reopened = AppState::new();
            reopened.open_project_file(path).expect("fresh unkeyed reopen");
            assert!(reopened
                .active_sequence()
                .expect("saved unkeyed")
                .author_state_eq_ignoring_revision(&cleared));
            assert!(!reopened.can_undo_action() && !reopened.can_redo_action());
            drop(reopened);
            assert!(state.undo_timeline().expect("one undo all-delete"));
            assert!(state
                .active_sequence()
                .expect("restore constrained keys")
                .author_state_eq_ignoring_revision(&changed));
            assert!(state.redo_timeline().expect("one redo all-delete"));
            assert!(state
                .active_sequence()
                .expect("restore retained value")
                .author_state_eq_ignoring_revision(&cleared));
        }
    }

    #[test]
    fn exact_curve_insert_codec_preserves_values_outside_soft_and_rejects_invalid_requests() {
        use crate::app::product_action::ClipCurveEditPayload;
        use mondrian_core::automation::{
            AnimatedProperty, ParameterInvalidValuePolicy, ParameterNumericContract,
            ParameterNumericRange, ParameterUnit, PropertyDescriptor,
        };
        let range = mondrian_core::TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::ONE)
            .expect("owner range");
        for (default, value, author_value, invalid) in [
            (
                PropertyValue::Double(0.5),
                PropertyValue::Double(1.5000000000000002),
                AnimationChannelValue::Number(1.5000000000000002),
                AnimationChannelValue::Number(3.0),
            ),
            (
                PropertyValue::Float(0.5),
                PropertyValue::Float(1.5),
                AnimationChannelValue::Number(1.5),
                AnimationChannelValue::Number(3.0),
            ),
            (
                PropertyValue::Int(1),
                PropertyValue::Int(2),
                AnimationChannelValue::Integer(2),
                AnimationChannelValue::Integer(3),
            ),
        ] {
            let mut numeric = ParameterNumericContract::closed(
                0.0,
                2.0,
                None,
                ParameterInvalidValuePolicy::Reject,
            )
            .expect("hard contract");
            numeric.soft_range = ParameterNumericRange::new(0.0, 1.0).expect("soft view");
            let property = AnimatedProperty::from_descriptor(
                PropertyDescriptor::new("test.author.value", "Value", default)
                    .with_animatable(true)
                    .with_numeric_contract(ParameterUnit::Unitless, numeric),
            );
            let original = property.clone();
            let id = KeyframeId::new();
            let time = TimelineTime::new(1, 7).expect("free exact time");
            let payload = ClipCurveEditPayload::Upsert {
                keyframe_id: Some(id),
                point: ClipCurveAuthorPoint { time, value: author_value.clone() },
            };
            let decoded: ClipCurveEditPayload =
                serde_json::from_value(serde_json::to_value(&payload).expect("encode"))
                    .expect("decode exact coordinates");
            assert_eq!(decoded, payload);
            let preview = preview_numeric_curve_edit(&property, Some(range), 0, &decoded)
                .expect("legal absolute value beyond soft view");
            let key = preview.keyframe_by_id(id).expect("reserved stable key");
            assert_eq!(key.time, time);
            assert_eq!(key.value, value);
            assert_eq!(preview.evaluate(time), value);
            assert!(preview_numeric_curve_edit(
                &property,
                Some(range),
                0,
                &ClipCurveEditPayload::Upsert {
                    keyframe_id: None,
                    point: ClipCurveAuthorPoint { time, value: invalid }
                }
            )
            .is_err());
            assert!(preview_numeric_curve_edit(
                &property,
                Some(range),
                0,
                &ClipCurveEditPayload::Upsert {
                    keyframe_id: None,
                    point: ClipCurveAuthorPoint {
                        time: TimelineTime::new(2, 1).expect("outside"),
                        value: author_value
                    }
                }
            )
            .is_err());
            assert_eq!(
                property, original,
                "invalid requests never mutate the author source"
            );
        }
        assert!(serde_json::from_value::<ClipCurveEditPayload>(serde_json::json!({"kind":"upsert", "keyframe_id":null, "point":{"time_ratio":0.5,"value_ratio":0.5}})).is_err(), "alpha has no obsolete normalized action parser");
    }

    #[test]
    fn exact_curve_insert_does_not_require_a_numeric_editor_range() {
        use crate::app::product_action::ClipCurveEditPayload;
        use mondrian_core::automation::{AnimatedProperty, PropertyDescriptor};
        let property = AnimatedProperty::from_descriptor(
            PropertyDescriptor::new("test.author.no_editor", "Value", PropertyValue::Double(0.0))
                .with_animatable(true),
        );
        assert!(property.descriptor.schema.numeric.is_none());
        let time = TimelineTime::new(1, 3).expect("exact time");
        for author_value in [0.12345678901234568, f64::MAX, -f64::MAX, -0.0] {
            let value = AnimationChannelValue::Number(author_value);
            let preview = preview_numeric_curve_edit(
                &property,
                Some(
                    mondrian_core::TimelineTimeRange::new(TimelineTime::ZERO, TimelineTime::ONE)
                        .expect("owner range"),
                ),
                0,
                &ClipCurveEditPayload::Upsert {
                    keyframe_id: None,
                    point: ClipCurveAuthorPoint { time, value },
                },
            )
            .expect("typed author admission independent of editor projection");
            assert_eq!(preview.evaluate(time), PropertyValue::Double(author_value));
            assert_eq!(
                preview.evaluate(time).as_f64().expect("Double").to_bits(),
                author_value.to_bits()
            );
            assert!(property.keyframe_at(time).is_none());
        }
    }

    #[test]
    #[ignore = "requires current product and SessionProbe mode curve_authoring"]
    fn native_effect_curve_author_edit_undo_saved_redo_and_reopen_preserve_output() {
        use super::super::ui_actions::{
            visual_effect_edit_numeric_curve_action, ClipCurveEditPayload,
            VisualEffectEditNumericCurvePayload,
        };
        use mondrian_core::{SampleAspectRatio, TimelineTimeRange, WorkingColorSpace};
        use mondrian_effects::{EffectFrameContext, LutPreparationCache, PreparedEffectProgram};
        use std::path::PathBuf;
        let _guard = crate::app_ui::test_utils::theme_test_guard();
        assert_eq!(
            std::env::var("MONDRIAN_OPENFX_SESSION_PROBE_MODE").expect("mode"),
            "curve_authoring"
        );
        let helper =
            PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_PRODUCT_BINARY").expect("product"));
        let binary =
            PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_SESSION_PROBE_BINARY").expect("probe"));
        let inspection =
            crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).expect("inspect");
        let kind = crate::openfx_effect::register_selected_openfx_filter(
            &helper,
            &inspection,
            "uk.co.thefoundry.BasicGainPlugin",
        )
        .expect("register");
        let description = crate::openfx_host::describe_openfx_filter(
            &helper,
            &inspection,
            "uk.co.thefoundry.BasicGainPlugin",
        )
        .expect("describe");
        let label =
            &description.parameters.iter().find(|p| p.name == "scale").expect("scale").label;
        let mut effect = mondrian_effects::instantiate_effect_node(kind).expect("effect");
        let mut property = effect
            .properties
            .iter()
            .find(|(_, p)| &p.descriptor.display_name == label)
            .expect("canonical property")
            .1
            .clone();
        property.set_animation_enabled(true);
        property
            .write_channels(TimelineTime::ZERO, &[(0, 1.0)], InterpolationType::Linear)
            .expect("start");
        property
            .write_channels(TimelineTime::ONE, &[(0, 2.0)], InterpolationType::Linear)
            .expect("end");
        let endpoint_id = property.keyframe_at(TimelineTime::ONE).expect("endpoint").id;
        let parameter = property.address();
        effect.properties.upsert(property);
        let effect_id = effect.id;
        let mut clip = Clip::new_basic_title(
            "Curve",
            "Arial",
            TimelineTime::ZERO,
            TimelineTime::new(2, 1).expect("duration"),
        )
        .expect("title");
        let clip_id = clip.id;
        clip.add_effect_node(effect);
        let mut sequence = Sequence::new("Native curve authoring");
        sequence.video_tracks[0].add_clip(clip).expect("clip");
        let mut state = AppState::new();
        state.test_set_sequence(Some(sequence));
        let snapshot = |state: &AppState| {
            state
                .active_sequence()
                .expect("sequence")
                .find_clip(clip_id)
                .expect("clip")
                .effects
                .iter()
                .find(|effect| effect.id == effect_id)
                .expect("effect")
                .properties
                .property_by_address(&parameter)
                .expect("property")
                .1
                .clone()
        };
        let execute = |state: &AppState, gain: f32| {
            let clip = state.active_sequence().expect("sequence").find_clip(clip_id).expect("clip");
            let range = TimelineTimeRange::new(
                TimelineTime::ZERO,
                TimelineTime::new(2, 1).expect("duration"),
            )
            .expect("range");
            let context = EffectFrameContext::new(
                Rational::FPS_24,
                mondrian_effects::EffectProjectGeometry::new(
                    state.active_sequence().unwrap().settings.resolution.width,
                    state.active_sequence().unwrap().settings.resolution.height,
                    SampleAspectRatio::SQUARE,
                )
                .expect("explicit owner project geometry"),
                range,
            )
            .expect("context");
            let program = PreparedEffectProgram::prepare_hierarchical_with_frame_context(
                &clip.effects,
                &[],
                &[],
                &[],
                WorkingColorSpace::LinearRec709,
                context,
                &LutPreparationCache::uncached(),
            )
            .expect("production graph");
            let graph = program.evaluate(TimelineTime::ZERO).expect("author evaluation");
            let input = vec![[-0.25, 0.5, 2.0, 0.25]; 4];
            let pixels = mondrian_effects::apply_compiled_effect_graph_rgba_f32(
                mondrian_effects::EffectFloatFrameView::new(
                    mondrian_effects::EffectFrameExtent::new(2, 2),
                    mondrian_effects::EffectValueFormat::new(
                        mondrian_effects::EffectWorkingPrecision::Float32,
                        mondrian_effects::EffectColorDomain::SceneLinearRgb,
                        mondrian_core::ColorFrameAlpha::StraightCoverage,
                    ),
                    mondrian_core::ImageSampling::UNIT_SQUARE,
                    &input,
                ),
                &graph,
                0,
            )
            .expect("actual native queries/output");
            assert_eq!(
                pixels.pixels(),
                input.iter().map(|pixel| pixel.map(|value| value * gain)).collect::<Vec<_>>()
            );
            pixels
        };
        let original = snapshot(&state);
        let before = execute(&state, 2.0);
        let generation = state.project_author_generation();
        let action = visual_effect_edit_numeric_curve_action(VisualEffectEditNumericCurvePayload {
            clip_id,
            effect_id,
            parameter: parameter.clone(),
            edit: ClipCurveEditPayload::Move {
                keyframe_id: endpoint_id,
                time: None,
                value: Some(AnimationChannelValue::Number(3.0)),
            },
        });
        state.dispatch_action(action.clone()).expect("author commit");
        assert_eq!(state.project_author_generation(), generation + 1);
        let edited = snapshot(&state);
        assert_eq!(
            edited.keyframe_at(TimelineTime::ONE).expect("endpoint").id,
            endpoint_id
        );
        let after = execute(&state, 3.0);
        assert_ne!(before, after);
        assert!(matches!(
            state.dispatch_action(action),
            Err(MondrianError::ActionNotExecuted { action, .. })
                if action == "visual_effect_edit_numeric_curve"
        ));
        assert_eq!(state.project_author_generation(), generation + 1);
        assert!(state.undo_timeline().expect("undo"));
        assert_eq!(snapshot(&state), original);
        assert_eq!(execute(&state, 2.0), before);
        assert!(!state.can_undo_action());
        assert!(state.can_redo_action());
        let temp = tempfile::tempdir().expect("workspace");
        let undone_path = temp.path().join("撤销后的曲线🙂.mdp");
        state.save_project_file_as(undone_path.clone()).expect("durable undone save");
        assert!(state.can_redo_action());
        let mut reopened = AppState::new();
        reopened.open_project_file(undone_path).expect("fresh undone reopen");
        assert!(!reopened.can_undo_action());
        assert!(!reopened.can_redo_action());
        assert_eq!(snapshot(&reopened), original);
        assert_eq!(execute(&reopened, 2.0), before);
        drop(reopened);
        assert!(state.redo_timeline().expect("redo after save"));
        assert_eq!(snapshot(&state), edited);
        assert_eq!(execute(&state, 3.0), after);
        let edited_path = temp.path().join("重做后的曲线🙂.mdp");
        state.save_project_file_as(edited_path.clone()).expect("durable edited save");
        drop(state);
        let mut reopened = AppState::new();
        reopened.open_project_file(edited_path).expect("fresh edited reopen");
        assert_eq!(snapshot(&reopened), edited);
        assert_eq!(execute(&reopened, 3.0), after);
        assert!(!reopened.can_undo_action());
        assert!(!reopened.can_redo_action());
        assert_eq!(
            reopened.asset_library().expect("library").list_assets().expect("assets").len(),
            0
        );
    }

    #[test]
    #[ignore = "requires current product and SessionProbe mode curve_group_authoring"]
    fn native_effect_group_time_undo_save_reopen_preserves_queries_and_output() {
        qualify_native_effect_curve_history(NativeCurveHistoryEdit::Time);
    }

    #[test]
    #[ignore = "requires current product and SessionProbe mode curve_group_value_authoring"]
    fn native_effect_group_value_undo_save_reopen_preserves_queries_and_output() {
        qualify_native_effect_curve_history(NativeCurveHistoryEdit::Value);
    }

    #[test]
    #[ignore = "requires current product and SessionProbe mode curve_group_transform_authoring"]
    fn native_effect_group_transform_undo_save_reopen_preserves_queries_and_output() {
        qualify_native_effect_curve_history(NativeCurveHistoryEdit::Transform);
    }

    #[test]
    #[ignore = "requires current product and SessionProbe mode curve_group_interpolation_authoring"]
    fn native_effect_group_interpolation_undo_save_reopen_preserves_queries_and_output() {
        qualify_native_effect_curve_history(NativeCurveHistoryEdit::Interpolation);
    }

    #[test]
    #[ignore = "requires current product and SessionProbe mode curve_reset_authoring"]
    fn native_effect_parameter_reset_undo_save_reopen_preserves_queries_and_output() {
        qualify_native_effect_curve_history(NativeCurveHistoryEdit::Reset);
    }

    #[derive(Clone, Copy)]
    enum NativeCurveHistoryEdit {
        Time,
        Value,
        Transform,
        Interpolation,
        Reset,
    }

    impl NativeCurveHistoryEdit {
        fn fixture_mode(self) -> &'static str {
            match self {
                Self::Time => "curve_group_authoring",
                Self::Value => "curve_group_value_authoring",
                Self::Transform => "curve_group_transform_authoring",
                Self::Interpolation => "curve_group_interpolation_authoring",
                Self::Reset => "curve_reset_authoring",
            }
        }
    }

    fn qualify_native_effect_curve_history(edit: NativeCurveHistoryEdit) {
        let reset = matches!(edit, NativeCurveHistoryEdit::Reset);
        let value_edit = matches!(
            edit,
            NativeCurveHistoryEdit::Value | NativeCurveHistoryEdit::Transform
        );
        let interpolation_edit = matches!(edit, NativeCurveHistoryEdit::Interpolation);
        let time_edit = matches!(
            edit,
            NativeCurveHistoryEdit::Time | NativeCurveHistoryEdit::Transform
        );
        let transform_edit = matches!(edit, NativeCurveHistoryEdit::Transform);
        use super::super::ui_actions::{
            visual_effect_edit_numeric_curve_action, ClipCurveEditPayload,
            VisualEffectEditNumericCurvePayload,
        };
        use mondrian_core::{SampleAspectRatio, TimelineTimeRange, WorkingColorSpace};
        use mondrian_effects::{EffectFrameContext, LutPreparationCache, PreparedEffectProgram};
        use std::path::PathBuf;
        let _guard = crate::app_ui::test_utils::theme_test_guard();
        assert_eq!(
            std::env::var("MONDRIAN_OPENFX_SESSION_PROBE_MODE").expect("mode"),
            edit.fixture_mode()
        );
        let helper =
            PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_PRODUCT_BINARY").expect("product"));
        let binary =
            PathBuf::from(std::env::var_os("MONDRIAN_OPENFX_SESSION_PROBE_BINARY").expect("probe"));
        let inspection =
            crate::openfx_adapter::inspect_openfx_binary(&helper, &binary).expect("inspect");
        let kind = crate::openfx_effect::register_selected_openfx_filter(
            &helper,
            &inspection,
            "uk.co.thefoundry.BasicGainPlugin",
        )
        .expect("register");
        let description = crate::openfx_host::describe_openfx_filter(
            &helper,
            &inspection,
            "uk.co.thefoundry.BasicGainPlugin",
        )
        .expect("describe");
        let label =
            &description.parameters.iter().find(|p| p.name == "scale").expect("scale").label;
        for mode in [
            InterpolationType::AutoBezier,
            InterpolationType::ContinuousBezier,
        ] {
            let mut effect =
                mondrian_effects::instantiate_effect_node(kind.clone()).expect("effect");
            let mut property = effect
                .properties
                .iter()
                .find(|(_, p)| &p.descriptor.display_name == label)
                .expect("canonical property")
                .1
                .clone();
            property.set_animation_enabled(true);
            let times = [
                TimelineTime::ZERO,
                TimelineTime::new(1, 4).expect("six frames"),
                TimelineTime::new(1, 2).expect("twelve frames"),
            ];
            let mut ids = Vec::new();
            for (index, time) in times.iter().copied().enumerate() {
                let value = if interpolation_edit && index == 1 {
                    2.5
                } else {
                    index as f64 + 1.0
                };
                property
                    .write_channels(time, &[(0, value)], InterpolationType::Linear)
                    .expect("seed key");
                ids.push(property.keyframe_at(time).expect("key").id);
            }
            if !interpolation_edit {
                for time in times {
                    property.update_keyframe_interpolation(time, mode).expect("constraint");
                }
            }
            let parameter = property.address();
            effect.properties.upsert(property);
            let effect_id = effect.id;
            let mut clip = Clip::new_basic_title(
                "Group curve",
                "Arial",
                TimelineTime::ZERO,
                TimelineTime::new(2, 1).expect("duration"),
            )
            .expect("title");
            let clip_id = clip.id;
            clip.add_effect_node(effect);
            let mut sequence = Sequence::new("Native group curve");
            sequence.video_tracks[0].add_clip(clip).expect("clip");
            let mut state = AppState::new();
            state.test_set_sequence(Some(sequence));
            let snapshot = |state: &AppState| {
                state
                    .active_sequence()
                    .expect("sequence")
                    .find_clip(clip_id)
                    .expect("clip")
                    .effects
                    .iter()
                    .find(|effect| effect.id == effect_id)
                    .expect("effect")
                    .properties
                    .property_by_address(&parameter)
                    .expect("property")
                    .1
                    .clone()
            };
            let execute = |state: &AppState, gain: f32| {
                let curve = snapshot(state);
                let numeric = |time| match curve.evaluate(time) {
                    mondrian_core::PropertyValue::Double(value) => value,
                    mondrian_core::PropertyValue::Float(value) => f64::from(value),
                    other => panic!("native scale must stay numeric: {other:?}"),
                };
                assert_eq!(
                    numeric(TimelineTime::new(1, 2).expect("frame twelve")) as f32,
                    gain
                );
                let sample = numeric(TimelineTime::new(1, 8).expect("off-key frame three"));
                if reset && curve.is_at_default() {
                    assert_eq!(sample, 1.0, "declared default at off-key native query");
                } else if interpolation_edit {
                    let first = curve.keyframe_at(TimelineTime::ZERO).expect("first key");
                    if first.temporal_flags.auto_bezier {
                        assert!(
                            (sample - 1.75).abs() > 1e-6,
                            "Auto must reshape the nonuniform linear source"
                        );
                    } else if !first.temporal_flags.continuous {
                        assert!((sample - 1.75).abs() < 1e-12, "original linear source");
                    }
                } else if transform_edit && gain == 2.5 {
                    assert!(
                        (sample - 1.5).abs() > 1e-6,
                        "joint time/value edit must affect off-key native output"
                    );
                } else if value_edit && gain == 3.5 {
                    assert!(
                        sample > 1.5,
                        "selected value edit must affect off-key native output"
                    );
                } else if curve
                    .keyframe_at(TimelineTime::new(1, 4).expect("original middle"))
                    .is_none()
                {
                    assert!(
                        (sample - 1.25).abs() > 1e-6,
                        "moved constrained curve must differ from linear interpolation"
                    );
                } else {
                    assert!((sample - 1.5).abs() < 1e-12, "original uniform curve");
                }
                let sampled_gain = sample as f32;
                let clip =
                    state.active_sequence().expect("sequence").find_clip(clip_id).expect("clip");
                let context = EffectFrameContext::new(
                    Rational::FPS_24,
                    mondrian_effects::EffectProjectGeometry::new(
                        state.active_sequence().unwrap().settings.resolution.width,
                        state.active_sequence().unwrap().settings.resolution.height,
                        SampleAspectRatio::SQUARE,
                    )
                    .expect("explicit owner project geometry"),
                    TimelineTimeRange::new(
                        TimelineTime::ZERO,
                        TimelineTime::new(2, 1).expect("duration"),
                    )
                    .expect("range"),
                )
                .expect("context");
                let program = PreparedEffectProgram::prepare_hierarchical_with_frame_context(
                    &clip.effects,
                    &[],
                    &[],
                    &[],
                    WorkingColorSpace::LinearRec709,
                    context,
                    &LutPreparationCache::uncached(),
                )
                .expect("shared production graph");
                let graph = program.evaluate(TimelineTime::ZERO).expect("author evaluation");
                let input = vec![[-0.25, 0.5, 2.0, 0.25]; 4];
                let pixels = mondrian_effects::apply_compiled_effect_graph_rgba_f32(
                    mondrian_effects::EffectFloatFrameView::new(
                        mondrian_effects::EffectFrameExtent::new(2, 2),
                        mondrian_effects::EffectValueFormat::new(
                            mondrian_effects::EffectWorkingPrecision::Float32,
                            mondrian_effects::EffectColorDomain::SceneLinearRgb,
                            mondrian_core::ColorFrameAlpha::StraightCoverage,
                        ),
                        mondrian_core::ImageSampling::UNIT_SQUARE,
                        &input,
                    ),
                    &graph,
                    0,
                )
                .expect("native group queries/output");
                assert_eq!(
                    pixels.pixels(),
                    input
                        .iter()
                        .map(|pixel| pixel.map(|value| value * sampled_gain))
                        .collect::<Vec<_>>()
                );
                pixels
            };
            let original = snapshot(&state);
            let before = execute(&state, 3.0);
            let generation = state.project_author_generation();
            let action = |valid| {
                if reset {
                    let parameter = if valid {
                        parameter.clone()
                    } else {
                        AnimationParameterAddress {
                            animation_track_id: mondrian_core::AnimationTrackId::new(),
                            ..parameter.clone()
                        }
                    };
                    return super::super::ui_actions::visual_effect_set_parameter_value_action(
                        super::super::ui_actions::VisualEffectSetParameterValuePayload {
                            clip_id,
                            effect_id,
                            write: mondrian_core::automation::ParameterValueWrite::ResetToDefault {
                                parameter,
                            },
                        },
                    );
                }
                let edit = if interpolation_edit {
                    ClipCurveEditPayload::SetInterpolations {
                        keyframe_ids: if valid {
                            ids.clone()
                        } else {
                            vec![ids[1], KeyframeId::new()]
                        },
                        interpolation: mode,
                    }
                } else if transform_edit {
                    ClipCurveEditPayload::TransformMany {
                        keyframe_ids: ids[1..].to_vec(),
                        time_delta: TimelineTime::new(if valid { 1 } else { -1 }, 4)
                            .expect("joint group delta"),
                        value_delta: 0.5,
                        steps: 1,
                    }
                } else if value_edit {
                    ClipCurveEditPayload::OffsetValuesMany {
                        keyframe_ids: if valid {
                            ids[1..].to_vec()
                        } else {
                            vec![ids[1], KeyframeId::new()]
                        },
                        delta: 0.5,
                        steps: 1,
                    }
                } else {
                    ClipCurveEditPayload::ShiftMany {
                        keyframe_ids: ids[1..].to_vec(),
                        delta: TimelineTime::new(if valid { 1 } else { -1 }, 4)
                            .expect("group delta"),
                    }
                };
                visual_effect_edit_numeric_curve_action(VisualEffectEditNumericCurvePayload {
                    clip_id,
                    effect_id,
                    parameter: parameter.clone(),
                    edit,
                })
            };
            if reset {
                state.active_sequence_mut_uncommitted().expect("lock").video_tracks[0].is_locked =
                    true;
                state.dispatch_action(action(true)).expect_err("locked reset");
                assert_eq!(snapshot(&state), original);
                assert_eq!(state.project_author_generation(), generation);
                assert!(!state.can_undo_action() && !state.can_redo_action());
                assert_eq!(execute(&state, 3.0), before);
                state.active_sequence_mut_uncommitted().expect("unlock").video_tracks[0]
                    .is_locked = false;
            }
            state
                .dispatch_action(action(false))
                .expect_err("invalid complete group must refuse atomically");
            assert_eq!(snapshot(&state), original);
            assert_eq!(state.project_author_generation(), generation);
            assert!(!state.can_undo_action() && !state.can_redo_action());
            assert_eq!(execute(&state, 3.0), before);
            state.dispatch_action(action(true)).expect("one group author transaction");
            assert_eq!(state.project_author_generation(), generation + 1);
            let edited = snapshot(&state);
            let edited_times = if time_edit {
                [
                    TimelineTime::ZERO,
                    TimelineTime::new(1, 2).expect("middle"),
                    TimelineTime::new(3, 4).expect("end"),
                ]
            } else {
                times
            };
            if reset {
                assert!(edited.is_at_default());
                assert_eq!(edited.address(), original.address());
                assert_eq!(edited.descriptor, original.descriptor);
                let after_generation = state.project_author_generation();
                let after_history = state.authoring_history().expect("history").diagnostics();
                state.dispatch_action(action(true)).expect_err("default reset is a no-op");
                assert_eq!(snapshot(&state), edited);
                assert_eq!(state.project_author_generation(), after_generation);
                assert_eq!(
                    state.authoring_history().expect("history").diagnostics(),
                    after_history
                );
            } else {
                for (index, time) in edited_times.iter().copied().enumerate() {
                    let key = edited.keyframe_at(time).expect("moved key");
                    assert_eq!(key.id, ids[index]);
                    assert_eq!(
                        key.value.as_numeric_f64().expect("numeric"),
                        if interpolation_edit && index == 1 {
                            2.5
                        } else {
                            index as f64 + 1.0 + if value_edit && index > 0 { 0.5 } else { 0.0 }
                        }
                    );
                    if interpolation_edit {
                        assert_eq!(
                            mondrian_core::automation::interpolation_mode_from_keyframe(
                                key.interp_in,
                                key.interp_out,
                                key.temporal_flags,
                            ),
                            mode,
                            "every selected key retains its exact constraint intent"
                        );
                    }
                }
            }
            let edited_gain = if reset {
                1.0
            } else if transform_edit {
                2.5
            } else if value_edit {
                3.5
            } else if interpolation_edit {
                3.0
            } else {
                2.0
            };
            let after = execute(&state, edited_gain);
            if !interpolation_edit || mode == InterpolationType::AutoBezier {
                assert_ne!(before, after);
            }
            assert!(state.undo_timeline().expect("single Undo"));
            assert_eq!(snapshot(&state), original);
            assert!(!state.can_undo_action() && state.can_redo_action());
            assert_eq!(execute(&state, 3.0), before);
            let directory = tempfile::tempdir().expect("archives");
            let undone_path = directory.path().join("分组撤销🙂.mdp");
            state.save_project_file_as(undone_path.clone()).expect("save undone");
            assert!(state.can_redo_action());
            let mut reopened = AppState::new();
            reopened.open_project_file(undone_path).expect("fresh undone reopen");
            assert_eq!(snapshot(&reopened), original);
            assert!(!reopened.can_undo_action() && !reopened.can_redo_action());
            assert_eq!(execute(&reopened, 3.0), before);
            drop(reopened);
            assert!(state.redo_timeline().expect("Redo after save"));
            assert_eq!(snapshot(&state), edited);
            assert_eq!(execute(&state, edited_gain), after);
            let edited_path = directory.path().join("分组重做🙂.mdp");
            state.save_project_file_as(edited_path.clone()).expect("save edited");
            drop(state);
            let mut reopened = AppState::new();
            reopened.open_project_file(edited_path).expect("fresh edited reopen");
            assert_eq!(snapshot(&reopened), edited);
            assert!(!reopened.can_undo_action() && !reopened.can_redo_action());
            assert_eq!(execute(&reopened, edited_gain), after);
            assert!(reopened
                .asset_library()
                .expect("SQLite library")
                .list_assets()
                .expect("assets")
                .is_empty());
        }
    }

    fn tt(frame: i64, time_base: Rational) -> TimelineTime {
        TimelineTime::new(
            frame.checked_mul(time_base.num).expect("test time fits"),
            time_base.den,
        )
        .expect("valid test time")
    }

    fn state_with_clip() -> (AppState, SelectedClipRef, Rational) {
        let mut sequence = Sequence::new("curve authoring");
        let time_base = sequence.time_base();
        let track_id = sequence.video_tracks[0].id;
        let clip = Clip::new(AssetId::new(), TimelineTime::ZERO, tt(20, time_base)).expect("clip");
        let clip_id = clip.id;
        sequence.video_tracks[0].add_clip(clip).expect("add clip");
        let mut state = AppState::new();
        state.test_set_sequence(Some(sequence));
        (
            state,
            SelectedClipRef { track_id, is_video_track: true, clip_id },
            time_base,
        )
    }

    fn opacity_address(state: &AppState, selection: SelectedClipRef) -> AnimationParameterAddress {
        state
            .clip_snapshot(selection)
            .and_then(|clip| clip.property_bag().ok())
            .and_then(|bag| bag.address_for_path(Transform2D::OPACITY_PATH))
            .expect("opacity address")
    }

    fn opacity_key(
        state: &AppState,
        selection: SelectedClipRef,
        keyframe_id: KeyframeId,
    ) -> Keyframe<PropertyValue> {
        state
            .clip_snapshot(selection)
            .and_then(|clip| clip.property_bag().ok())
            .and_then(|bag| {
                bag.property(Transform2D::OPACITY_PATH)
                    .and_then(|property| property.keyframe_by_id(keyframe_id))
            })
            .expect("opacity key")
    }

    fn effect_curve_target(
        state: &mut AppState,
        selection: SelectedClipRef,
    ) -> (EffectId, AnimationParameterAddress) {
        let effect: mondrian_effects::EffectNode =
            EffectNodeExt::with_defaults(EffectType::GaussianBlur);
        let effect_id = effect.id;
        let property = effect
            .properties
            .iter()
            .map(|(_, property)| property)
            .find(|property| {
                property.descriptor.schema.is_animatable
                    && property.channel_count() == 1
                    && matches!(
                        property.value_type(),
                        PropertyValueType::Float
                            | PropertyValueType::Double
                            | PropertyValueType::Int
                    )
            })
            .expect("scalar effect parameter");
        let address = property.address();
        state
            .active_sequence_mut_uncommitted()
            .expect("sequence")
            .find_clip_mut(selection.clip_id)
            .expect("clip")
            .add_effect_node(effect);
        (effect_id, address)
    }

    fn effect_property(
        state: &AppState,
        selection: SelectedClipRef,
        effect_id: EffectId,
        address: &AnimationParameterAddress,
    ) -> mondrian_core::automation::AnimatedProperty {
        state
            .active_sequence()
            .and_then(|sequence| sequence.find_clip(selection.clip_id))
            .and_then(|clip| clip.effects.iter().find(|effect| effect.id == effect_id))
            .and_then(|effect| effect.properties.property_by_address(address))
            .map(|(_, property)| property.clone())
            .expect("effect property")
    }

    #[test]
    fn live_curve_insert_retains_identity_and_one_reversible_history_entry() {
        use crate::app::parameter_gesture::{
            ParameterCurveGestureTarget, ParameterGestureAction, ParameterGestureEdit,
        };
        use crate::app::product_action::{ClipCurveEditPayload, ClipEditNumericCurvePayload};
        for cancel in [false, true] {
            let (mut state, selection, _) = state_with_clip();
            state.select_clip_by_id(selection.clip_id).expect("select owner");
            let parameter = opacity_address(&state, selection);
            let original = state.active_sequence().unwrap().clone();
            let id = mondrian_core::AuthoringGestureId::new();
            let keyframe_id = KeyframeId::new();
            state
                .dispatch_action(
                    ParameterGestureAction::BeginCurve {
                        gesture_id: id,
                        target: ParameterCurveGestureTarget::Clip {
                            channel_index: 0,
                            clip_id: selection.clip_id,
                            parameter: parameter.clone(),
                        },
                    }
                    .action(),
                )
                .unwrap();
            for (time_ratio, value_ratio) in [(0.25, 0.2), (0.5, 0.4), (0.75, 0.6)] {
                state
                    .dispatch_action(
                        ParameterGestureAction::Update {
                            gesture_id: id,
                            edit: ParameterGestureEdit::ClipCurve(ClipEditNumericCurvePayload {
                                channel_index: 0,
                                clip_id: selection.clip_id,
                                parameter: parameter.clone(),
                                edit: ClipCurveEditPayload::Upsert {
                                    keyframe_id: Some(keyframe_id),
                                    point: crate::app::test_curve_authoring::curve_author_point(
                                        &state,
                                        selection.clip_id,
                                        &parameter,
                                        time_ratio,
                                        value_ratio,
                                    ),
                                },
                            }),
                        }
                        .action(),
                    )
                    .unwrap();
                let property = state.clip_snapshot(selection).unwrap().property_bag().unwrap();
                assert_eq!(
                    property.property(Transform2D::OPACITY_PATH).unwrap().keyframe_times().len(),
                    1
                );
                let key = opacity_key(&state, selection, keyframe_id);
                assert_eq!(key.id, keyframe_id);
                assert_eq!(key.value, PropertyValue::Float(value_ratio as f32));
                assert!(state.parameter_gesture_is_current());
            }
            let live = state.active_sequence().unwrap().clone();
            state
                .dispatch_action(
                    if cancel {
                        ParameterGestureAction::Cancel { gesture_id: id }
                    } else {
                        ParameterGestureAction::Finish { gesture_id: id }
                    }
                    .action(),
                )
                .unwrap();
            if cancel {
                assert!(state
                    .active_sequence()
                    .unwrap()
                    .author_state_eq_ignoring_revision(&original));
                assert!(
                    !state.undo_timeline().unwrap(),
                    "cancel leaves no history entry"
                );
            } else {
                assert!(state.undo_timeline().unwrap());
                assert!(state
                    .active_sequence()
                    .unwrap()
                    .author_state_eq_ignoring_revision(&original));
                assert!(
                    !state.undo_timeline().unwrap(),
                    "one drag must produce only one Undo"
                );
                assert!(state.redo_timeline().unwrap());
                assert!(state.active_sequence().unwrap().author_state_eq_ignoring_revision(&live));
            }
        }
    }

    #[test]
    fn integer_effect_curve_rounds_keys_and_preserves_undo_identity() {
        use mondrian_core::automation::{
            ParameterInvalidValuePolicy, ParameterNumericContract, ParameterUnit,
            PropertyDescriptor,
        };
        use mondrian_effects::{
            instantiate_effect_node, register_effect_definition, EffectColorDomainContract,
            EffectDeterminism, EffectExecutionContract, EffectExecutionModes,
            EffectExtensionDefinitionBuilder, EffectGraphTopology, EffectRenderOp,
            EffectResourceLifetime, EffectRoiPropagation, EffectStateModel,
            EffectTemporalInputExtent,
        };
        let kind = EffectType::External("plugin.test.integer_author_curve".to_owned());
        let path = "plugin.test.integer_author_curve.count";
        let mut descriptor = PropertyDescriptor::new(path, "Count", PropertyValue::Int(2))
            .with_parameter_id(kind.parameter_id("count").expect("parameter"))
            .with_numeric_contract(
                ParameterUnit::Unitless,
                ParameterNumericContract::closed(
                    0.0,
                    9.0,
                    Some(1.0),
                    ParameterInvalidValuePolicy::Reject,
                )
                .expect("range"),
            );
        descriptor.schema.allowed_interpolations = vec![
            ParameterInterpolation::Linear,
            ParameterInterpolation::Hold,
            ParameterInterpolation::Bezier,
        ];
        let definition = EffectExtensionDefinitionBuilder::new(
            kind.key(),
            "Integer curve",
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_execution_contract(EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            determinism: EffectDeterminism::Deterministic,
            state_model: EffectStateModel::Stateless,
            temporal_input: EffectTemporalInputExtent::CURRENT_FRAME,
            roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
            resource_lifetime: EffectResourceLifetime::Frame,
            topology: EffectGraphTopology::LinearChain,
        })
        .property(descriptor)
        .with_branching_graph(|_, _, graph| {
            graph.apply(EffectRenderOp::Sharpen { amount: 0.0 });
        })
        .build();
        register_effect_definition(definition).expect("register definition");
        let effect = instantiate_effect_node(kind).expect("effect");
        let effect_id = effect.id;
        let address = effect.properties.property(path).expect("count").address();
        let (mut state, selection, _) = state_with_clip();
        state
            .active_sequence_mut_uncommitted()
            .expect("sequence")
            .find_clip_mut(selection.clip_id)
            .expect("clip")
            .add_effect_node(effect);
        let before = effect_property(&state, selection, effect_id, &address);
        let inserted = state
            .edit_effect_numeric_curve(
                selection.clip_id,
                effect_id,
                address.clone(),
                ClipNumericCurveEdit::Upsert {
                    keyframe_id: None,
                    point: crate::app::test_curve_authoring::curve_author_point(
                        &state,
                        selection.clip_id,
                        &address,
                        0.5,
                        0.5,
                    ),
                },
            )
            .expect("integer curve insert");
        let after = effect_property(&state, selection, effect_id, &address);
        let key = after.keyframe_by_id(inserted.keyframe_id).expect("key");
        assert_eq!(key.value, PropertyValue::Int(5));
        assert_eq!(key.interp_in, KeyframeInterpolation::Linear);
        assert_eq!(key.interp_out, KeyframeInterpolation::Linear);
        assert!(state.undo_timeline().expect("undo"));
        assert_eq!(
            effect_property(&state, selection, effect_id, &address),
            before
        );
        assert!(state.redo_timeline().expect("redo"));
        assert_eq!(
            effect_property(&state, selection, effect_id, &address),
            after
        );
    }

    #[test]
    fn effect_curve_supports_stable_keys_constrained_bezier_and_undo() {
        let (mut state, selection, _) = state_with_clip();
        let (effect_id, address) = effect_curve_target(&mut state, selection);
        let before = effect_property(&state, selection, effect_id, &address);
        let inserted = state
            .edit_effect_numeric_curve(
                selection.clip_id,
                effect_id,
                address.clone(),
                ClipNumericCurveEdit::Upsert {
                    keyframe_id: None,
                    point: crate::app::test_curve_authoring::curve_author_point(
                        &state,
                        selection.clip_id,
                        &address,
                        0.5,
                        0.5,
                    ),
                },
            )
            .expect("insert key");
        assert!(inserted.changed);
        let id = inserted.keyframe_id;
        assert!(effect_property(&state, selection, effect_id, &address)
            .keyframe_by_id(id)
            .is_some());

        state
            .edit_effect_numeric_curve(
                selection.clip_id,
                effect_id,
                address.clone(),
                ClipNumericCurveEdit::SetInterpolation {
                    keyframe_id: id,
                    interpolation: InterpolationType::ContinuousBezier,
                },
            )
            .expect("continuous bezier");
        let key = effect_property(&state, selection, effect_id, &address)
            .keyframe_by_id(id)
            .expect("key");
        assert!(key.temporal_flags.continuous);
        assert!(!key.temporal_flags.broken_handles);

        state
            .edit_effect_numeric_curve(
                selection.clip_id,
                effect_id,
                address.clone(),
                ClipNumericCurveEdit::SetInterpolation {
                    keyframe_id: id,
                    interpolation: InterpolationType::AutoBezier,
                },
            )
            .expect("auto bezier");
        assert!(
            effect_property(&state, selection, effect_id, &address)
                .keyframe_by_id(id)
                .expect("key")
                .temporal_flags
                .auto_bezier
        );

        assert!(state.undo_timeline().expect("undo auto"));
        assert!(
            effect_property(&state, selection, effect_id, &address)
                .keyframe_by_id(id)
                .expect("key")
                .temporal_flags
                .continuous
        );
        assert!(state.undo_timeline().expect("undo continuous"));
        assert!(state.undo_timeline().expect("undo insertion"));
        assert_eq!(
            effect_property(&state, selection, effect_id, &address),
            before
        );
    }

    #[test]
    fn effect_curve_rejects_stale_and_locked_edits_without_commit() {
        let (mut state, selection, _) = state_with_clip();
        let (effect_id, address) = effect_curve_target(&mut state, selection);
        let before = state.project_author_generation();
        state
            .edit_effect_numeric_curve(
                selection.clip_id,
                effect_id,
                address.clone(),
                ClipNumericCurveEdit::Remove { keyframe_id: KeyframeId::new() },
            )
            .expect_err("stale key");
        state
            .edit_effect_numeric_curve(
                selection.clip_id,
                EffectId::new(),
                address.clone(),
                ClipNumericCurveEdit::Upsert {
                    keyframe_id: None,
                    point: crate::app::test_curve_authoring::curve_author_point(
                        &state,
                        selection.clip_id,
                        &address,
                        0.5,
                        0.5,
                    ),
                },
            )
            .expect_err("stale effect");
        assert_eq!(state.project_author_generation(), before);
        state.active_sequence_mut_uncommitted().expect("sequence").video_tracks[0].is_locked = true;
        assert!(!state.effect_current_key_toggle_available(selection.clip_id, effect_id, &address));
        state
            .toggle_effect_current_key(selection.clip_id, effect_id, address)
            .expect_err("locked track");
        assert_eq!(state.project_author_generation(), before);
    }

    #[test]
    fn intrinsic_vector_key_toggle_uses_exact_owner_time_and_complete_channels() {
        use crate::app::product_action::{
            ClipParameterTargetPayload, ClipProductAction, ProductAction,
        };
        let (mut state, selection, base) = state_with_clip();
        let path = Transform2D::SCALE_PATH;
        let expected = PropertyValue::Vec2(glam::Vec2::new(1.5, -0.75));
        state
            .mutate_clip_property(
                selection,
                PropertyMutation::SetStaticValue { path: path.to_owned(), value: expected.clone() },
                "fixture scale",
            )
            .unwrap();
        let property = |state: &AppState| {
            state
                .clip_snapshot(selection)
                .unwrap()
                .intrinsic_parameter_bag()
                .property(path)
                .unwrap()
                .clone()
        };
        let address = state
            .clip_snapshot(selection)
            .unwrap()
            .intrinsic_parameter_bag()
            .address_for_path(path)
            .unwrap();
        let action = ProductAction::Clip(ClipProductAction::ToggleCurrentKey(
            ClipParameterTargetPayload {
                clip_id: selection.clip_id,
                parameter: address.clone(),
            },
        ));
        let wire = action.clone().into_external_action();
        assert_eq!(ProductAction::decode_external(&wire).unwrap(), Some(action));
        state.seek(7).unwrap();
        assert!(state.clip_current_key_toggle_available(selection.clip_id, &address));
        state.dispatch_action(wire.clone()).unwrap();
        let first = property(&state);
        let key = first.keyframe_at(tt(7, base)).unwrap();
        assert_eq!(key.value, expected);
        assert!(first.is_enabled());
        for channel in first.channels() {
            assert_eq!(channel.keyframe_at(tt(7, base)).unwrap().id, key.id);
        }
        state.seek(11).unwrap();
        state.dispatch_action(wire.clone()).unwrap();
        assert_eq!(
            property(&state).keyframe_times(),
            vec![tt(7, base), tt(11, base)]
        );
        state.dispatch_action(wire.clone()).unwrap();
        assert_eq!(property(&state).keyframe_times(), vec![tt(7, base)]);
        state.seek(7).unwrap();
        state.dispatch_action(wire.clone()).unwrap();
        let clear = property(&state);
        assert!(!clear.is_enabled());
        assert!(!clear.is_animated());
        assert_eq!(clear.static_value(), &expected);
        assert!(state.undo_timeline().unwrap());
        assert_eq!(
            property(&state).keyframe_at(tt(7, base)).unwrap().id,
            key.id
        );
        state.active_sequence_mut_uncommitted().unwrap().video_tracks[0].is_locked = true;
        let generation = state.project_author_generation();
        assert!(!state.clip_current_key_toggle_available(selection.clip_id, &address));
        assert!(state.dispatch_action(wire).is_err());
        assert_eq!(state.project_author_generation(), generation);
    }

    #[test]
    fn effect_key_toggle_uses_exact_playhead_time_and_restores_original_property() {
        let (mut state, selection, time_base) = state_with_clip();
        let (effect_id, address) = effect_curve_target(&mut state, selection);
        let before = effect_property(&state, selection, effect_id, &address);
        let key_time = tt(7, time_base);
        state.seek(7).expect("seek to author frame");
        assert!(state.effect_current_key_toggle_available(selection.clip_id, effect_id, &address));
        assert!(state
            .toggle_effect_current_key(selection.clip_id, effect_id, address.clone())
            .expect("insert key"));
        let inserted = effect_property(&state, selection, effect_id, &address);
        let key = inserted.keyframe_at(key_time).expect("key at exact playhead");
        assert_eq!(key.value, before.evaluate(key_time));
        assert!(state
            .toggle_effect_current_key(selection.clip_id, effect_id, address.clone())
            .expect("remove key"));
        let after = effect_property(&state, selection, effect_id, &address);
        assert_eq!(after.static_value(), before.static_value());
        assert!(!after.is_enabled());
        assert!(!after.is_animated());
    }

    #[test]
    fn interpolation_preset_edit_uses_stable_key_and_skips_noop() {
        let (mut state, selection, time_base) = state_with_clip();
        let middle = Keyframe::linear(tt(10, time_base), PropertyValue::Float(0.5));
        let keyframe_id = middle.id;
        state
            .mutate_clip_property(
                selection,
                PropertyMutation::SetKeyframe {
                    path: Transform2D::OPACITY_PATH.to_owned(),
                    keyframe: middle,
                },
                "seed curve",
            )
            .expect("seed curve");
        let address = opacity_address(&state, selection);
        let before = state.project_author_generation();
        let outcome = state
            .edit_clip_numeric_curve(
                selection.clip_id,
                address.clone(),
                0,
                ClipNumericCurveEdit::SetInterpolation {
                    keyframe_id,
                    interpolation: InterpolationType::AutoBezier,
                },
            )
            .expect("set auto bezier");
        assert!(outcome.changed);
        assert_eq!(state.project_author_generation(), before + 1);
        assert!(opacity_key(&state, selection, keyframe_id).temporal_flags.auto_bezier);

        let outcome = state
            .edit_clip_numeric_curve(
                selection.clip_id,
                address,
                0,
                ClipNumericCurveEdit::SetInterpolation {
                    keyframe_id,
                    interpolation: InterpolationType::AutoBezier,
                },
            )
            .expect("repeat auto bezier");
        assert!(!outcome.changed);
        assert_eq!(state.project_author_generation(), before + 1);
    }

    #[test]
    fn curve_edit_commits_once_and_preserves_manual_bezier_author_identity() {
        let (mut state, selection, time_base) = state_with_clip();
        let start = Keyframe::linear(tt(0, time_base), PropertyValue::Float(0.0));
        let middle_id = KeyframeId::new();
        let middle = Keyframe {
            id: middle_id,
            time: tt(10, time_base),
            value: PropertyValue::Float(0.5),
            interp_in: KeyframeInterpolation::Bezier(ExactBezierHandle {
                time_offset: TimelineTime::from_f64_quantized(-0.2, 1_000_000).expect("handle"),
                value_offset: -0.1,
            }),
            interp_out: KeyframeInterpolation::Bezier(ExactBezierHandle {
                time_offset: TimelineTime::from_f64_quantized(0.3, 1_000_000).expect("handle"),
                value_offset: 0.2,
            }),
            temporal_flags: KeyframeTemporalFlags {
                auto_bezier: false,
                continuous: false,
                broken_handles: true,
            },
        };
        let end = Keyframe::linear(tt(20, time_base), PropertyValue::Float(1.0));
        for keyframe in [start, middle.clone(), end] {
            state
                .mutate_clip_property(
                    selection,
                    PropertyMutation::SetKeyframe {
                        path: Transform2D::OPACITY_PATH.to_owned(),
                        keyframe,
                    },
                    "seed curve",
                )
                .expect("seed curve");
        }
        let address = opacity_address(&state, selection);
        let generation_before = state.project_author_generation();
        let revision_before = state.active_sequence().expect("sequence").revision.get();

        let outcome = state
            .edit_clip_numeric_curve(
                selection.clip_id,
                address.clone(),
                0,
                ClipNumericCurveEdit::Upsert {
                    keyframe_id: Some(middle_id),
                    point: crate::app::test_curve_authoring::curve_author_point(
                        &state,
                        selection.clip_id,
                        &address,
                        0.6,
                        0.75,
                    ),
                },
            )
            .expect("edit curve");

        assert!(outcome.changed);
        assert_eq!(outcome.keyframe_id, middle_id);
        assert_eq!(state.project_author_generation(), generation_before + 1);
        assert_eq!(
            state.active_sequence().expect("sequence").revision.get(),
            revision_before + 1
        );
        let edited = opacity_key(&state, selection, middle_id);
        assert_eq!(edited.time, tt(12, time_base));
        assert_eq!(edited.value, PropertyValue::Float(0.75));
        assert_eq!(edited.interp_in, middle.interp_in);
        assert_eq!(edited.interp_out, middle.interp_out);
        assert_eq!(edited.temporal_flags, middle.temporal_flags);

        assert!(state.undo_timeline().expect("undo"));
        let restored = opacity_key(&state, selection, middle_id);
        assert_eq!(restored.time, middle.time);
        assert_eq!(restored.value, middle.value);
        assert_eq!(restored.interp_in, middle.interp_in);
        assert_eq!(restored.interp_out, middle.interp_out);
        assert!(state.redo_timeline().expect("redo"));
        assert_eq!(opacity_key(&state, selection, middle_id), edited);
    }

    #[test]
    fn sparse_curve_product_codec_rejects_invalid_axes_without_partial_publication() {
        use crate::app::product_action::{ClipCurveEditPayload, ClipEditNumericCurvePayload};
        use crate::app::ui_actions::clip_edit_numeric_curve_action;
        let (mut state, selection, _) = state_with_clip();
        let keyframe = Keyframe::linear(
            TimelineTime::new(1, 3).expect("third"),
            PropertyValue::Float(0.5),
        );
        let keyframe_id = keyframe.id;
        state
            .mutate_clip_property(
                selection,
                PropertyMutation::SetKeyframe {
                    path: Transform2D::OPACITY_PATH.to_owned(),
                    keyframe,
                },
                "seed",
            )
            .expect("key");
        let address = opacity_address(&state, selection);
        let before = state.active_sequence().expect("before").clone();
        let generation = state.project_author_generation();
        let history = state.authoring_history().expect("history").diagnostics();
        for invalid in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            for invalid_time in [true, false] {
                let mut action = clip_edit_numeric_curve_action(ClipEditNumericCurvePayload {
                    channel_index: 0,
                    clip_id: selection.clip_id,
                    parameter: address.clone(),
                    edit: ClipCurveEditPayload::Move {
                        keyframe_id,
                        time: Some(TimelineTime::new(1, 2).expect("valid owner time")),
                        value: Some(AnimationChannelValue::Number(if invalid_time {
                            0.75
                        } else {
                            invalid
                        })),
                    },
                });
                if invalid_time {
                    let mondrian_editor_state::Action::Custom { payload, .. } = &mut action else {
                        panic!("typed curve action");
                    };
                    payload["edit"]["time"] =
                        serde_json::to_value(invalid).expect("invalid supplied wire coordinate");
                }
                assert!(state.dispatch_action(action).is_err(),
                    "A supplied invalid axis must not be decoded as omission while the other axis commits");
                assert!(state
                    .active_sequence()
                    .expect("unchanged")
                    .author_state_eq_ignoring_revision(&before));
                assert_eq!(state.project_author_generation(), generation);
                assert_eq!(
                    state.authoring_history().expect("history").diagnostics(),
                    history
                );
            }
        }
    }

    #[test]
    fn sparse_curve_moves_reject_invalid_coordinates_and_preserve_noop_history() {
        let (mut state, selection, _) = state_with_clip();
        let keyframe = Keyframe::linear(
            TimelineTime::new(1, 3).expect("third"),
            PropertyValue::Float(0.25),
        );
        let keyframe_id = keyframe.id;
        state
            .mutate_clip_property(
                selection,
                PropertyMutation::SetKeyframe {
                    path: Transform2D::OPACITY_PATH.to_owned(),
                    keyframe,
                },
                "seed",
            )
            .expect("key");
        let address = opacity_address(&state, selection);
        let before = state.active_sequence().expect("before").clone();
        let history = state.authoring_history().expect("history").diagnostics();
        let generation = state.project_author_generation();
        assert!(
            !state
                .edit_clip_numeric_curve(
                    selection.clip_id,
                    address.clone(),
                    0,
                    ClipNumericCurveEdit::Move { keyframe_id, time: None, value: None }
                )
                .expect("unchanged move")
                .changed
        );
        for invalid in [TimelineTime::new(-1, 10).unwrap(), TimelineTime::ONE] {
            state
                .edit_clip_numeric_curve(
                    selection.clip_id,
                    address.clone(),
                    0,
                    ClipNumericCurveEdit::Move { keyframe_id, time: Some(invalid), value: None },
                )
                .expect_err("time outside the owner interval rejects");
        }
        for invalid in [f64::NAN, f64::INFINITY, -0.1, 1.1] {
            state
                .edit_clip_numeric_curve(
                    selection.clip_id,
                    address.clone(),
                    0,
                    ClipNumericCurveEdit::Move {
                        keyframe_id,
                        time: None,
                        value: Some(AnimationChannelValue::Number(invalid)),
                    },
                )
                .expect_err("invalid supplied numeric value rejects");
        }
        state
            .edit_clip_numeric_curve(
                selection.clip_id,
                address,
                0,
                ClipNumericCurveEdit::Move {
                    keyframe_id: KeyframeId::new(),
                    time: None,
                    value: Some(AnimationChannelValue::Number(0.5)),
                },
            )
            .expect_err("stale key rejects");
        assert!(state
            .active_sequence()
            .expect("unchanged")
            .author_state_eq_ignoring_revision(&before));
        assert_eq!(
            state.authoring_history().expect("history").diagnostics(),
            history
        );
        assert_eq!(state.project_author_generation(), generation);
    }

    #[test]
    fn stale_or_colliding_curve_identity_rejects_without_author_commit() {
        let (mut state, selection, time_base) = state_with_clip();
        let first = Keyframe::linear(tt(5, time_base), PropertyValue::Float(0.25));
        let first_id = first.id;
        let second = Keyframe::linear(tt(10, time_base), PropertyValue::Float(0.75));
        for keyframe in [first, second] {
            state
                .mutate_clip_property(
                    selection,
                    PropertyMutation::SetKeyframe {
                        path: Transform2D::OPACITY_PATH.to_owned(),
                        keyframe,
                    },
                    "seed curve",
                )
                .expect("seed curve");
        }
        let address = opacity_address(&state, selection);
        let generation_before = state.project_author_generation();
        let revision_before = state.active_sequence().expect("sequence").revision;
        let before = state
            .clip_snapshot(selection)
            .and_then(|clip| clip.property_bag().ok())
            .and_then(|bag| bag.property(Transform2D::OPACITY_PATH).cloned())
            .expect("opacity before");

        state
            .edit_clip_numeric_curve(
                selection.clip_id,
                address.clone(),
                0,
                ClipNumericCurveEdit::Upsert {
                    keyframe_id: Some(first_id),
                    point: crate::app::test_curve_authoring::curve_author_point(
                        &state,
                        selection.clip_id,
                        &address,
                        0.5,
                        0.5,
                    ),
                },
            )
            .expect_err("occupied time rejects");
        state
            .edit_clip_numeric_curve(
                selection.clip_id,
                address,
                0,
                ClipNumericCurveEdit::Remove { keyframe_id: KeyframeId::new() },
            )
            .expect_err("stale identity rejects");

        assert_eq!(state.project_author_generation(), generation_before);
        assert_eq!(
            state.active_sequence().expect("sequence").revision,
            revision_before
        );
        assert_eq!(
            state
                .clip_snapshot(selection)
                .and_then(|clip| clip.property_bag().ok())
                .and_then(|bag| bag.property(Transform2D::OPACITY_PATH).cloned())
                .expect("opacity after"),
            before
        );
    }

    #[test]
    fn curve_insert_and_remove_use_the_same_stable_key_identity() {
        let (mut state, selection, _time_base) = state_with_clip();
        let address = opacity_address(&state, selection);

        let inserted = state
            .edit_clip_numeric_curve(
                selection.clip_id,
                address.clone(),
                0,
                ClipNumericCurveEdit::Upsert {
                    keyframe_id: None,
                    point: crate::app::test_curve_authoring::curve_author_point(
                        &state,
                        selection.clip_id,
                        &address,
                        0.25,
                        0.4,
                    ),
                },
            )
            .expect("insert");
        assert!(inserted.changed);
        let key = opacity_key(&state, selection, inserted.keyframe_id);
        assert_eq!(key.value, PropertyValue::Float(0.4));

        let removed = state
            .edit_clip_numeric_curve(
                selection.clip_id,
                address,
                0,
                ClipNumericCurveEdit::Remove { keyframe_id: inserted.keyframe_id },
            )
            .expect("remove");
        assert!(removed.changed);
        assert_eq!(removed.keyframe_id, inserted.keyframe_id);
        assert!(state
            .clip_snapshot(selection)
            .and_then(|clip| clip.property_bag().ok())
            .and_then(|bag| bag.property(Transform2D::OPACITY_PATH).cloned())
            .and_then(|property| property.keyframe_by_id(inserted.keyframe_id))
            .is_none());
    }
}
