//! Sequence Transition rows in the existing browser; no Clip EffectType or
//! independent selection/default/author state is introduced here.
use super::*;
use crate::app::product_action::{
    VideoTransitionCreateRegisteredPayload, VideoTransitionProductAction,
};

pub(super) fn append_registered_transitions(
    model: &mut PanelListModel,
    state: &AppState,
    localizer: Option<&Localizer>,
) {
    let definitions = mondrian_effects::video_transition_library_definitions();
    if definitions.is_empty() {
        return;
    }
    model.items.push(
        PanelListItem::new(asset_text(
            localizer,
            "effect-video-transitions",
            "视频转场",
        ))
        .with_tree_node("sequence.video_transitions", true),
    );
    let selected = state.selected_clips();
    let target = (|| {
        let [first, second] = selected else {
            return None;
        };
        if !first.is_video_track || !second.is_video_track || first.track_id != second.track_id {
            return None;
        }
        let sequence = state.active_sequence()?;
        let track = sequence.video_tracks.iter().find(|track| track.id == first.track_id)?;
        let mut endpoints = track
            .clips
            .iter()
            .filter(|clip| clip.id == first.clip_id || clip.id == second.clip_id);
        let (left, right) = (endpoints.next()?, endpoints.next()?);
        let range = state.default_video_transition_creation_range(left.id, right.id).ok()?;
        Some((left.id, right.id, range))
    })();
    for definition in definitions {
        let mut row = PanelListItem::new(definition.display_name()).with_tree_depth(1);
        let action = target.and_then(|(left_clip_id, right_clip_id, requested_range)| {
            let action =
                ProductAction::VideoTransition(VideoTransitionProductAction::CreateRegistered(
                    VideoTransitionCreateRegisteredPayload {
                        definition_key: definition.key().to_owned(),
                        left_clip_id,
                        right_clip_id,
                        requested_range,
                        handle_policy: VideoTransitionHandlePolicy::Reject,
                    },
                ));
            state
                .product_action_availability()
                .allows(&action)
                .then(|| action.into_external_action())
        });
        if let Some(action) = action {
            row = row.with_activate_action(action);
        }
        model.items.push(row);
    }
}

/// Registry metadata is presentation only. A missing provider retains its
/// definition identity so the user can identify the plugin to restore.
pub(super) fn display_name(kind: &VideoTransitionType, localizer: Option<&Localizer>) -> String {
    match kind {
        VideoTransitionType::CrossDissolve => asset_text(
            localizer,
            "video-transition-cross-dissolve",
            "Cross Dissolve",
        ),
        VideoTransitionType::External { definition_id } => {
            mondrian_effects::effect_definition_by_key(definition_id)
                .map(|definition| definition.display_name().to_owned())
                .unwrap_or_else(|| definition_id.clone())
        }
    }
}

