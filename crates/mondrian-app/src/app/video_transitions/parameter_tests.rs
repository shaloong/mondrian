use super::*;
use crate::app::parameter_gesture::{ParameterGestureAction, ParameterGestureEdit};
use crate::app::product_action::{
    ParameterValueWrite, ProductAction, VideoTransitionParameterTargetPayload,
    VideoTransitionProductAction, VideoTransitionSetParameterValuePayload,
};
use crate::app::ui_actions::{
    video_transition_set_parameter_value_action, video_transition_toggle_current_key_action,
};
use mondrian_core::{AnimationParameterAddress, AuthoringGestureId, PropertyValue};

pub(super) fn fixture() -> (AppState, VideoTransitionId, AnimationParameterAddress) {
    let (mut state, payload) = super::registered_tests::state_and_payload();
    state
        .dispatch_action(
            ProductAction::VideoTransition(VideoTransitionProductAction::CreateRegistered(payload))
                .into_external_action(),
        )
        .unwrap();
    let transition = &state.active_sequence().unwrap().video_transitions[0];
    let id = transition.id;
    let address = transition.properties.address_for_path("gain").unwrap();
    (state, id, address)
}
fn value(state: &AppState, address: &AnimationParameterAddress) -> PropertyValue {
    let sequence = state.active_sequence().unwrap();
    sequence.video_transitions[0]
        .properties
        .property_by_address(address)
        .unwrap()
        .1
        .evaluate(sequence.playhead)
}
fn write(
    id: VideoTransitionId,
    parameter: AnimationParameterAddress,
    value: PropertyValue,
) -> VideoTransitionSetParameterValuePayload {
    VideoTransitionSetParameterValuePayload {
        transition_id: id,
        write: ParameterValueWrite::Value { parameter, value },
    }
}
fn scalar(
    id: VideoTransitionId,
    address: &AnimationParameterAddress,
    value: f64,
) -> ParameterGestureEdit {
    ParameterGestureEdit::VideoTransition(write(id, address.clone(), PropertyValue::Double(value)))
}
pub(super) fn history(state: &AppState) -> (usize, usize) {
    let d = state.authoring_history().unwrap().diagnostics();
    (d.undo_entries, d.redo_entries)
}
fn snapshot(state: &AppState) -> serde_json::Value {
    serde_json::to_value(state.active_sequence().unwrap()).unwrap()
}
fn refused(state: &mut AppState, payload: VideoTransitionSetParameterValuePayload) {
    let (before, generation, h) = (
        snapshot(state),
        state.project_author_generation(),
        history(state),
    );
    assert!(state
        .dispatch_action(video_transition_set_parameter_value_action(payload))
        .is_err());
    assert_eq!(snapshot(state), before);
    assert_eq!(state.project_author_generation(), generation);
    assert_eq!(history(state), h);
}

#[test]
fn transition_parameter_writes_preserve_original_addresses_sparse_channels_reset_and_history() {
    let (mut state, id, gain) = fixture();
    let original = value(&state, &gain);
    let addresses: Vec<_> = state.active_sequence().unwrap().video_transitions[0]
        .properties
        .iter()
        .map(|(_, p)| p.address())
        .collect();
    let h = history(&state).0;
    let edit = write(id, gain.clone(), PropertyValue::Double(2.75));
    state
        .dispatch_action(video_transition_set_parameter_value_action(edit.clone()))
        .unwrap();
    assert_eq!(value(&state, &gain), PropertyValue::Double(2.75));
    assert_eq!(history(&state).0, h + 1);
    refused(&mut state, edit); // No-op cannot create another undo step.
    let size = state.active_sequence().unwrap().video_transitions[0]
        .properties
        .address_for_path("size")
        .unwrap();
    let PropertyValue::DoubleVec2(base) = value(&state, &size) else {
        panic!("compound geometry");
    };
    state
        .dispatch_action(video_transition_set_parameter_value_action(
            VideoTransitionSetParameterValuePayload {
                transition_id: id,
                write: ParameterValueWrite::Channels {
                    parameter: size.clone(),
                    channel_values: vec![(1, base[1] + 3.5)],
                },
            },
        ))
        .unwrap();
    assert_eq!(
        value(&state, &size),
        PropertyValue::DoubleVec2([base[0], base[1] + 3.5])
    );
    assert!(state.undo_timeline().unwrap());
    assert_eq!(value(&state, &size), PropertyValue::DoubleVec2(base));
    assert!(state.undo_timeline().unwrap());
    assert_eq!(value(&state, &gain), original);
    assert!(state.redo_timeline().unwrap());
    assert_eq!(value(&state, &gain), PropertyValue::Double(2.75));
    state
        .dispatch_action(video_transition_set_parameter_value_action(
            VideoTransitionSetParameterValuePayload {
                transition_id: id,
                write: ParameterValueWrite::ResetToDefault { parameter: gain.clone() },
            },
        ))
        .unwrap();
    assert_eq!(value(&state, &gain), original);
    assert_eq!(
        state.active_sequence().unwrap().video_transitions[0]
            .properties
            .iter()
            .map(|(_, p)| p.address())
            .collect::<Vec<_>>(),
        addresses
    );
    let saved: mondrian_timeline::Sequence = serde_json::from_value(snapshot(&state)).unwrap();
    assert_eq!(
        saved.video_transitions,
        state.active_sequence().unwrap().video_transitions
    );
}

