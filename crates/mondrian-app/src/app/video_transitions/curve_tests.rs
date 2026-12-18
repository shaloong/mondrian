//! Author/selection/gesture contract over real Sequence Transition properties.
//! The declaration fixture panics if authoring tries to create a native DSP.
use super::parameter_tests::{fixture, history};
use super::*;
use crate::app::parameter_gesture::{
    ParameterCurveGestureTarget, ParameterGestureAction, ParameterGestureEdit,
};
use crate::app::product_action::{
    ClipCurveEditPayload, ProductAction, VideoTransitionEditNumericCurvePayload,
    VideoTransitionProductAction,
};
use crate::app::ui_actions::{video_transition_edit_numeric_curve_action, ClipCurveAuthorPoint};
use crate::app::{AnimationKeyframeSelection, AnimationOwner, AnimationPropertySelection};
use mondrian_core::automation::{AnimatedProperty, AnimationChannelValue, InterpolationType};
use mondrian_core::{AnimationParameterAddress, AuthoringGestureId, KeyframeId};

fn time(n: i64, d: i64) -> TimelineTime {
    TimelineTime::new(n, d).unwrap()
}

fn request(
    id: VideoTransitionId,
    parameter: &AnimationParameterAddress,
    edit: ClipCurveEditPayload,
) -> VideoTransitionEditNumericCurvePayload {
    VideoTransitionEditNumericCurvePayload {
        transition_id: id,
        parameter: parameter.clone(),
        edit,
    }
}
fn apply(
    state: &mut AppState,
    id: VideoTransitionId,
    parameter: &AnimationParameterAddress,
    edit: ClipCurveEditPayload,
) {
    state
        .dispatch_action(video_transition_edit_numeric_curve_action(request(
            id, parameter, edit,
        )))
        .unwrap();
}
fn property(
    state: &AppState,
    id: VideoTransitionId,
    address: &AnimationParameterAddress,
) -> AnimatedProperty {
    state
        .active_sequence()
        .unwrap()
        .video_transitions
        .iter()
        .find(|transition| transition.id == id)
        .unwrap()
        .properties
        .property_by_address(address)
        .unwrap()
        .1
        .clone()
}
fn insert(
    state: &mut AppState,
    id: VideoTransitionId,
    address: &AnimationParameterAddress,
    at: TimelineTime,
    value: f64,
) -> KeyframeId {
    apply(
        state,
        id,
        address,
        ClipCurveEditPayload::Upsert {
            keyframe_id: None,
            point: ClipCurveAuthorPoint {
                time: at,
                value: AnimationChannelValue::Number(value),
            },
        },
    );
    property(state, id, address).keyframe_at(at).unwrap().id
}

