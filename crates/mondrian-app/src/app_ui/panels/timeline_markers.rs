//! Project effect-relative frame values onto the existing Sequence ruler.
use super::{AppState, TimelinePanelModel, VideoTransitionType, ViewerPreviewSource};
use crate::openfx_effect::OpenFxParameterOwner;
use mondrian_core::automation::PropertyValue;
use mondrian_core::TimelineTime;
use mondrian_effects::{effect_definition, effect_definition_by_key, EffectDefinition};

impl TimelinePanelModel {
    pub(crate) fn refresh_effect_markers(
        &mut self,
        state: &AppState,
        preview: Option<&dyn ViewerPreviewSource>,
    ) {
        self.effect_markers.clear();
        let Some(sequence) = state.active_sequence() else {
            return;
        };
        let time = state.current_timeline_time().ok().flatten().unwrap_or(sequence.playhead);
        let rate = sequence.settings.frame_rate;
        let mut append = |owner: OpenFxParameterOwner<'_>,
                          definition: &EffectDefinition,
                          author_time: TimelineTime,
                          origin: TimelineTime| {
            let parameters = definition.timeline_marker_parameters();
            if parameters.is_empty() {
                return;
            }
            let Ok(origin_frame) = origin.to_frame_coordinate(rate) else {
                return;
            };
            let id = owner.occurrence();
            let presentation =
                state.processor_feedback.presented_parameter_presentation(id, || {
                    preview.and_then(|source| source.presented_native_effect_frame(state, id))
                });
            for (path, initial_visibility) in parameters {
                let visible = presentation
                    .and_then(|rows| {
                        rows.iter().find(|row| row.parameter_path() == Some(path.as_str()))
                    })
                    .and_then(|row| row.show_time_marker)
                    .unwrap_or(*initial_visibility);
                if visible
                    && let Some(PropertyValue::Double(offset)) =
                        owner.properties().evaluate(owner.property_path(path).as_ref(), author_time)
                {
                    let frame = origin_frame + offset;
                    if frame.is_finite() && frame >= 0.0 {
                        self.effect_markers.push(frame);
                    }
                }
            }
        };
        if let Some(selection) = state.selected_video_transition() {
            if let Some(transition) = sequence
                .video_transitions
                .iter()
                .find(|transition| transition.id == selection.transition_id)
                && let VideoTransitionType::External { definition_id } = &transition.transition_type
                && let Some(definition) = effect_definition_by_key(definition_id)
            {
                append(
                    OpenFxParameterOwner::Transition(transition),
                    &definition,
                    time,
                    transition.sequence_range.start,
                );
            }
        } else if let Some(selection) = state.primary_selected_clip()
            && let Some(clip) = sequence.find_clip(selection.clip_id)
            && let Ok(origin) = clip.clip_to_timeline_time(TimelineTime::ZERO)
            && let Ok(author_time) = clip.clamped_visual_author_time(time)
        {
            for effect in &clip.effects {
                if let mondrian_core::effect_data::EffectType::External(_) = &effect.effect_type
                    && let Some(definition) = effect_definition(&effect.effect_type)
                {
                    append(
                        OpenFxParameterOwner::ClipEffect(effect),
                        &definition,
                        author_time,
                        origin,
                    );
                }
            }
        }
        self.effect_markers.sort_unstable_by(f64::total_cmp);
        self.effect_markers.dedup();
    }
}