#[test]
fn transition_parameter_keys_use_exact_sequence_clock_and_never_transition_or_clip_local_time() {
    let (mut state, id, address) = fixture();
    let mut times = Vec::new();
    for (frame, v) in [(30, 1.5), (90, 5.0)] {
        state.seek(frame).unwrap();
        let time = state.current_timeline_time().unwrap().unwrap();
        times.push(time);
        state
            .dispatch_action(video_transition_toggle_current_key_action(
                VideoTransitionParameterTargetPayload {
                    transition_id: id,
                    parameter: address.clone(),
                },
            ))
            .unwrap();
        state
            .dispatch_action(video_transition_set_parameter_value_action(write(
                id,
                address.clone(),
                PropertyValue::Double(v),
            )))
            .unwrap();
    }
    let p = state.active_sequence().unwrap().video_transitions[0]
        .properties
        .property_by_address(&address)
        .unwrap()
        .1;
    assert_eq!(p.keyframe_times(), times);
    for (time, v) in times.iter().zip([1.5, 5.0]) {
        assert_eq!(p.evaluate(*time), PropertyValue::Double(v));
    }
    assert_ne!(
        times[0],
        times[0]
            .checked_sub(state.active_sequence().unwrap().video_transitions[0].sequence_range.start)
            .unwrap()
    );
    // Removing the last key retains its evaluated value through the shared contract.
    for frame in [90, 30] {
        state.seek(frame).unwrap();
        state
            .dispatch_action(video_transition_toggle_current_key_action(
                VideoTransitionParameterTargetPayload {
                    transition_id: id,
                    parameter: address.clone(),
                },
            ))
            .unwrap();
    }
    assert!(state.active_sequence().unwrap().video_transitions[0]
        .properties
        .property_by_address(&address)
        .unwrap()
        .1
        .keyframe_times()
        .is_empty());
    assert_eq!(value(&state, &address), PropertyValue::Double(1.5));
}

#[test]
fn transition_parameter_keys_accept_animatable_compound_without_scalar_ui_bounds() {
    let (mut state, id, _) = fixture();
    let address = state.active_sequence().unwrap().video_transitions[0]
        .properties
        .address_for_path("size")
        .unwrap();
    let PropertyValue::DoubleVec2(base) = value(&state, &address) else {
        panic!("size");
    };
    state.seek(30).unwrap();
    let time = state.current_timeline_time().unwrap().unwrap();
    state
        .dispatch_action(video_transition_toggle_current_key_action(
            VideoTransitionParameterTargetPayload { transition_id: id, parameter: address.clone() },
        ))
        .unwrap();
    state
        .dispatch_action(video_transition_set_parameter_value_action(
            VideoTransitionSetParameterValuePayload {
                transition_id: id,
                write: ParameterValueWrite::Channels {
                    parameter: address.clone(),
                    channel_values: vec![(0, base[0] + 2.0)],
                },
            },
        ))
        .unwrap();
    let p = state.active_sequence().unwrap().video_transitions[0]
        .properties
        .property_by_address(&address)
        .unwrap()
        .1;
    assert!(p.descriptor.schema.numeric.is_none());
    assert_eq!(p.keyframe_times(), vec![time]);
    assert_eq!(
        p.evaluate(time),
        PropertyValue::DoubleVec2([base[0] + 2.0, base[1]])
    );
}

#[test]
fn transition_parameter_refusals_keep_author_state_generation_and_history() {
    let (mut state, id, address) = fixture();
    let mut stale = address.clone();
    stale.animation_track_id = mondrian_core::AnimationTrackId::new();
    refused(&mut state, write(id, stale, PropertyValue::Double(1.0)));
    let mut fake_progress = address.clone();
    fake_progress.parameter_id = mondrian_core::ParameterId::new("ofx.host.Transition").unwrap();
    refused(
        &mut state,
        write(id, fake_progress, PropertyValue::Double(0.5)),
    );
    refused(
        &mut state,
        write(id, address.clone(), PropertyValue::Bool(true)),
    );
    refused(
        &mut state,
        write(
            VideoTransitionId::new(),
            address.clone(),
            PropertyValue::Double(1.0),
        ),
    );
    refused(
        &mut state,
        VideoTransitionSetParameterValuePayload {
            transition_id: id,
            write: ParameterValueWrite::Channels {
                parameter: address.clone(),
                channel_values: vec![(1, 1.0)],
            },
        },
    );
    state.active_sequence_mut_uncommitted().unwrap().video_tracks[0].is_locked = true;
    refused(&mut state, write(id, address, PropertyValue::Double(1.0)));
}

