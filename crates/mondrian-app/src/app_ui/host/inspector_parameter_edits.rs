use crate::app::parameter_gesture::{
    ParameterCurveGestureTarget, ParameterGestureAction, ParameterGestureEdit, ParameterOwner,
};
use crate::app::product_action::{
    CurveClipboardOperation, ProductAction, VideoTransitionProductAction, VisualEffectProductAction,
};
use crate::app_ui::inspector_choice::{presented_enabled, presented_transition_parameter_enabled};
use crate::app_ui::panels::inspector_groups::enclosing_groups_allow_edit;
use crate::app_ui::resource_dialog::InspectorPropertyTarget;
use mondrian_core::automation::AnimationParameterAddress;
use mondrian_core::effect_data::EffectType;
use mondrian_editor_state::Action;
use mondrian_effects::effect::EffectInspectorItem;
use mondrian_effects::EffectProcessorOccurrenceId;

use super::{AppState, AppUiHost};

impl AppUiHost {
    fn native_parameter_editability(
        &self,
        state: &AppState,
        owner: ParameterOwner,
        parameter: &AnimationParameterAddress,
    ) -> Option<bool> {
        let sequence = state.active_sequence()?;
        let (occurrence, definition, properties) = match owner {
            ParameterOwner::Effect { clip_id, effect_id } => {
                let effect = sequence
                    .find_clip(clip_id)?
                    .effects
                    .iter()
                    .find(|effect| effect.id == effect_id)?;
                if !matches!(effect.effect_type, EffectType::External(_)) {
                    return None;
                }
                (
                    EffectProcessorOccurrenceId::Effect(effect_id),
                    mondrian_effects::effect_definition(&effect.effect_type),
                    &effect.properties,
                )
            }
            ParameterOwner::VideoTransition(id) => {
                let transition = sequence.video_transitions.iter().find(|entry| entry.id == id)?;
                let mondrian_timeline::VideoTransitionType::External { definition_id } =
                    &transition.transition_type
                else {
                    return None;
                };
                (
                    EffectProcessorOccurrenceId::VideoTransition(id),
                    mondrian_effects::effect_definition_by_key(definition_id),
                    &transition.properties,
                )
            }
            _ => return None,
        };
        let (path, property) = properties.property_by_address(parameter)?;
        let layout = definition
            .as_ref()
            .and_then(|definition| definition.inspector_layout())
            .map(AsRef::as_ref);
        let group_allows_edit = |presentation| {
            enclosing_groups_allow_edit(
                layout,
                presentation,
                |entry| matches!(entry, EffectInspectorItem::Parameter(id) if id == &parameter.parameter_id),
            )
        };
        let initially_disabled = property.descriptor.ui_metadata.initially_disabled;
        let rows = state.processor_feedback.presented_parameter_presentation(occurrence, || {
            self.presented_native_effect_frame(occurrence)
        });
        rows.map(|rows| {
            group_allows_edit(rows)
                && match occurrence {
                    EffectProcessorOccurrenceId::Effect(effect_id) => {
                        presented_enabled(rows, effect_id, path, initially_disabled)
                    }
                    EffectProcessorOccurrenceId::VideoTransition(_) => {
                        presented_transition_parameter_enabled(rows, path, initially_disabled)
                    }
                }
        })
        .or_else(|| {
            let target = match owner {
                ParameterOwner::Effect { clip_id, effect_id } => InspectorPropertyTarget::Effect {
                    clip_id,
                    effect_id,
                    parameter: parameter.clone(),
                },
                ParameterOwner::VideoTransition(transition_id) => {
                    InspectorPropertyTarget::VideoTransition {
                        transition_id,
                        parameter: parameter.clone(),
                    }
                }
                _ => unreachable!("the owner was validated above"),
            };
            self.root.inspector_parameter_enabled(&target)
        })
        .or_else(|| Some(group_allows_edit(&[]) && !initially_disabled))
    }

    pub(super) fn cancel_disabled_inspector_gesture(&self) {
        let blocked = {
            let state = self.app_state.borrow();
            state.visual_parameter_gesture_matching(|owner, parameter| {
                self.native_parameter_editability(&state, owner, parameter) == Some(false)
            })
        };
        if let Some(gesture_id) = blocked {
            if let Err(error) = self
                .app_state
                .borrow_mut()
                .dispatch_action(ParameterGestureAction::Cancel { gesture_id }.action())
            {
                tracing::warn!(%error, "could not cancel disabled OpenFX parameter gesture");
            }
            self.force_model_refresh.set(true);
            self.preview_dirty.set(true);
        }
    }