pub(super) fn inspector_transition_model(
    state: &AppState,
    localizer: &Localizer,
) -> Option<InspectorVideoTransitionModel> {
    let sequence = state.active_sequence()?;
    let selection = state.selected_video_transition()?;
    let transition = sequence
        .video_transitions
        .iter()
        .find(|transition| transition.id == selection.transition_id)?;
    let time = state.current_timeline_time().ok().flatten().unwrap_or(sequence.playhead);
    let mut properties: Vec<_> = transition
        .properties
        .iter()
        .filter(|(_, property)| !property.descriptor.ui_metadata.hidden_in_inspector)
        .collect();
    properties.sort_by(|(left_path, left), (right_path, right)| {
        left.descriptor
            .ui_metadata
            .display_order
            .unwrap_or(u32::MAX)
            .cmp(&right.descriptor.ui_metadata.display_order.unwrap_or(u32::MAX))
            .then_with(|| left_path.cmp(right_path))
    });
    let selected = state.selected_animation_keyframes_for_owner(
        crate::app::AnimationOwner::VideoTransition(transition.id),
    );
    let mut model = InspectorVideoTransitionModel {
        transition_id: transition.id,
        label: display_name(&transition.transition_type, Some(localizer)),
        current_keys: properties
            .iter()
            .filter(|(_, property)| property.keyframe_at(time).is_some())
            .map(|(_, property)| property.address())
            .collect(),
        properties: properties
            .into_iter()
            .map(|(path, property)| {
                let mut model = inspector_property_model(path, property, time, localizer);
                model.is_animatable = property.descriptor.schema.is_animatable
                    && property.default_interpolation().is_ok();
                model.numeric_curve = (|| {
                    if property.channel_count() != 1 {
                        return None;
                    }
                    let mut start = transition.sequence_range.start.min(time);
                    let mut end = transition.sequence_range.end().ok()?.max(time);
                    for key in property.channels().first()?.keyframes() {
                        start = start.min(key.time);
                        end = end.max(key.time);
                    }
                    let range =
                        mondrian_core::TimelineTimeRange::new(start, end.checked_sub(start).ok()?)
                            .ok()?;
                    numeric_curve_model_in_range(property, range, None, sequence.time_base(), time)
                        .map(|mut curve| {
                            curve.selected_keyframe_ids = selected
                                .iter()
                                .filter(|key| key.property.property == curve.property)
                                .map(|key| key.keyframe_id)
                                .collect();
                            InspectorPropertyCurveModel {
                                current_keyframe_id: property.keyframe_at(time).map(|key| key.id),
                                curve,
                            }
                        })
                })();
                model
            })
            .collect(),
        buttons: Vec::new(),
        groups: None,
    };
    if let VideoTransitionType::External { definition_id } = &transition.transition_type
        && let Some(definition) = mondrian_effects::effect_definition_by_key(definition_id)
    {
        model.buttons = definition
            .buttons()
            .iter()
            .cloned()
            .map(|mut button| {
                button.enabled &= transition.is_enabled;
                button
            })
            .collect();
        if let Some(layout) = definition.inspector_layout() {
            model.groups = Some(inspector_groups::InspectorEffectGroups::project(
                layout.clone(),
                &mut model.properties,
                &model.buttons,
            ));
        }
    }
    Some(model)
}

impl InspectorVideoTransitionModel {
    pub(super) fn refresh_parameter_editability(
        &mut self,
        state: &AppState,
        preview: Option<&dyn ViewerPreviewSource>,
        mut changed: impl FnMut(InspectorPresentationChange<'_>),
    ) {
        let Some(rows) = preview.and_then(|source| {
            state
                .processor_feedback
                .presented_parameter_presentation(self.transition_id, || {
                    source.presented_native_effect_frame(state, self.transition_id.into())
                })
        }) else {
            return;
        };
        let previous = if let Some(groups) = &mut self.groups {
            use inspector_groups::GroupPresentationChange;
            match groups.observe_presentation(rows) {
                GroupPresentationChange::Unchanged => None,
                GroupPresentationChange::Visibility => {
                    groups.rebuild_rows(&mut self.properties, &self.buttons);
                    changed(InspectorPresentationChange::GroupVisibility);
                    None
                }
                GroupPresentationChange::Editability => {
                    let prior: Vec<_> = self
                        .properties
                        .iter()
                        .map(InspectorEffectPropertyModel::is_enabled)
                        .collect();
                    let owner =
                        inspector_groups::InspectorEffectOwner::VideoTransition(self.transition_id);
                    let buttons = &self.buttons;
                    groups.apply_enabled(&mut self.properties, |index, enabled| {
                        changed(InspectorPresentationChange::Button {
                            owner,
                            button: &buttons[index],
                            enabled,
                        });
                    });
                    Some(prior)
                }
            }
        } else {
            None
        };
        for (index, property) in self.properties.iter_mut().enumerate() {
            let was_enabled =
                previous.as_ref().map_or_else(|| property.is_enabled(), |prior| prior[index]);
            property.native_enabled = Some(
                super::super::inspector_choice::presented_transition_parameter_enabled(
                    rows,
                    &property.path,
                    property.initially_disabled,
                ),
            );
            if was_enabled != property.is_enabled() {
                changed(InspectorPresentationChange::TransitionProperty {
                    transition_id: self.transition_id,
                    property,
                    current_key: property
                        .is_animatable
                        .then(|| self.current_keys.contains(&property.address)),
                });
            }
        }
    }

    pub(super) fn retain_parameter_editability(&mut self, previous: &Self) {
        if let (Some(groups), Some(prior)) = (&mut self.groups, &previous.groups) {
            groups.retain_presentation(prior, &mut self.properties, &self.buttons);
        }
        for property in &mut self.properties {
            if property.native_enabled.is_none() {
                property.native_enabled = previous
                    .properties
                    .iter()
                    .find(|prior| prior.address == property.address)
                    .and_then(|prior| prior.native_enabled);
            }
        }
    }
}

#[cfg(test)]
mod inspector_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use mondrian_effects::*;
    use std::sync::Arc;

