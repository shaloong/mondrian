//! Parameter writes retain the Sequence-owned PropertyBag, clock and existing
//! AuthoringSession/gesture transaction. No native parameter state lives here.
use super::*;
use crate::app::product_action::{
    VideoTransitionParameterTargetPayload, VideoTransitionSetParameterValuePayload,
};
use mondrian_core::automation::{Keyframe, ParameterValueWrite, PropertyMutation};
use mondrian_core::AnimationParameterAddress;

impl AppState {
    pub(crate) fn video_transition_edit_available(&self, id: VideoTransitionId) -> bool {
        editable_transition(self, id).is_ok()
    }

    pub(in crate::app) fn video_transition_parameter_edit_available(
        &self,
        id: VideoTransitionId,
        address: &AnimationParameterAddress,
    ) -> bool {
        editable_transition(self, id)
            .is_ok_and(|transition| transition.properties.property_by_address(address).is_some())
    }

    pub(in crate::app) fn video_transition_key_edit_available(
        &self,
        id: VideoTransitionId,
        address: &AnimationParameterAddress,
    ) -> bool {
        editable_transition(self, id)
            .ok()
            .and_then(|transition| transition.properties.property_by_address(address))
            .is_some_and(|(_, property)| {
                property.descriptor.schema.is_animatable && property.default_interpolation().is_ok()
            })
    }

    pub(in crate::app) fn set_video_transition_parameter_value(
        &mut self,
        payload: VideoTransitionSetParameterValuePayload,
    ) -> mondrian_core::Result<bool> {
        self.set_video_transition_parameter_values_and_keys(
            payload.transition_id,
            std::slice::from_ref(&payload.write),
            &[],
        )
    }

    pub(crate) fn video_transition_button_available(
        &self,
        id: VideoTransitionId,
        name: &str,
    ) -> bool {
        let Ok(transition) = editable_transition(self, id) else {
            return false;
        };
        let VideoTransitionType::External { definition_id } = &transition.transition_type else {
            return false;
        };
        transition.is_enabled
            && mondrian_effects::effect_definition_by_key(definition_id).is_some_and(|definition| {
                definition.buttons().iter().any(|button| button.enabled && button.name == name)
            })
    }

    pub(crate) fn set_video_transition_parameter_values_and_keys(
        &mut self,
        id: VideoTransitionId,
        writes: &[ParameterValueWrite],
        keys: &[crate::openfx_host::OpenFxKeyEdit],
    ) -> mondrian_core::Result<bool> {
        let transition = editable_transition(self, id)?;
        let sequence = self.active_sequence().ok_or_else(no_active_sequence)?;
        let time = self.current_timeline_time()?.unwrap_or(sequence.playhead);
        let rate = sequence.settings.frame_rate;
        let mut targets = std::collections::HashSet::new();
        let mut mutations = Vec::with_capacity(writes.len());
        for write in writes {
            if writes.len() > 1 && !targets.insert(write.parameter()) {
                return Err(parameter_error(
                    "a Transition parameter may occur only once in a value batch",
                ));
            }
            let write = self.resolve_resource_parameter_write(write)?;
            if let Some(mutation) = transition.properties.prepare_parameter_write(&write, time)? {
                mutations.push(mutation);
            }
        }
        if !keys.is_empty() {
            mutations.extend(crate::openfx_effect::lower_native_key_edits(
                crate::openfx_effect::OpenFxParameterOwner::Transition(transition),
                rate,
                time,
                keys,
            )?);
        }
        if mutations.is_empty() {
            return Ok(false);
        }
        self.commit_active_sequence_edit("调整转场属性", |sequence| {
            let transition = sequence
                .video_transitions
                .iter_mut()
                .find(|transition| transition.id == id)
                .ok_or_else(|| transition_not_found(id))?;
            for mutation in mutations {
                transition.properties.apply_mutation(mutation)?;
            }
            if !keys.is_empty() {
                crate::openfx_effect::validate_authored_bytes(&transition.properties, rate)?;
            }
            Ok(())
        })?;
        Ok(true)
    }

    pub(in crate::app) fn toggle_video_transition_current_key(
        &mut self,
        payload: VideoTransitionParameterTargetPayload,
    ) -> mondrian_core::Result<()> {
        let transition = editable_transition(self, payload.transition_id)?;
        if !self.video_transition_key_edit_available(payload.transition_id, &payload.parameter) {
            return Err(parameter_error(
                "Transition parameter is stale or not animatable",
            ));
        }
        let sequence = self.active_sequence().ok_or_else(no_active_sequence)?;
        let time = self.current_timeline_time()?.unwrap_or(sequence.playhead);
        let (path, property) = transition
            .properties
            .property_by_address(&payload.parameter)
            .ok_or_else(|| parameter_error("stale Transition parameter address"))?;
        let mutation = if property.keyframe_at(time).is_some() {
            if property.keyframe_times().len() == 1 {
                PropertyMutation::ClearAnimation { path: path.to_owned(), time }
            } else {
                PropertyMutation::RemoveKeyframe { path: path.to_owned(), time }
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
        };
        self.commit_active_sequence_edit("切换转场关键帧", |sequence| {
            let transition = sequence
                .video_transitions
                .iter_mut()
                .find(|transition| transition.id == payload.transition_id)
                .ok_or_else(|| transition_not_found(payload.transition_id))?;
            transition.properties.apply_mutation(mutation)?;
            Ok(())
        })
    }
}

pub(in crate::app) fn editable_transition(
    state: &AppState,
    id: VideoTransitionId,
) -> mondrian_core::Result<&VideoTransition> {
    let sequence = state.active_sequence().ok_or_else(no_active_sequence)?;
    let transition = sequence
        .video_transitions
        .iter()
        .find(|transition| transition.id == id)
        .ok_or_else(|| transition_not_found(id))?;
    let (track_id, locked, _, _) =
        transition_endpoints(sequence, transition.left, transition.right)?;
    if locked {
        return Err(MondrianError::TrackLocked { track_id: track_id.to_string() });
    }
    Ok(transition)
}

fn parameter_error(reason: &str) -> MondrianError {
    MondrianError::WorkflowStepFailed {
        step_id: "video_transition_parameter".to_owned(),
        reason: reason.to_owned(),
    }
}