#[test]
fn transition_curve_edits_keep_sequence_time_key_metadata_and_one_authority() {
    let (mut state, id, address) = fixture();
    let left = insert(&mut state, id, &address, time(-1, 3), 2.0);
    let right = insert(&mut state, id, &address, time(7, 2), 4.0);
    let authored = state.active_sequence().unwrap().video_transitions[0].clone();
    assert!(time(-1, 3) < authored.sequence_range.start);
    assert!(time(7, 2) > authored.sequence_range.end().unwrap());
    apply(
        &mut state,
        id,
        &address,
        ClipCurveEditPayload::SetInterpolations {
            keyframe_ids: vec![left, right],
            interpolation: InterpolationType::EaseIn,
        },
    );
    let before = property(&state, id, &address);
    let original_key = before
        .channel(0)
        .unwrap()
        .keyframes()
        .iter()
        .find(|key| key.id == left)
        .unwrap();
    let h = history(&state).0;
    apply(
        &mut state,
        id,
        &address,
        ClipCurveEditPayload::Move {
            keyframe_id: left,
            time: Some(time(-2, 3)),
            value: Some(AnimationChannelValue::Number(3.0)),
        },
    );
    let moved = property(&state, id, &address);
    let moved_key =
        moved.channel(0).unwrap().keyframes().iter().find(|key| key.id == left).unwrap();
    assert_eq!(moved_key.time, time(-2, 3));
    assert_eq!(moved_key.id, original_key.id);
    assert_eq!(moved_key.interp_in, original_key.interp_in);
    assert_eq!(moved_key.interp_out, original_key.interp_out);
    assert_eq!(moved_key.temporal_flags, original_key.temporal_flags);
    assert_eq!(history(&state).0, h + 1);
    apply(
        &mut state,
        id,
        &address,
        ClipCurveEditPayload::ShiftMany { keyframe_ids: vec![left, right], delta: time(1, 7) },
    );
    apply(
        &mut state,
        id,
        &address,
        ClipCurveEditPayload::TransformMany {
            keyframe_ids: vec![left, right],
            time_delta: time(-3, 7),
            value_delta: 0.5,
            steps: 0,
        },
    );
    let transformed = property(&state, id, &address);
    assert_eq!(
        transformed.keyframe_by_id(left).unwrap().time,
        time(-2, 3).checked_sub(time(2, 7)).unwrap()
    );
    assert_eq!(
        transformed.keyframe_by_id(right).unwrap().time,
        time(7, 2).checked_sub(time(2, 7)).unwrap()
    );
    assert_eq!(
        state.active_sequence().unwrap().video_transitions[0].sequence_range,
        authored.sequence_range
    );
    assert!(state.active_sequence().unwrap().video_tracks[0]
        .clips
        .iter()
        .all(|clip| clip.effects.is_empty()));
    let retain_time = time(-5, 2);
    let retained = transformed.evaluate(retain_time);
    let snapshot = state.active_sequence().unwrap().clone();
    apply(
        &mut state,
        id,
        &address,
        ClipCurveEditPayload::RemoveMany { keyframe_ids: vec![left, right], retain_time },
    );
    assert!(property(&state, id, &address).keyframe_times().is_empty());
    assert_eq!(property(&state, id, &address).static_value(), &retained);
    assert!(state
        .selected_animation_keyframes_for_owner(AnimationOwner::VideoTransition(id))
        .is_empty());
    assert!(state.undo_timeline().unwrap());
    assert!(state.active_sequence().unwrap().author_state_eq_ignoring_revision(&snapshot));
    let saved: mondrian_timeline::Sequence =
        serde_json::from_value(serde_json::to_value(state.active_sequence().unwrap()).unwrap())
            .unwrap();
    assert_eq!(
        saved.video_transitions,
        state.active_sequence().unwrap().video_transitions
    );
    assert!(state.redo_timeline().unwrap());
    assert_eq!(property(&state, id, &address).static_value(), &retained);
}

#[test]
fn transition_curve_refusals_preserve_author_state_generation_and_history() {
    let (mut state, id, address) = fixture();
    let first = insert(&mut state, id, &address, time(1, 2), 2.0);
    insert(&mut state, id, &address, time(7, 2), 4.0);
    let bad_owner = VideoTransitionId::new();
    let mut stale = address.clone();
    stale.animation_track_id = mondrian_core::AnimationTrackId::new();
    let upsert = || ClipCurveEditPayload::Upsert {
        keyframe_id: None,
        point: ClipCurveAuthorPoint {
            time: time(9, 2),
            value: AnimationChannelValue::Number(1.0),
        },
    };
    let compound = state.active_sequence().unwrap().video_transitions[0]
        .properties
        .address_for_path("size")
        .unwrap();
    for payload in [
        request(bad_owner, &address, upsert()),
        request(id, &stale, upsert()),
        request(id, &compound, upsert()),
        request(
            id,
            &address,
            ClipCurveEditPayload::Move {
                keyframe_id: first,
                time: Some(time(7, 2)),
                value: None,
            },
        ),
    ] {
        let before = state.active_sequence().unwrap().clone();
        let generation = state.project_author_generation();
        let h = history(&state);
        let product = ProductAction::VideoTransition(
            VideoTransitionProductAction::EditNumericCurve(Box::new(payload)),
        );
        assert!(!state.product_action_availability().allows(&product));
        assert!(state.dispatch_action(product.into_external_action()).is_err());
        assert_eq!(state.active_sequence().unwrap(), &before);
        assert_eq!(state.project_author_generation(), generation);
        assert_eq!(history(&state), h);
    }
    state.active_sequence_mut_uncommitted().unwrap().video_tracks[0].is_locked = true;
    let before = state.active_sequence().unwrap().clone();
    let generation = state.project_author_generation();
    let h = history(&state);
    assert!(state
        .dispatch_action(video_transition_edit_numeric_curve_action(request(
            id,
            &address,
            upsert()
        )))
        .is_err());
    assert_eq!(state.active_sequence().unwrap(), &before);
    assert_eq!(state.project_author_generation(), generation);
    assert_eq!(history(&state), h);
    let mut wire = serde_json::to_value(request(id, &address, upsert())).unwrap();
    wire["owner_range"] = serde_json::json!({"start": 0, "duration": 1});
    let action = mondrian_editor_state::Action::Custom {
        namespace: crate::app::product_action::VIDEO_TRANSITION_NAMESPACE.into(),
        name: crate::app::product_action::VIDEO_TRANSITION_EDIT_NUMERIC_CURVE.into(),
        payload: wire,
    };
    assert!(
        ProductAction::decode_external(&action).is_err(),
        "UI cannot override the author clock domain"
    );
}