    #[derive(Debug)]
    struct Declaration;
    impl EffectFloatProcessorFactory for Declaration {
        fn occurrence_kind(&self) -> EffectProcessorOccurrenceKind {
            EffectProcessorOccurrenceKind::VideoTransition
        }
        fn input_role(&self) -> EffectFloatProcessorInputRole {
            EffectFloatProcessorInputRole::NamedImages(std::num::NonZeroU16::new(2).unwrap())
        }
        fn requires_input_service(&self) -> bool {
            true
        }
        fn alpha_contract(&self) -> EffectAlphaContract {
            EffectAlphaContract::NATIVE_FLOAT
        }
        fn feedback_budget_bytes(&self) -> usize {
            0
        }
        fn storage(
            &self,
            _: EffectFloatProcessorSizing,
        ) -> mondrian_core::Result<EffectFloatProcessorStorage> {
            panic!("browsing must not size a processor")
        }
        fn prepare(
            &self,
            _: EffectFloatProcessorPreparation,
            _: &mut EffectProcessorControl<'_>,
        ) -> mondrian_core::Result<Box<dyn EffectFloatProcessorInstance>> {
            panic!("browsing/authoring must not prepare a processor")
        }
    }
    pub(super) fn definition() -> (String, String) {
        let key = format!(
            "test.transition.browser.{}",
            mondrian_core::VideoTransitionId::new()
        );
        let name = format!("Transition {key}");
        register_effect_definition(
            EffectDefinition::new(
                &key,
                &name,
                Default::default(),
                EffectColorDomainContract::SCENE_LINEAR,
            )
            .with_property(
                mondrian_core::automation::PropertyDescriptor::new(
                    "gain",
                    "Gain",
                    PropertyValue::Double(0.25),
                )
                .with_animatable(true)
                .with_numeric_contract(
                    mondrian_core::automation::ParameterUnit::Unitless,
                    mondrian_core::automation::ParameterNumericContract::closed(
                        -16.0,
                        16.0,
                        None,
                        mondrian_core::automation::ParameterInvalidValuePolicy::Reject,
                    )
                    .unwrap(),
                ),
            )
            .with_property(
                mondrian_core::automation::PropertyDescriptor::new(
                    "resource",
                    "Resource",
                    PropertyValue::Resource(ParameterResourceReference::Unbound),
                )
                .with_resource_contract(mondrian_core::ParameterResourceContract {
                    allowed_kinds: vec![mondrian_core::ParameterResourceKind::Uri],
                    path: None,
                    file_extensions: Vec::new(),
                }),
            )
            .with_execution_contract(EffectExecutionContract {
                execution_modes: EffectExecutionModes::CPU_F32,
                roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
                ..EffectExecutionContract::IDENTITY
            })
            .with_video_transition_processor_factory(
                Arc::new(|_, _| panic!("browser must not lower render parameters")),
                Arc::new(Declaration),
                0,
            ),
        )
        .unwrap();
        (key, name)
    }
    pub(super) fn seconds(n: i64) -> TimelineTime {
        TimelineTime::new(n, 1).unwrap()
    }
    pub(super) fn fixture() -> (AppState, [ClipId; 3]) {
        let mut sequence = Sequence::new("Browser endpoints");
        sequence.settings.frame_rate = Rational::FPS_24;
        let mut ids = Vec::new();
        for position in [0, 2, 4] {
            let clip =
                Clip::new_solid_color(AssetId::new(), Color::BLACK, seconds(position), seconds(2))
                    .unwrap();
            ids.push(clip.id);
            sequence.video_tracks[0].add_clip(clip).unwrap();
        }
        let mut state = AppState::default();
        state.test_set_sequence(Some(sequence));
        (state, ids.try_into().unwrap())
    }
    pub(super) fn select_pair(state: &mut AppState, first: ClipId, second: ClipId) {
        state.select_clip_by_id(first).unwrap();
        state
            .select_clip_unit_by_id(second, crate::app::ClipSelectionMode::Toggle)
            .unwrap();
    }
    pub(super) fn row(state: &AppState, name: &str) -> PanelListItem {
        PanelListModel::from_app_effect_registry(state)
            .items
            .into_iter()
            .find(|row| row.title == name)
            .unwrap()
    }