#[test]
fn transition_parameter_gestures_share_one_undo_redo_and_cancel_original_author_state() {
    let (mut state, id, address) = fixture();
    let original = value(&state, &address);
    let h = history(&state).0;
    let gesture_id = AuthoringGestureId::new();
    state
        .dispatch_action(
            ParameterGestureAction::Begin { gesture_id, edit: scalar(id, &address, 1.0) }.action(),
        )
        .unwrap();
    state
        .dispatch_action(
            ParameterGestureAction::Update { gesture_id, edit: scalar(id, &address, 2.0) }.action(),
        )
        .unwrap();
    state
        .dispatch_action(ParameterGestureAction::Finish { gesture_id }.action())
        .unwrap();
    assert_eq!(history(&state).0, h + 1);
    assert_eq!(value(&state, &address), PropertyValue::Double(2.0));
    assert!(state.undo_timeline().unwrap());
    assert_eq!(value(&state, &address), original);
    let redo = history(&state);
    let gesture_id = AuthoringGestureId::new();
    state
        .dispatch_action(
            ParameterGestureAction::Begin { gesture_id, edit: scalar(id, &address, 3.0) }.action(),
        )
        .unwrap();
    state
        .dispatch_action(
            ParameterGestureAction::Update { gesture_id, edit: scalar(id, &address, 4.0) }.action(),
        )
        .unwrap();
    state
        .dispatch_action(ParameterGestureAction::Cancel { gesture_id }.action())
        .unwrap();
    assert_eq!(value(&state, &address), original);
    assert_eq!(history(&state), redo);
    assert!(state.redo_timeline().unwrap());
    assert_eq!(value(&state, &address), PropertyValue::Double(2.0));
    let before = state.active_sequence().unwrap().clone();
    let h = history(&state);
    let gesture_id = AuthoringGestureId::new();
    state
        .dispatch_action(
            ParameterGestureAction::Begin { gesture_id, edit: scalar(id, &address, 3.0) }.action(),
        )
        .unwrap();
    let invalid = ParameterGestureEdit::VideoTransition(write(
        id,
        address.clone(),
        PropertyValue::Bool(true),
    ));
    assert!(state
        .dispatch_action(ParameterGestureAction::Update { gesture_id, edit: invalid }.action())
        .is_err());
    let restored = state.active_sequence().unwrap();
    assert!(
        restored.revision > before.revision,
        "rollback publishes a new cache/author revision"
    );
    assert!(
        restored.author_state_eq_ignoring_revision(&before),
        "all original author content must be restored"
    );
    assert_eq!(history(&state), h);
}

#[test]
fn transition_parameter_gesture_cannot_transfer_to_another_selection_or_reopened_author() {
    let (mut state, id, address) = fixture();
    let gesture_id = AuthoringGestureId::new();
    state
        .dispatch_action(
            ParameterGestureAction::Begin { gesture_id, edit: scalar(id, &address, 1.0) }.action(),
        )
        .unwrap();
    let clip = state.active_sequence().unwrap().video_tracks[0].clips[0].id;
    state.select_clip_by_id(clip).unwrap();
    state
        .dispatch_action(
            ParameterGestureAction::Update { gesture_id, edit: scalar(id, &address, 3.0) }.action(),
        )
        .unwrap();
    assert_eq!(value(&state, &address), PropertyValue::Double(1.0));
    state
        .dispatch_action(ParameterGestureAction::Finish { gesture_id }.action())
        .unwrap();
    state.select_video_transition_by_id(id).unwrap();
    let saved = state.active_sequence().unwrap().clone();
    let gesture_id = AuthoringGestureId::new();
    state
        .dispatch_action(
            ParameterGestureAction::Begin { gesture_id, edit: scalar(id, &address, 2.0) }.action(),
        )
        .unwrap();
    state.test_set_sequence(None);
    state.test_set_sequence(Some(saved));
    state.select_video_transition_by_id(id).unwrap();
    let replacement = snapshot(&state);
    let h = history(&state);
    state
        .dispatch_action(
            ParameterGestureAction::Update { gesture_id, edit: scalar(id, &address, 4.0) }.action(),
        )
        .unwrap();
    state
        .dispatch_action(ParameterGestureAction::Cancel { gesture_id }.action())
        .unwrap();
    assert_eq!(snapshot(&state), replacement);
    assert_eq!(history(&state), h);
}