#[test]
fn transition_animation_selection_keeps_real_owner_and_prunes_stale_properties() {
    let (mut state, id, address) = fixture();
    let keyframe_id = insert(&mut state, id, &address, time(7, 2), 4.0);
    let owner = AnimationOwner::VideoTransition(id);
    let selected = AnimationKeyframeSelection {
        property: AnimationPropertySelection { owner, property: address.clone() },
        keyframe_id,
    };
    assert!(state.is_animation_keyframe_selected(&selected));
    assert_eq!(
        state.active_animation_property_address(owner),
        Some(&address)
    );
    let clip_id = state.active_sequence().unwrap().video_tracks[0].clips[0].id;
    assert!(state.selected_animation_keyframes_for_clip(clip_id).is_empty());
    state.animation_selection.selected_keyframes.insert(AnimationKeyframeSelection {
        property: AnimationPropertySelection {
            owner: AnimationOwner::Clip(clip_id),
            property: address.clone(),
        },
        keyframe_id,
    });
    state.prune_selection_to_active_sequence();
    assert_eq!(state.animation_selection.selected_keyframes.len(), 1);
    assert!(state.is_animation_keyframe_selected(&selected));
    state.select_clip_by_id(clip_id).unwrap();
    assert!(state.animation_selection.selected_keyframes.is_empty());
    assert_eq!(
        state.active_animation_property_address(owner),
        Some(&address),
        "remembered owner remains distinct from primary Clip selection"
    );
    state.select_video_transition_by_id(id).unwrap();
    state.select_animation_keyframe_only(selected);
    state
        .dispatch_action(
            ProductAction::VideoTransition(VideoTransitionProductAction::Remove(
                crate::app::product_action::VideoTransitionTargetPayload { transition_id: id },
            ))
            .into_external_action(),
        )
        .unwrap();
    state.prune_selection_to_active_sequence();
    assert!(state.active_animation_property_address(owner).is_none());
    assert!(state.animation_selection.selected_keyframes.is_empty());
}