    /// Recheck the visible instance before a queued widget edit enters history.
    pub(super) fn inspector_native_parameter_action_blocked(
        &self,
        action: &Action,
        gesture: Option<&ParameterGestureAction>,
    ) -> bool {
        let state = self.app_state.borrow();
        let blocked = |owner, address: &AnimationParameterAddress| {
            self.native_parameter_editability(&state, owner, address) == Some(false)
        };
        let effect_blocked = |clip_id, effect_id, address: &AnimationParameterAddress| {
            blocked(ParameterOwner::Effect { clip_id, effect_id }, address)
        };
        let transition_blocked = |id, address: &AnimationParameterAddress| {
            blocked(ParameterOwner::VideoTransition(id), address)
        };
        match gesture {
            Some(
                ParameterGestureAction::Begin { edit, .. }
                | ParameterGestureAction::Update { edit, .. },
            ) => {
                return match edit {
                    ParameterGestureEdit::Effect(edit) => {
                        effect_blocked(edit.clip_id, edit.effect_id, edit.write.parameter())
                    }
                    ParameterGestureEdit::EffectCurve(edit) => {
                        effect_blocked(edit.clip_id, edit.effect_id, &edit.parameter)
                    }
                    ParameterGestureEdit::VideoTransition(edit) => {
                        transition_blocked(edit.transition_id, edit.write.parameter())
                    }
                    ParameterGestureEdit::VideoTransitionCurve(edit) => {
                        transition_blocked(edit.transition_id, &edit.parameter)
                    }
                    _ => false,
                };
            }
            Some(ParameterGestureAction::BeginCurve {
                target: ParameterCurveGestureTarget::Effect { clip_id, effect_id, parameter },
                ..
            }) => return effect_blocked(*clip_id, *effect_id, parameter),
            Some(ParameterGestureAction::BeginCurve {
                target: ParameterCurveGestureTarget::VideoTransition { transition_id, parameter },
                ..
            }) => return transition_blocked(*transition_id, parameter),
            Some(ParameterGestureAction::Finish { gesture_id }) => {
                return state.visual_parameter_gesture_matching(blocked) == Some(*gesture_id);
            }
            Some(_) => return false,
            None => {}
        }
        use crate::app::ui_actions::{VIDEO_TRANSITION_NAMESPACE, VISUAL_EFFECT_NAMESPACE};
        if !matches!(action, Action::Custom { namespace, .. }
            if namespace == VISUAL_EFFECT_NAMESPACE || namespace == VIDEO_TRANSITION_NAMESPACE)
        {
            return false;
        }
        match ProductAction::decode_external(action) {
            Ok(Some(ProductAction::VisualEffect(
                VisualEffectProductAction::SetParameterValue(edit),
            ))) => effect_blocked(edit.clip_id, edit.effect_id, edit.write.parameter()),
            Ok(Some(ProductAction::VisualEffect(VisualEffectProductAction::EditNumericCurve(
                edit,
            )))) => effect_blocked(edit.clip_id, edit.effect_id, &edit.parameter),
            Ok(Some(ProductAction::VisualEffect(VisualEffectProductAction::ToggleCurrentKey(
                edit,
            )))) => effect_blocked(edit.clip_id, edit.effect_id, &edit.parameter),
            Ok(Some(ProductAction::VideoTransition(action))) => match action {
                VideoTransitionProductAction::SetParameterValue(edit) => {
                    transition_blocked(edit.transition_id, edit.write.parameter())
                }
                VideoTransitionProductAction::EditNumericCurve(edit) => {
                    transition_blocked(edit.transition_id, &edit.parameter)
                }
                VideoTransitionProductAction::ToggleCurrentKey(edit) => {
                    transition_blocked(edit.transition_id, &edit.parameter)
                }
                VideoTransitionProductAction::CurveClipboard(edit)
                    if !matches!(edit.operation, CurveClipboardOperation::Copy { .. }) =>
                {
                    transition_blocked(edit.transition_id, &edit.parameter)
                }
                _ => false,
            },
            _ => false,
        }
    }
}
