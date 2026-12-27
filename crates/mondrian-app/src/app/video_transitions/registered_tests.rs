//! Author admission, not a native compatibility or pixel-processing fixture.
use super::*;
use crate::app::product_action::{ProductAction, VideoTransitionProductAction};
use mondrian_core::automation::{PropertyBag, PropertyDescriptor, PropertyValue};
use mondrian_core::{AssetId, Color, Resolution};
use mondrian_effects::*;
use mondrian_timeline::Sequence;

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
        panic!("authoring must not size a native processor")
    }
    fn prepare(
        &self,
        _: EffectFloatProcessorPreparation,
        _: &mut EffectProcessorControl<'_>,
    ) -> mondrian_core::Result<Box<dyn EffectFloatProcessorInstance>> {
        panic!("authoring must not create a native processor")
    }
}

fn registered_key() -> String {
    let key = format!("test.transition.author.{}", VideoTransitionId::new());
    register_effect_definition(
        EffectDefinition::new(
            &key,
            "Author Transition",
            PropertyBag::default(),
            EffectColorDomainContract::SCENE_LINEAR,
        )
        .with_property(
            PropertyDescriptor::new("gain", "Gain", PropertyValue::Double(0.25))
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
        .with_execution_contract(EffectExecutionContract {
            execution_modes: EffectExecutionModes::CPU_F32,
            roi_propagation: EffectRoiPropagation::UnknownRequiresFullFrame,
            ..EffectExecutionContract::IDENTITY
        })
        .with_project_properties(
            Arc::new(|geometry, properties| {
                let mut size = PropertyDescriptor::new(
                    "size",
                    "Size",
                    PropertyValue::DoubleVec2(geometry.canonical_size()),
                )
                .with_animatable(true);
                // This control intentionally has no UI numeric range.
                size.schema.numeric = None;
                properties.define(size);
                Ok(())
            }),
            0,
        )
        .with_video_transition_processor_factory(
            Arc::new(|_, _| panic!("authoring must not evaluate render parameters")),
            Arc::new(Declaration),
            0,
        ),
    )
    .unwrap();
    key
}

fn seconds(n: i64) -> TimelineTime {
    TimelineTime::new(n, 1).unwrap()
}
fn solid(start: i64, duration: i64) -> Clip {
    Clip::new_solid_color(
        AssetId::new(),
        Color::BLACK,
        seconds(start),
        seconds(duration),
    )
    .unwrap()
}
pub(super) fn state_and_payload() -> (AppState, VideoTransitionCreateRegisteredPayload) {
    let mut state = AppState::default();
    let mut sequence = Sequence::new("Registered author");
    sequence.settings.frame_rate = Rational::FPS_24;
    sequence.settings.resolution = Resolution {
        width: mondrian_timeline::SequenceSettings::MIN_WIDTH * 2,
        height: mondrian_timeline::SequenceSettings::MIN_HEIGHT,
    };
    sequence.settings.validate().unwrap();
    let left = solid(0, 2);
    let right = solid(2, 3);
    let payload = VideoTransitionCreateRegisteredPayload {
        definition_key: registered_key(),
        left_clip_id: left.id,
        right_clip_id: right.id,
        requested_range: TimelineTimeRange::new(seconds(1), seconds(2)).unwrap(),
        handle_policy: VideoTransitionHandlePolicy::Reject,
    };
    sequence.video_tracks[0].add_clip(left).unwrap();
    sequence.video_tracks[0].add_clip(right).unwrap();
    state.test_set_sequence(Some(sequence));
    (state, payload)
}
fn action(payload: VideoTransitionCreateRegisteredPayload) -> ProductAction {
    ProductAction::VideoTransition(VideoTransitionProductAction::CreateRegistered(payload))
}
fn assert_refused(state: &mut AppState, payload: VideoTransitionCreateRegisteredPayload) {
    let before = serde_json::to_value(state.active_sequence().unwrap()).unwrap();
    let generation = state.project_author_generation();
    let history = state.authoring_history().unwrap().diagnostics();
    assert!(state.dispatch_action(action(payload).into_external_action()).is_err());
    assert_eq!(
        serde_json::to_value(state.active_sequence().unwrap()).unwrap(),
        before
    );
    assert_eq!(state.project_author_generation(), generation);
    assert_eq!(
        state.authoring_history().unwrap().diagnostics().undo_entries,
        history.undo_entries
    );
    assert_eq!(
        state.authoring_history().unwrap().diagnostics().redo_entries,
        history.redo_entries
    );
}

#[test]
fn registered_transition_creation_owns_one_author_transaction_and_stable_state() {
    let (mut state, payload) = state_and_payload();
    let history = state.authoring_history().unwrap().diagnostics().undo_entries;
    assert!(state.product_action_availability().allows(&action(payload.clone())));
    state
        .dispatch_action(
            crate::app::ui_actions::video_transition_create_registered_action(payload.clone()),
        )
        .unwrap();
    let sequence = state.active_sequence().unwrap();
    let transition = sequence.video_transitions[0].clone();
    assert_eq!(
        transition.transition_type,
        VideoTransitionType::External { definition_id: payload.definition_key.clone() }
    );
    assert_eq!(transition.sequence_range, payload.requested_range);
    let geometry =
        super::super::animation_state::effect_project_geometry(&sequence.settings, "test").unwrap();
    assert_eq!(
        transition.properties.evaluate("size", TimelineTime::ZERO),
        Some(PropertyValue::DoubleVec2(geometry.canonical_size()))
    );
    assert!(sequence.video_tracks[0].clips.iter().all(|clip| clip.effects.is_empty()));
    assert_eq!(
        state.selected_video_transition().unwrap().transition_id,
        transition.id
    );
    assert_eq!(
        state.authoring_history().unwrap().diagnostics().undo_entries,
        history + 1
    );
    let saved: Sequence = serde_json::from_slice(&serde_json::to_vec(sequence).unwrap()).unwrap();
    assert_eq!(saved.video_transitions, sequence.video_transitions);
    assert!(state.undo_timeline().unwrap());
    assert!(state.active_sequence().unwrap().video_transitions.is_empty());
    assert!(state.redo_timeline().unwrap());
    assert_eq!(state.active_sequence().unwrap().video_transitions.len(), 1);
    assert_eq!(
        state.active_sequence().unwrap().video_transitions[0],
        transition
    );
    assert_refused(&mut state, payload);
}

#[test]
fn registered_transition_rejects_unavailable_wrong_kind_and_invalid_endpoints_without_edits() {
    let (mut state, payload) = state_and_payload();
    let non_transition = EffectType::BasicCorrection.key();
    assert!(effect_definition_by_key(&non_transition).is_some());
    for key in ["missing.definition", non_transition.as_str()] {
        let mut invalid = payload.clone();
        invalid.definition_key = key.to_owned();
        assert!(!state.product_action_availability().allows(&action(invalid.clone())));
        assert_refused(&mut state, invalid);
    }
    let mut invalid = payload.clone();
    std::mem::swap(&mut invalid.left_clip_id, &mut invalid.right_clip_id);
    assert_refused(&mut state, invalid);
    let mut invalid = payload.clone();
    invalid.requested_range = TimelineTimeRange::new(seconds(3), seconds(1)).unwrap();
    assert_refused(&mut state, invalid);
    state.active_sequence_mut_uncommitted().unwrap().video_tracks[0].is_locked = true;
    assert_refused(&mut state, payload);
}

#[test]
fn registered_transition_uses_original_finite_handles_and_explicit_shortening() {
    let (mut state, mut payload) = state_and_payload();
    let mut child = Sequence::new("Finite endpoint");
    let mut source = solid(0, 3);
    source.duration = TimelineTime::new(9, 4).unwrap();
    child.video_tracks[0].add_clip(source).unwrap();
    let left = Clip::new_nested_sequence(child.id, seconds(0), seconds(2), None).unwrap();
    payload.left_clip_id = left.id;
    state.test_add_sequence(child);
    state.active_sequence_mut_uncommitted().unwrap().video_tracks[0].clips[0] = left;
    assert_refused(&mut state, payload.clone());
    payload.handle_policy = VideoTransitionHandlePolicy::ShortenToAvailable;
    state.dispatch_action(action(payload.clone()).into_external_action()).unwrap();
    let transition = &state.active_sequence().unwrap().video_transitions[0];
    assert_eq!(
        transition.sequence_range.start,
        payload.requested_range.start
    );
    assert_eq!(
        transition.sequence_range.end().unwrap(),
        TimelineTime::new(9, 4).unwrap()
    );
    assert_eq!(
        state.video_transition_handle_state(transition.id).unwrap(),
        VideoTransitionHandleState::Available
    );
}

#[test]
fn registered_transition_commit_validation_rolls_back_duplicate_pair() {
    let (mut state, payload) = state_and_payload();
    state
        .create_cross_dissolve(
            payload.left_clip_id,
            payload.right_clip_id,
            payload.requested_range,
            payload.handle_policy,
        )
        .unwrap();
    let before = serde_json::to_value(state.active_sequence().unwrap()).unwrap();
    let generation = state.project_author_generation();
    let history = state.authoring_history().unwrap().diagnostics().undo_entries;
    // Call the owning transaction directly to exercise rollback past UI admission.
    assert!(state.create_registered_video_transition(payload).is_err());
    assert_eq!(
        serde_json::to_value(state.active_sequence().unwrap()).unwrap(),
        before
    );
    assert_eq!(state.project_author_generation(), generation);
    assert_eq!(
        state.authoring_history().unwrap().diagnostics().undo_entries,
        history
    );
}