#[test]
fn transition_curve_deletion_preserves_other_parameter_selection_and_author_state() {
    let (mut state, id, address) = fixture();
    let left = insert(&mut state, id, &address, time(1, 2), 2.0);
    let right = insert(&mut state, id, &address, time(7, 2), 4.0);
    let size = state.active_sequence().unwrap().video_transitions[0]
        .properties
        .address_for_path("size")
        .unwrap();
    state
        .dispatch_action(
            crate::app::ui_actions::video_transition_toggle_current_key_action(
                crate::app::product_action::VideoTransitionParameterTargetPayload {
                    transition_id: id,
                    parameter: size.clone(),
                },
            ),
        )
        .unwrap();
    let at = state.current_timeline_time().unwrap().unwrap();
    let size_before = property(&state, id, &size);
    let size_key = size_before.keyframe_at(at).unwrap().id;
    let owner = AnimationOwner::VideoTransition(id);
    let selected_size = AnimationKeyframeSelection {
        property: AnimationPropertySelection { owner, property: size.clone() },
        keyframe_id: size_key,
    };
    state.set_animation_keyframe_selection(vec![
        AnimationKeyframeSelection {
            property: AnimationPropertySelection { owner, property: address.clone() },
            keyframe_id: left,
        },
        selected_size.clone(),
    ]);
    let before = state.active_sequence().unwrap().clone();
    apply(
        &mut state,
        id,
        &address,
        ClipCurveEditPayload::RemoveMany { keyframe_ids: vec![left], retain_time: at },
    );
    assert_eq!(property(&state, id, &size), size_before);
    assert!(property(&state, id, &address).keyframe_by_id(left).is_none());
    assert!(property(&state, id, &address).keyframe_by_id(right).is_some());
    assert_eq!(
        state.selected_animation_keyframes_for_owner(owner),
        vec![selected_size]
    );
    assert_eq!(
        state.active_animation_property_address(owner),
        Some(&address)
    );
    assert!(state.undo_timeline().unwrap());
    assert!(state.active_sequence().unwrap().author_state_eq_ignoring_revision(&before));
}

#[test]
fn transition_curve_gestures_reuse_origin_lease_cancel_and_single_undo() {
    let (mut state, id, address) = fixture();
    let key = insert(&mut state, id, &address, time(1, 2), 2.0);
    let original = state.active_sequence().unwrap().clone();
    let h = history(&state).0;
    let gesture_id = AuthoringGestureId::new();
    let target = || ParameterCurveGestureTarget::VideoTransition {
        transition_id: id,
        parameter: address.clone(),
    };
    let edit = |at| {
        ParameterGestureEdit::VideoTransitionCurve(request(
            id,
            &address,
            ClipCurveEditPayload::Move {
                keyframe_id: key,
                time: Some(at),
                value: Some(AnimationChannelValue::Number(4.0)),
            },
        ))
    };
    state
        .dispatch_action(
            ParameterGestureAction::BeginCurve { gesture_id, target: target() }.action(),
        )
        .unwrap();
    for at in [time(7, 2), time(-2, 3)] {
        state
            .dispatch_action(ParameterGestureAction::Update { gesture_id, edit: edit(at) }.action())
            .unwrap();
    }
    state
        .dispatch_action(ParameterGestureAction::Finish { gesture_id }.action())
        .unwrap();
    assert_eq!(
        property(&state, id, &address).keyframe_by_id(key).unwrap().time,
        time(-2, 3)
    );
    assert_eq!(history(&state).0, h + 1);
    assert!(state.undo_timeline().unwrap());
    assert!(state.active_sequence().unwrap().author_state_eq_ignoring_revision(&original));
    let redo = history(&state);
    let gesture_id = AuthoringGestureId::new();
    state
        .dispatch_action(
            ParameterGestureAction::BeginCurve { gesture_id, target: target() }.action(),
        )
        .unwrap();
    state
        .dispatch_action(
            ParameterGestureAction::Update { gesture_id, edit: edit(time(9, 2)) }.action(),
        )
        .unwrap();
    state
        .dispatch_action(ParameterGestureAction::Cancel { gesture_id }.action())
        .unwrap();
    assert!(state.active_sequence().unwrap().author_state_eq_ignoring_revision(&original));
    assert!(state.active_sequence().unwrap().revision > original.revision);
    assert_eq!(history(&state), redo);
    let gesture_id = AuthoringGestureId::new();
    state
        .dispatch_action(
            ParameterGestureAction::BeginCurve { gesture_id, target: target() }.action(),
        )
        .unwrap();
    let clip_id = state.active_sequence().unwrap().video_tracks[0].clips[0].id;
    state.select_clip_by_id(clip_id).unwrap();
    state
        .dispatch_action(
            ParameterGestureAction::Update { gesture_id, edit: edit(time(5, 1)) }.action(),
        )
        .unwrap();
    assert!(state.active_sequence().unwrap().author_state_eq_ignoring_revision(&original));
    assert_eq!(history(&state), redo);
}