    #[test]
    fn registered_transition_browser_uses_original_selection_defaults_and_author_action() {
        let (key, name) = definition();
        assert!(!effect_library_types().iter().any(|kind| kind.key() == key));
        let (mut state, ids) = fixture();
        // Reverse click order must still route From/To in author Track order.
        select_pair(&mut state, ids[1], ids[0]);
        let generation = state.project_author_generation();
        let item = row(&state, &name);
        assert_eq!(state.project_author_generation(), generation);
        assert_eq!(item.tree_depth, 1);
        let action = item.activate_action.unwrap();
        let Some(ProductAction::VideoTransition(VideoTransitionProductAction::CreateRegistered(
            payload,
        ))) = ProductAction::decode_external(&action).unwrap()
        else {
            panic!("Sequence Transition action required");
        };
        assert_eq!(payload.definition_key, key);
        assert_eq!(
            (payload.left_clip_id, payload.right_clip_id),
            (ids[0], ids[1])
        );
        assert_eq!(
            payload.requested_range,
            state.default_video_transition_creation_range(ids[0], ids[1]).unwrap()
        );
        assert_eq!(payload.handle_policy, VideoTransitionHandlePolicy::Reject);
        let history = state.authoring_history().unwrap().diagnostics().undo_entries;
        state.dispatch_action(action.clone()).unwrap();
        assert_eq!(
            state.authoring_history().unwrap().diagnostics().undo_entries,
            history + 1
        );
        assert!(state.selected_video_transition().is_some());
        assert!(state.active_sequence().unwrap().video_tracks[0]
            .clips
            .iter()
            .all(|clip| clip.effects.is_empty()));
        // An already-built row is just an intent, never authority to duplicate.
        assert!(state.dispatch_action(action).is_err());
        assert_eq!(
            state.authoring_history().unwrap().diagnostics().undo_entries,
            history + 1
        );
        assert!(state.undo_timeline().unwrap());
        assert!(state.active_sequence().unwrap().video_transitions.is_empty());
    }

    #[test]
    fn registered_transition_browser_stays_browsable_without_valid_edit_pair() {
        let (_, name) = definition();
        let (mut state, ids) = fixture();
        assert!(row(&state, &name).activate_action.is_none());
        state.select_clip_by_id(ids[0]).unwrap();
        assert!(row(&state, &name).activate_action.is_none());
        select_pair(&mut state, ids[0], ids[2]);
        assert!(row(&state, &name).activate_action.is_none());
        select_pair(&mut state, ids[0], ids[1]);
        state.active_sequence_mut_uncommitted().unwrap().video_tracks[0].is_locked = true;
        let item = row(&state, &name);
        assert!(item.activate_action.is_none());
        assert!(!item.disabled);
        assert!(item.subtitle.is_empty() && item.icon.is_none() && item.badge.is_none());
    }

    #[test]
    fn registered_transition_browser_localizes_presentation_without_changing_action() {
        let (_, name) = definition();
        let (mut state, ids) = fixture();
        select_pair(&mut state, ids[0], ids[1]);
        let localized = |locale| {
            let localizer = Localizer::new(locale).unwrap();
            PanelListModel::from_app_effect_registry_with_localizer(&state, Some(&localizer))
        };
        let en = localized(AppUiLocale::EnUs);
        let zh = localized(AppUiLocale::ZhCn);
        let category = |model: &PanelListModel| {
            model
                .items
                .iter()
                .find(|item| item.tree_id.as_deref() == Some("sequence.video_transitions"))
                .unwrap()
                .title
                .clone()
        };
        assert_eq!(category(&en), "Video transitions");
        assert_eq!(category(&zh), "视频转场");
        let action = |model: PanelListModel| {
            model.items.into_iter().find(|item| item.title == name).unwrap().activate_action
        };
        assert_eq!(action(en), action(zh));
    }
}
