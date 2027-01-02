//! Reshape uses the renderer's oriented arc coordinates for both picking and
//! animation. The Viewer owns transient gestures only. A release is revalidated
//! here before entering the normal parameter and undo path.

use super::*;
use crate::app::ui_actions::{
    visual_effect_set_parameter_value_action, VisualEffectSetParameterValuePayload,
    APP_SHELL_NAMESPACE,
};
use mondrian_core::MaskCorrespondencePoints;
use mondrian_editor_state::AuthoringSessionId;
use mondrian_ui_widgets::viewer_surface::correspondence::{
    CorrespondenceAction, ViewerContourVertex, ViewerCorrespondence,
};
use serde::{Deserialize, Serialize};

const EDIT: &str = "viewer_reshape_pairs";

#[derive(Debug, Clone, PartialEq)]
pub(in crate::app_ui) struct ViewerReshapeModel {
    target: Target,
    overlay: ViewerCorrespondence,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Target {
    session: AuthoringSessionId,
    clip_id: ClipId,
    effect_id: EffectId,
    parameter: AnimationParameterAddress,
    author_time: TimelineTime,
    masks: [MaskId; 2],
}

pub(super) fn project(
    state: &AppState,
    sequence: &Sequence,
    transform: &ViewerClipTransformModel,
) -> Option<ViewerReshapeModel> {
    let selected = state.primary_selected_effect()?;
    if !transform.overlay.editable || transform.clip_id != selected.clip.clip_id {
        return None;
    }
    let (_, clip) = clip_for_selection(sequence, &selected.clip)?;
    let effect = clip.effects.iter().find(|effect| {
        effect.id == selected.effect_id
            && effect.is_enabled
            && effect.effect_type == EffectType::Reshape
    })?;
    let time = state.current_timeline_time().ok()?.unwrap_or(sequence.playhead);
    let author_time = clip.clamped_visual_author_time(time).ok()?;
    let mask = |name| {
        let id = effect
            .evaluate_mask_reference_parameter(&effect.effect_type.parameter_id(name).ok()?)??;
        let mask = clip.mask(id)?;
        (mask.enabled && !mask.locked).then(|| (id, mask.evaluate_at(author_time).shape))
    };
    let (source_id, source) = mask("source_mask")?;
    let (destination_id, destination) = mask("destination_mask")?;
    let id = effect.effect_type.parameter_id("correspondence_points").ok()?;
    let parameter = effect.properties.unique_address_for_parameter_id(&id)?;
    let PropertyValue::MaskCorrespondencePoints(points) =
        effect.evaluate_parameter(&id, author_time)?
    else {
        return None;
    };

    let transform = transform.overlay;
    let geometry = viewer_source_geometry(state, sequence, clip, transform.frame_extent)?;
    let [a, b, tx, c, d, ty] = geometry.display_from_source;
    let [w, h] = transform.frame_extent;
    let paths = mondrian_effects::mask_deformation::correspondence_contours(
        &source,
        &destination,
        geometry.source_extent.map(f64::from),
    )
    .ok()?
    .map(|path| {
        path.into_iter()
            .map(|vertex| {
                let [x, y] = vertex.position.map(|n| n as f32);
                ViewerContourVertex {
                    local: [(a * x + b * y + tx) * w, (c * x + d * y + ty) * h],
                    arc: vertex.arc,
                }
            })
            .collect::<Vec<_>>()
            .into()
    });
    Some(ViewerReshapeModel {
        target: Target {
            session: state.authoring_session_id()?,
            clip_id: clip.id,
            effect_id: effect.id,
            parameter,
            author_time,
            masks: [source_id, destination_id],
        },
        overlay: ViewerCorrespondence { transform, paths, points },
    })
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    target: Target,
    original: MaskCorrespondencePoints,
    points: MaskCorrespondencePoints,
}

impl ViewerReshapeModel {
    fn on_edit(&self) -> Box<CorrespondenceAction> {
        let target = self.target.clone();
        let original = self.overlay.points.clone();
        Box::new(move |points| Action::Custom {
            namespace: APP_SHELL_NAMESPACE.into(),
            name: EDIT.into(),
            payload: serde_json::to_value(Edit {
                target: target.clone(),
                original: original.clone(),
                points,
            })
            .expect("a validated pair list is serializable"),
        })
    }
}

pub(in crate::app_ui) fn configure(
    surface: &mut ViewerSurface,
    model: Option<&ViewerReshapeModel>,
) {
    surface.replace_correspondence_projection(model.map(|m| (m.overlay.clone(), m.on_edit())));
}

pub(in crate::app_ui) fn resolve(
    action: &Action,
    state: &AppState,
    displayed: Option<&ViewerReshapeModel>,
) -> Option<Option<Action>> {
    let Action::Custom { namespace, name, payload } = action else {
        return None;
    };
    if namespace != APP_SHELL_NAMESPACE || name != EDIT {
        return None;
    }
    Some(displayed.and_then(|model| {
        let edit: Edit = serde_json::from_value(payload.clone()).ok()?;
        if model.target != edit.target
            || model.overlay.points != edit.original
            || edit.original == edit.points
        {
            return None;
        }
        let sequence = state.active_sequence()?;
        let transform = viewer_clip_transform_model(state, sequence)?;
        if project(state, sequence, &transform)?.ne(model) {
            return None;
        }
        Some(visual_effect_set_parameter_value_action(
            VisualEffectSetParameterValuePayload {
                clip_id: edit.target.clip_id,
                effect_id: edit.target.effect_id,
                write: ParameterValueWrite::Value {
                    parameter: edit.target.parameter,
                    value: PropertyValue::MaskCorrespondencePoints(edit.points),
                },
            },
        ))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_core::mask_data::{MaskComponent, MaskEvaluation, MaskParticipation};

    #[test]
    fn reshape_viewer_commits_one_undoable_edit_and_consumes_stale_releases() {
        let mut state = AppState::new();
        let mut sequence = Sequence::new("Pairs");
        let mut clip = Clip::new_solid_color(
            AssetId::new(),
            mondrian_core::Color::BLACK,
            TimelineTime::ZERO,
            TimelineTime::new(2, 1).unwrap(),
        )
        .unwrap();
        let clip_id = clip.id;
        let mut effect = mondrian_effects::instantiate_effect_node(EffectType::Reshape).unwrap();
        let effect_id = effect.id;
        for key in ["source_mask", "destination_mask"] {
            let mut mask = MaskComponent::new(
                key.into(),
                MaskEvaluation {
                    shape: MaskShape::Rectangle {
                        x: 0.1,
                        y: 0.2,
                        width: 0.4,
                        height: 0.4,
                        corner_radius: 0.0,
                    },
                    ..Default::default()
                },
            );
            mask.participation = MaskParticipation::EffectOnly;
            let id = clip.add_mask_component(mask);
            effect
                .set_static_value_by_parameter(
                    &EffectType::Reshape.parameter_id(key).unwrap(),
                    PropertyValue::MaskReference(Some(id)),
                )
                .unwrap();
        }
        clip.add_effect_node(effect);
        sequence.video_tracks[0].add_clip(clip).unwrap();
        state.test_set_sequence(Some(sequence));
        state.select_effect_by_id(clip_id, effect_id).unwrap();
        let current = |state: &AppState| {
            let sequence = state.active_sequence().unwrap();
            project(
                state,
                sequence,
                &viewer_clip_transform_model(state, sequence).unwrap(),
            )
            .unwrap()
        };
        let original = current(&state);
        let points = original.overlay.points.with_inserted_at(true, 0.125).unwrap();
        let release = original.on_edit()(points.clone());
        assert!(resolve(&release, &state, None).unwrap().is_none());
        let action = resolve(&release, &state, Some(&original)).unwrap().unwrap();
        state.dispatch_action(action).unwrap();
        assert_eq!(current(&state).overlay.points, points);
        assert!(resolve(&release, &state, Some(&original)).unwrap().is_none());
        assert!(state.undo_timeline().unwrap());
        assert_eq!(current(&state), original);
        state.select_mask_by_id(clip_id, original.target.masks[0]).unwrap();
        assert!(resolve(&release, &state, Some(&original)).unwrap().is_none());
    }
}
